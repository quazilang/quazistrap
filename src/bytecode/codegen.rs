// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;

use super::instruction::{
    FLOAT_FLAG, MemWidth, NEGATED_COMPARE_FLAG, UNSIGNED_FLAG, call_c_reg, field_load,
    field_load_typed, field_store, field_store_typed, mem_lea_block, mem_load, mem_load_w,
    mem_store, mem_store_w, ri16, rrr, rrr_f,
};
use super::{Chunk, ConstPoolEntry, Opcode, QziCallRelocation};
use crate::abi::{
    AbiField, AbiSignature, AbiType, ForeignGlobal as AbiForeignGlobal, ForeignSymbol,
};
use crate::evaluation::{
    ExpressionControl, PrimitiveMethod, expression_control, is_string_view_type,
    ordered_call_arguments, resolve_primitive_method,
};
use crate::parser::ast::*;
use crate::semantic::types::{SourceFile, SymbolKind};
use crate::semantic::{ConstValue, OwnershipArgumentRole, SemanticReport};

#[path = "power.rs"]
mod power;

/// Shared destruction called only from cleanup pads (D-041).
fn is_pad_drop_glue(name: &str) -> bool {
    name.starts_with("__quazi_pad_drop_")
}

/// A pad tree node (D-041): its parent and the owner it destroys
/// (`(local?, register, guard register)`).
/// A pad node: its parent, then the owner (local or temporary), its
/// registers and how it is destroyed. Registers are reused across
/// statements, so the action is part of the key: a fixed-array argument
/// block at the slot of an earlier element owner reused that element's node
/// and destroyed only its first element (plan C37).
type PadNodeKey = (Option<usize>, (bool, u8, u8, String));

fn chunk_requires_generated_companions(chunk: &Chunk) -> bool {
    chunk.constants.iter().any(|constant| {
        matches!(constant, ConstPoolEntry::FnAddr(name) if
            name.starts_with("__quazi_closure_")
                || name.starts_with("__quazi_fwd_")
                || name.starts_with("__quazi_drop_")
                || name.starts_with("__quazi_export_adapter_"))
    })
}

/// Find the source file path for a given span.
fn source_file_for_span(span: Span, source_files: &[SourceFile]) -> String {
    source_files
        .iter()
        .find(|sf| sf.contains(span))
        .map(|sf| portable_source_path(&sf.path))
        .unwrap_or_else(|| "<unknown>".to_string())
}

/// The source path recorded in panic locations. Absolute build-machine paths
/// would leak the builder's directories into binaries and make builds
/// irreproducible: project files are shown relative to the working
/// directory, library files from their `std/` or `prelude/` root.
fn portable_source_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    for root in ["/std/src/", "/prelude/src/"] {
        if let Some(position) = normalized.rfind(root) {
            return normalized[position + 1..].to_string();
        }
    }
    if let Ok(current) = std::env::current_dir()
        && let Ok(relative) = std::path::Path::new(path).strip_prefix(&current)
    {
        return relative.to_string_lossy().replace('\\', "/");
    }
    if std::path::Path::new(path).is_absolute() {
        return std::path::Path::new(path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| normalized.clone());
    }
    normalized
}

/// Derive module name from a span's source file (e.g. "linux" from "std/src/linux.qz").
/// For "mod.qz", uses the parent directory name (e.g. "prelude" from "prelude/mod.qz").
fn module_name_for_span(span: Span, source_files: &[SourceFile]) -> Option<String> {
    source_files
        .iter()
        .find(|sf| sf.contains(span))
        .and_then(|sf| {
            if let Some(module_name) = &sf.module_name {
                return Some(module_name.clone());
            }
            let path = std::path::Path::new(&sf.path);
            let stem = path.file_stem()?.to_str()?;
            if stem == "mod" {
                path.parent()?.file_name()?.to_str().map(|s| s.to_string())
            } else {
                Some(stem.to_string())
            }
        })
}

/// The prelude export selected by the loader as the runtime `panic`.
struct RuntimePanic {
    /// Name of its function-table entry.
    resolved: String,
    /// Every spelling that call-site resolution may report for it.
    names: HashSet<String>,
}

// Enum heap layout invariants:
//   - discriminant (tag) is stored at ENUM_DISCRIM_OFFSET (8 bytes)
//   - variant payloads start at ENUM_PAYLOAD_OFFSET (8 bytes each)
const ENUM_DISCRIM_OFFSET: u8 = 0;
const ENUM_PAYLOAD_OFFSET: u16 = 8;

/// Compute the allocation size (in bytes) for an enum variant with `payload_count` payloads.
/// The layout is: discriminant (8 bytes) + payload_count * 8 bytes per payload,
/// with a minimum of 16 bytes.
fn enum_variant_alloc_size(payload_count: usize) -> u16 {
    ((payload_count + 1) * 8).max(16) as u16
}

fn abi_type_from_layout(
    ty: &TypeKind,
    struct_defs: &HashMap<String, Vec<(String, TypeKind)>>,
    struct_sizes: &HashMap<String, usize>,
    struct_field_offsets: &HashMap<String, Vec<(String, usize)>>,
    struct_alignments: &HashMap<String, usize>,
    bit_field_layouts: &HashMap<String, HashMap<String, crate::semantic::BitFieldLayout>>,
    repr_c_structs: &HashSet<String>,
    type_aliases: &HashMap<String, (Vec<String>, TypeKind)>,
    type_name_bindings: &HashMap<String, crate::semantic::ResolvedBinding>,
    resolution_errors: &RefCell<Vec<String>>,
) -> Option<AbiType> {
    let resolved = match crate::type_resolution::resolve_type(
        ty,
        type_aliases,
        &HashMap::new(),
        &HashSet::new(),
        |name| {
            type_name_bindings
                .get(name)
                .map(|binding| binding.name.clone())
        },
    ) {
        Ok(resolved) => resolved,
        Err(error) => {
            resolution_errors.borrow_mut().push(error.to_string());
            return None;
        }
    };

    let integer = |bytes, signed| AbiType::Integer { bytes, signed };
    match &resolved {
        TypeKind::Int8 => Some(integer(1, true)),
        TypeKind::Int16 => Some(integer(2, true)),
        TypeKind::Int32 => Some(integer(4, true)),
        TypeKind::Int64 | TypeKind::Isize => Some(integer(8, true)),
        TypeKind::Uint8 | TypeKind::Bool => Some(integer(1, false)),
        TypeKind::Uint16 => Some(integer(2, false)),
        TypeKind::Uint32 => Some(integer(4, false)),
        TypeKind::Uint64 | TypeKind::Usize => Some(integer(8, false)),
        TypeKind::Float32 => Some(AbiType::Float32),
        TypeKind::Float64 => Some(AbiType::Float64),
        TypeKind::RawPtr { .. } => Some(AbiType::Pointer),
        TypeKind::CFn { .. } => Some(AbiType::Pointer),
        TypeKind::Array { elem_ty, len } => {
            let elem = abi_type_from_layout(
                &elem_ty.node,
                struct_defs,
                struct_sizes,
                struct_field_offsets,
                struct_alignments,
                bit_field_layouts,
                repr_c_structs,
                type_aliases,
                type_name_bindings,
                resolution_errors,
            )?;
            let elem_size = elem.size();
            let fields = (0..*len)
                .map(|index| {
                    Some(AbiField {
                        offset: u16::try_from(index as usize * elem_size).ok()?,
                        ty: elem.clone(),
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            Some(AbiType::Aggregate {
                size: u16::try_from(elem_size * *len as usize).ok()?,
                align: u8::try_from(elem.align()).ok()?,
                fields,
            })
        }
        TypeKind::Void | TypeKind::Never => Some(AbiType::Void),
        TypeKind::Named { name, type_args }
            if type_args.is_empty() && repr_c_structs.contains(name) =>
        {
            let defs = struct_defs.get(name)?;
            let offsets = struct_field_offsets.get(name)?;
            let size = u16::try_from(*struct_sizes.get(name)?).ok()?;
            let mut fields = Vec::with_capacity(defs.len());
            let bit_layouts = bit_field_layouts.get(name);
            let mut emitted_bit_units = HashSet::new();
            for ((field_name, field_ty), (offset_name, offset)) in defs.iter().zip(offsets) {
                if field_name != offset_name {
                    return None;
                }
                if matches!(field_ty, TypeKind::FlexibleArray { .. }) {
                    continue;
                }
                if let Some(bit) = bit_layouts.and_then(|layouts| layouts.get(field_name)) {
                    if emitted_bit_units.insert((bit.byte_offset, bit.storage_bytes)) {
                        fields.push(AbiField {
                            offset: u16::try_from(bit.byte_offset).ok()?,
                            ty: AbiType::Integer {
                                bytes: bit.storage_bytes,
                                signed: false,
                            },
                        });
                    }
                    continue;
                }
                let abi_ty = abi_type_from_layout(
                    field_ty,
                    struct_defs,
                    struct_sizes,
                    struct_field_offsets,
                    struct_alignments,
                    bit_field_layouts,
                    repr_c_structs,
                    type_aliases,
                    type_name_bindings,
                    resolution_errors,
                )?;
                fields.push(AbiField {
                    offset: u16::try_from(*offset).ok()?,
                    ty: abi_ty,
                });
            }
            Some(AbiType::Aggregate {
                size,
                align: u8::try_from(*struct_alignments.get(name)?).ok()?,
                fields,
            })
        }
        _ => None,
    }
}

// ── Public entry point ────────────────────────────────────────────────────────

/// How codegen treats an expression that semantic analysis marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutoDeref {
    /// Load the value the reference points to.
    Load,
    /// A `&X!` lent as `&X`: load the view when this specialization's `&X`
    /// is a `str` view (`exclusive_view_lend`).
    ExclusiveViewLend,
    /// A `&X!` slot read as `&X` through a shared level: load the view when
    /// this specialization's `&X` is one (`shared_exclusive_read`).
    SharedExclusiveRead,
}

pub struct Codegen<'a> {
    report: &'a SemanticReport,
    /// Position of the latest annotation of each span in
    /// `report.annotated_exprs`: lookups by span were linear scans.
    annotation_positions: HashMap<(usize, usize), usize>,
    resolution_errors: Rc<RefCell<Vec<String>>>,
    /// Chunks compiled from source declarations and the targets each one is
    /// declared for (`u8::MAX`: every target). Read by QZI assembly.
    declared_targets: RefCell<HashMap<String, u8>>,
    /// Public API chunks of a library build (its reachability roots).
    library_roots: Vec<String>,
    /// Layout records are canonical in semantic analysis, while bytecode chunks
    /// are addressed by monomorphized names. Keep a derived codegen lookup so
    /// the latter never falls back to the historical one-slot ABI.
    fn_value_layouts: HashMap<String, crate::runtime_layout::FnValueLayout>,
    fn_index: HashMap<String, u16>,
    /// Compiler-validated layout contracts for generic contiguous containers.
    /// These are declarations of physical storage, not API-name special cases.
    contiguous_element_containers: HashMap<String, ContiguousElementContainer>,
    const_map: HashMap<(usize, usize), ConstValue>,
    type_map: HashMap<(usize, usize), TypeKind>,
    /// Spans marked for auto-deref by semantic analysis.
    autoderef_map: HashMap<(usize, usize), AutoDeref>,
    import_names: HashSet<String>,
    /// Maps variadic function name → number of fixed (non-variadic) params.
    variadic_fn_info: HashMap<String, usize>,
    /// Variadic-str functions: compiler auto-coerces args to str at call sites.
    str_variadic_fns: HashSet<String>,
    /// Variadic @intrinsic functions: call with coerced args directly (no pre-format step).
    variadic_intrinsic_fns: HashSet<String>,
    layout_intrinsics: HashMap<String, &'static str>,
    /// The loader-selected prelude `panic`, identified by its declaration.
    runtime_panic: Option<RuntimePanic>,
    /// Resolved Quazi function name -> portable C import description.
    foreign_imports: HashMap<String, ForeignSymbol>,
    /// Resolved Quazi function name -> portable C export description.
    foreign_exports: HashMap<String, ForeignSymbol>,
    source_files: Vec<SourceFile>,
    named_call_slots: NamedCallSlots,
    external_call_relocations: Vec<QziCallRelocation>,
    library_export_exclusions: Option<HashSet<PathBuf>>,
    /// Set when QZI dependencies are linked in (`set_links_qzi_dependencies`).
    links_qzi_dependencies: bool,
    test_mode: bool,
    native_mangling: bool,
    incremental_seed: HashMap<String, CachedCodegenUnit>,
    incremental_source_hashes: HashMap<String, [u8; 32]>,
    incremental_snapshot: Vec<CachedCodegenUnit>,
    incremental_hits: usize,
    incremental_misses: usize,
}

/// Declaration slots retained by semantic analysis, independent of emitted
/// specialization names. Different concrete callers must agree on a source
/// site's syntactic argument mapping.
type NamedArgumentSlots = Vec<(OwnershipArgumentRole, Option<usize>)>;
type NamedCallSlots = HashMap<(usize, usize), Option<NamedArgumentSlots>>;

fn named_call_slots(report: &SemanticReport) -> NamedCallSlots {
    let mut result = HashMap::new();
    for callable in &report.ownership_call_graph {
        for site in &callable.calls {
            let Some(arguments) = &site.arguments else {
                continue;
            };
            let slots = arguments
                .actuals
                .iter()
                .map(|argument| (argument.role.clone(), argument.parameter_slot))
                .collect::<Vec<_>>();
            result
                .entry((site.span.start, site.span.end))
                .and_modify(|previous: &mut Option<Vec<_>>| {
                    if previous.as_ref() != Some(&slots) {
                        *previous = None;
                    }
                })
                .or_insert(Some(slots));
        }
    }
    result
}

fn order_named_arguments(
    slots: Option<&Option<NamedArgumentSlots>>,
    positional: &[Expr],
    named: &[(String, Expr)],
) -> Result<Vec<Expr>, String> {
    let slots = slots.and_then(Option::as_ref).ok_or_else(|| {
        "named call has no unambiguous resolved declaration-slot mapping".to_string()
    })?;
    ordered_call_arguments(
        slots.iter().map(|(role, slot)| (role, *slot)),
        positional,
        named,
    )
    .map(|arguments| arguments.into_iter().cloned().collect())
}

/// Physical layout contract for a generic container whose initialized elements
/// occupy a contiguous `[0, len)` range. The source `free(self)` method remains
/// responsible for releasing the backing allocation after generated element
/// cleanup has run.
#[derive(Debug, Clone)]
struct ContiguousElementContainer {
    element_param_index: usize,
    pointer_offset: u16,
    length_offset: u16,
}

#[derive(Debug, Clone)]
pub struct CachedCodegenCall {
    pub instruction_index: usize,
    pub target: String,
}

#[derive(Debug, Clone)]
pub struct CachedCodegenUnit {
    pub source_path: String,
    pub source_hash: [u8; 32],
    pub chunk: Chunk,
    pub calls: Vec<CachedCodegenCall>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IncrementalCodegenStats {
    pub restored: usize,
    pub compiled: usize,
}

impl<'a> Codegen<'a> {
    pub fn new(report: &'a SemanticReport) -> Self {
        let mut const_map = HashMap::new();
        let mut type_map = HashMap::new();
        let mut autoderef_map = HashMap::new();
        for ann in &report.annotated_exprs {
            let key = (ann.span.start, ann.span.end);
            if let Some(cv) = &ann.const_value {
                const_map.insert(key, cv.clone());
            }
            if let Some(ty) = &ann.ty {
                type_map.insert(key, ty.clone());
            }
            if ann.auto_deref {
                autoderef_map.insert(key, AutoDeref::Load);
            } else if ann.exclusive_view_lend {
                autoderef_map.entry(key).or_insert(AutoDeref::ExclusiveViewLend);
            } else if ann.shared_exclusive_read {
                autoderef_map.entry(key).or_insert(AutoDeref::SharedExclusiveRead);
            }
        }
        let mut import_names = HashSet::new();
        for entry in &report.symbol_table.entries {
            if entry.symbol.is_import {
                import_names.insert(entry.name.clone());
            }
        }
        let mut variadic_fn_info = HashMap::new();
        for entry in &report.symbol_table.entries {
            if entry.symbol.variadic {
                let fixed = entry.symbol.params.len().saturating_sub(1);
                variadic_fn_info.insert(entry.name.clone(), fixed);
            }
        }
        let mut fn_value_layouts = report.fn_value_layouts.clone();
        for mono in &report.monomorphizations {
            let type_args = mono
                .type_args
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let canonical_name = format!("{}<{type_args}>", mono.fn_name);
            if let Some(layout) = report.fn_value_layouts.get(&canonical_name) {
                fn_value_layouts.insert(mono.mangled_name.clone(), layout.clone());
            }
        }
        let mut annotation_positions = HashMap::new();
        for (position, annotation) in report.annotated_exprs.iter().enumerate() {
            annotation_positions.insert((annotation.span.start, annotation.span.end), position);
        }
        Self {
            named_call_slots: named_call_slots(report),
            annotation_positions,
            report,
            resolution_errors: Rc::new(RefCell::new(Vec::new())),
            declared_targets: RefCell::new(HashMap::new()),
            library_roots: Vec::new(),
            fn_value_layouts,
            fn_index: HashMap::new(),
            contiguous_element_containers: HashMap::new(),
            const_map,
            type_map,
            autoderef_map,
            import_names,
            variadic_fn_info,
            str_variadic_fns: HashSet::new(),
            variadic_intrinsic_fns: HashSet::new(),
            layout_intrinsics: HashMap::new(),
            runtime_panic: None,
            foreign_imports: HashMap::new(),
            foreign_exports: HashMap::new(),
            source_files: Vec::new(),
            external_call_relocations: Vec::new(),
            library_export_exclusions: None,
            links_qzi_dependencies: false,
            test_mode: false,
            native_mangling: true,
            incremental_seed: HashMap::new(),
            incremental_source_hashes: HashMap::new(),
            incremental_snapshot: Vec::new(),
            incremental_hits: 0,
            incremental_misses: 0,
        }
    }

    pub fn enable_test_mode(&mut self) {
        self.test_mode = true;
    }

    pub fn set_native_mangling(&mut self, enabled: bool) {
        self.native_mangling = enabled;
    }

    fn is_library_span(&self, span: Span) -> bool {
        self.report
            .library_char_ranges
            .iter()
            .any(|range| range.contains(&span.start))
    }

    fn configure_native_symbol(&self, chunk: &mut Chunk, span: Span) {
        chunk.native_unmangled = !self.native_mangling
            && !self
                .report
                .library_char_ranges
                .iter()
                .any(|range| range.contains(&span.start));
    }

    pub fn set_incremental_codegen(
        &mut self,
        units: Vec<CachedCodegenUnit>,
        source_hashes: HashMap<String, [u8; 32]>,
    ) {
        self.incremental_seed = units
            .into_iter()
            .map(|unit| (unit.chunk.name.clone(), unit))
            .collect();
        self.incremental_source_hashes = source_hashes;
    }

    pub fn incremental_codegen_snapshot(&self) -> &[CachedCodegenUnit] {
        &self.incremental_snapshot
    }

    pub fn incremental_codegen_stats(&self) -> IncrementalCodegenStats {
        IncrementalCodegenStats {
            restored: self.incremental_hits,
            compiled: self.incremental_misses,
        }
    }

    fn collect_contiguous_element_containers(
        &self,
    ) -> Result<HashMap<String, ContiguousElementContainer>, String> {
        let mut containers = HashMap::new();
        for (name, contract) in &self.report.contiguous_element_contracts {
            let offsets = self.report.struct_field_offsets.get(name).ok_or_else(|| {
                format!("missing field layout while registering `{name}` container contract")
            })?;
            let field_offset = |field_name: &str| -> Result<u16, String> {
                offsets
                    .iter()
                    .find_map(|(candidate, offset)| (candidate == field_name).then_some(*offset))
                    .ok_or_else(|| {
                        format!(
                            "missing `{field_name}` field layout while registering `{name}` container contract"
                        )
                    })
                    .and_then(|offset| {
                        u16::try_from(offset).map_err(|_| {
                            format!(
                                "`{name}.{field_name}` offset exceeds the QZI field-offset limit"
                            )
                        })
                    })
            };
            containers.insert(
                name.clone(),
                ContiguousElementContainer {
                    element_param_index: contract.element_param_index,
                    pointer_offset: field_offset(&contract.pointer_field)?,
                    length_offset: field_offset(&contract.length_field)?,
                },
            );
        }
        Ok(containers)
    }

    pub fn external_call_relocations(&self) -> &[QziCallRelocation] {
        &self.external_call_relocations
    }

    /// Source-declared chunks with their target masks (see `declared_targets`).
    pub fn declared_targets(&self) -> HashMap<String, u8> {
        self.declared_targets.borrow().clone()
    }

    /// The public API a library build keeps (empty for executables).
    pub fn library_roots(&self) -> &[String] {
        &self.library_roots
    }

    /// The build links QZI dependencies into this program, imported or not
    /// (plan C27): the shared prelude bodies must keep their cleanup pads so
    /// they stay identical to the dependencies' copies.
    pub fn set_links_qzi_dependencies(&mut self, links: bool) {
        self.links_qzi_dependencies = links;
    }

    pub fn retain_public_library_api(&mut self, excluded_paths: HashSet<PathBuf>) {
        self.library_export_exclusions = Some(excluded_paths);
    }

    fn source_path_for_span(&self, span: Span) -> Option<String> {
        self.source_files
            .iter()
            .find(|source| source.contains(span))
            .map(|source| source.path.clone())
    }

    fn restore_codegen_unit(&mut self, name: &str, source_path: &str, chunks: &mut Vec<Chunk>) -> Option<Chunk> {
        let unit = self.incremental_seed.get(name)?;
        let current_hash = self.incremental_source_hashes.get(source_path)?;
        if unit.source_path != source_path
            || &unit.source_hash != current_hash
            || chunk_requires_generated_companions(&unit.chunk)
        {
            return None;
        }
        // Cleanup-pad drop glue (D-041) is generated while a body is lowered;
        // a restored body brings back the glue it names that no other unit
        // has produced yet, or is lowered again when the glue is not cached.
        let mut glue = Vec::new();
        for constant in &unit.chunk.constants {
            if let ConstPoolEntry::FnAddr(target) = constant
                && is_pad_drop_glue(target)
                && !chunks.iter().chain(&glue).any(|chunk| &chunk.name == target)
            {
                glue.push(self.relink_cached_unit(self.incremental_seed.get(target)?)?);
            }
        }
        let chunk = self.relink_cached_unit(unit)?;
        chunks.extend(glue);
        self.incremental_hits += 1;
        Some(chunk)
    }

    /// A cached unit's chunk with its recorded calls bound to this build's
    /// function table; `None` when a target no longer exists.
    fn relink_cached_unit(&self, unit: &CachedCodegenUnit) -> Option<Chunk> {
        let mut chunk = unit.chunk.clone();
        for call in &unit.calls {
            let instruction = chunk.code.get_mut(call.instruction_index)?;
            if instruction.opcode != Opcode::CallIdx as u8 {
                return None;
            }
            let target = *self.fn_index.get(&call.target)?;
            let [lo, hi] = target.to_le_bytes();
            instruction.ops[1] = lo;
            instruction.ops[2] = hi;
        }
        Some(chunk)
    }

    fn capture_codegen_snapshot(
        &mut self,
        chunks: &[Chunk],
        unit_sources: &HashMap<String, String>,
    ) {
        let chunk_names: HashSet<&str> = chunks.iter().map(|chunk| chunk.name.as_str()).collect();
        let mut index_names = HashMap::<u16, String>::new();
        for (name, index) in &self.fn_index {
            if chunk_names.contains(name.as_str()) || !index_names.contains_key(index) {
                index_names.insert(*index, name.clone());
            }
        }
        // Pad drop glue has no source of its own: it is cached with the
        // first unit that names it and restored together with any of them.
        let mut glue_sources = HashMap::<&str, &String>::new();
        for chunk in chunks {
            if let Some(source_path) = unit_sources.get(&chunk.name) {
                for constant in &chunk.constants {
                    if let ConstPoolEntry::FnAddr(target) = constant
                        && is_pad_drop_glue(target)
                    {
                        glue_sources.entry(target.as_str()).or_insert(source_path);
                    }
                }
            }
        }
        self.incremental_snapshot.clear();
        for chunk in chunks {
            let Some(source_path) = unit_sources
                .get(&chunk.name)
                .or_else(|| glue_sources.get(chunk.name.as_str()).copied())
            else {
                continue;
            };
            if chunk_requires_generated_companions(chunk) {
                continue;
            }
            let Some(source_hash) = self.incremental_source_hashes.get(source_path).copied() else {
                continue;
            };
            let mut cached_chunk = chunk.clone();
            let mut calls = Vec::new();
            let mut valid = true;
            for (instruction_index, instruction) in cached_chunk.code.iter_mut().enumerate() {
                if instruction.opcode != Opcode::CallIdx as u8 {
                    continue;
                }
                let target_index = instruction.ri16().1;
                let Some(target) = index_names.get(&target_index).cloned() else {
                    valid = false;
                    break;
                };
                calls.push(CachedCodegenCall {
                    instruction_index,
                    target,
                });
                instruction.ops[1] = 0;
                instruction.ops[2] = 0;
            }
            if valid {
                let required_registers = cached_chunk
                    .code
                    .iter()
                    .flat_map(crate::bytecode::regalloc::instruction_registers)
                    .max()
                    .map_or(0, |register| register.saturating_add(1));
                cached_chunk.reg_count = cached_chunk.reg_count.max(required_registers);
                self.incremental_snapshot.push(CachedCodegenUnit {
                    source_path: source_path.clone(),
                    source_hash,
                    chunk: cached_chunk,
                    calls,
                });
            }
        }
        self.incremental_snapshot
            .sort_by(|left, right| left.chunk.name.cmp(&right.chunk.name));
    }

    /// Return the resolved symbol name for a top-level item defined at `span`.
    /// Namespaced files use `module.name`; entry files use the bare `name`.
    /// Internal runtime symbols (`__quazi_*`) keep their bare names.
    /// `@export` functions keep their bare semantic identity; a synthetic
    /// adapter receives the external symbol and C ABI metadata after body
    /// compilation.
    /// Analysis names functions of namespaced modules `module.name` even when
    /// `@export` keeps their table name bare; dependency edges use this name.
    fn analysis_fn_name(&self, span: Span, name: &str) -> String {
        self.resolve_item_name(span, name, &[])
    }

    fn declares_runtime_panic(&self, span: Span, name: &str) -> bool {
        self.source_files
            .iter()
            .find(|file| file.contains(span))
            .is_some_and(|file| file.runtime_panic.as_deref() == Some(name))
    }

    fn resolve_item_name(&self, span: Span, name: &str, attributes: &[Attribute]) -> String {
        if name.starts_with("__quazi_")
            || attributes
                .iter()
                .any(|attribute| attribute.name == "export")
        {
            return name.to_string();
        }
        if let Some(sf) = self.source_files.iter().find(|f| f.contains(span))
            && self.report.namespaced_paths.contains(&sf.path)
            && let Some(module) = module_name_for_span(span, &self.source_files)
        {
            return format!("{}.{}", module, name);
        }
        name.to_string()
    }

    fn abi_type(&self, ty: &TypeKind) -> Option<AbiType> {
        abi_type_from_layout(
            ty,
            &self.report.struct_defs,
            &self.report.struct_sizes,
            &self.report.struct_field_offsets,
            &self.report.struct_alignments,
            &self.report.bit_field_layouts,
            &self.report.repr_c_structs,
            &self.report.type_aliases,
            &self.report.type_name_bindings,
            &self.resolution_errors,
        )
    }

    /// Add to `reachable` (closed over calls) every destructor whose type
    /// reachable code can hold, until no more are added. A destructor runs
    /// from generated cleanup, which has no call edge, so its type decides:
    /// see [`Self::live_type_names`]. A top-level `free` stays a root.
    fn extend_with_live_destructors(
        &self,
        program: &Program,
        destructor_roots: &HashSet<String>,
        reachable: &mut HashSet<String>,
    ) {
        loop {
            let live = self.live_type_names(program, reachable);
            let mut queue = Vec::new();
            for root in destructor_roots {
                let needed = match root.rsplit_once('.') {
                    Some((owner, _)) => live.contains(last_path_segment(owner)),
                    None => true,
                };
                if needed && reachable.insert(root.clone()) {
                    queue.push(root.clone());
                }
            }
            if queue.is_empty() {
                return;
            }
            while let Some(fn_name) = queue.pop() {
                if let Some(targets) = self.report.dependency_graph.calls_from.get(&fn_name) {
                    for target in targets {
                        if reachable.insert(target.clone()) {
                            queue.push(target.clone());
                        }
                    }
                }
            }
        }
    }

    /// Last path segments of every type a value of which `reachable` code
    /// may hold: the types of expressions inside reachable callables and
    /// outside every callable (global initializers), the parameter and result
    /// types of reachable callables, the type arguments of reachable
    /// specializations, and, transitively, the field, payload
    /// and alias types of those types. Names are compared by their last
    /// segment, which can only over-approximate.
    fn live_type_names(&self, program: &Program, reachable: &HashSet<String>) -> HashSet<String> {
        let reachable_bases: HashSet<&str> = reachable
            .iter()
            .map(|name| name.split('<').next().unwrap_or(name))
            .collect();
        let mut live = HashSet::new();
        let mut live_spans = Vec::new();
        let mut callable_spans = Vec::new();
        let mut visit_fn = |name: String, item: &Item| {
            let ItemKind::Fn {
                params, return_ty, ..
            } = &item.node
            else {
                return;
            };
            callable_spans.push(item.span);
            if reachable_bases.contains(name.as_str()) {
                live_spans.push(item.span);
                for param in params {
                    collect_type_name_segments(&param.ty.node, &mut live);
                }
                collect_type_name_segments(&return_ty.node, &mut live);
            }
        };
        let mut aggregates: HashMap<&str, Vec<&TypeKind>> = HashMap::new();
        for item in &program.items {
            match &item.node {
                ItemKind::Fn {
                    name, attributes, ..
                } => {
                    let index_name = if attributes.iter().any(|a| a.name == "panic_handler") {
                        "__quazi_panic_handler".to_string()
                    } else {
                        self.resolve_item_name(item.span, name, attributes)
                    };
                    // Handlers are compiled under their slot name but keep
                    // their declared name in call edges.
                    let declared = self.analysis_fn_name(item.span, name);
                    if reachable_bases.contains(declared.as_str()) {
                        visit_fn(declared, item);
                    } else {
                        visit_fn(index_name, item);
                    }
                }
                ItemKind::Impl {
                    for_ty, methods, ..
                } => {
                    let type_name = type_kind_base_name(&for_ty.node);
                    for method in methods {
                        if let ItemKind::Fn { name, .. } = &method.node {
                            visit_fn(format!("{}.{}", type_name, name), method);
                        }
                    }
                }
                ItemKind::Struct { name, fields, .. } => {
                    aggregates
                        .entry(last_path_segment(name))
                        .or_default()
                        .extend(fields.iter().map(|field| &field.ty.node));
                }
                ItemKind::Enum { name, variants, .. } => {
                    aggregates.entry(last_path_segment(name)).or_default().extend(
                        variants
                            .iter()
                            .flat_map(|variant| variant.payload_types.iter().map(|ty| &ty.node)),
                    );
                }
                _ => {}
            }
        }
        let within = |spans: &[Span], span: Span| {
            spans
                .iter()
                .any(|outer| outer.start <= span.start && span.end <= outer.end)
        };
        for annotation in &self.report.annotated_exprs {
            let Some(ty) = &annotation.ty else { continue };
            if within(&live_spans, annotation.span) || !within(&callable_spans, annotation.span) {
                collect_type_name_segments(ty, &mut live);
            }
        }
        // A specialization's body is annotated with its type parameters, so
        // its concrete type arguments count on their own (`mk[Handle](p)` may
        // read a `Handle` out of raw memory and drop it).
        for mono in &self.report.monomorphizations {
            if reachable.contains(&mono.mangled_name) {
                for argument in &mono.type_args {
                    collect_type_name_segments(argument, &mut live);
                }
            }
        }
        let mut pending: Vec<String> = live.iter().cloned().collect();
        while let Some(name) = pending.pop() {
            let mut nested = HashSet::new();
            for field in aggregates.get(name.as_str()).into_iter().flatten() {
                collect_type_name_segments(field, &mut nested);
            }
            for (alias, (_, body)) in &self.report.type_aliases {
                if last_path_segment(alias) == name {
                    collect_type_name_segments(body, &mut nested);
                }
            }
            for found in nested {
                if live.insert(found.clone()) {
                    pending.push(found);
                }
            }
        }
        live
    }

    pub fn compile_program(
        &mut self,
        program: &Program,
        source_files: &[SourceFile],
    ) -> Result<Vec<Chunk>, String> {
        self.resolution_errors.borrow_mut().clear();
        let mut aliases = self.report.type_aliases.iter().collect::<Vec<_>>();
        aliases.sort_by_key(|(name, _)| *name);
        for (name, (parameters, body)) in aliases {
            crate::type_resolution::resolve_type(
                body,
                &self.report.type_aliases,
                &HashMap::new(),
                &parameters.iter().cloned().collect(),
                |_| None,
            )
            .map_err(|error| format!("type alias `{name}`: {error}"))?;
        }
        if let Some(annotation) = self.report.annotated_exprs.iter().find(|annotation| {
            annotation
                .ty
                .as_ref()
                .is_some_and(type_contains_unrepresentable_runtime_type)
        }) {
            return Err(format!(
                "internal codegen invariant violated: expression at {}:{} still has representation-less type {}",
                annotation.span.line,
                annotation.span.col,
                annotation.ty.as_ref().expect("checked above")
            ));
        }
        self.source_files = source_files.to_vec();
        self.contiguous_element_containers = self.collect_contiguous_element_containers()?;
        self.external_call_relocations.clear();
        self.incremental_snapshot.clear();
        self.incremental_hits = 0;
        self.incremental_misses = 0;
        let mut incremental_unit_sources = HashMap::<String, String>::new();
        self.foreign_imports.clear();
        self.foreign_exports.clear();
        for item in &program.items {
            let ItemKind::Fn {
                name,
                return_ty,
                params,
                attributes,
                c_variadic,
                ..
            } = &item.node
            else {
                continue;
            };
            if !item_cfg_active(attributes) {
                continue;
            }
            let Some(kind) = attributes
                .iter()
                .find(|attr| attr.name == "api" || attr.name == "export")
            else {
                continue;
            };
            let Some(param_types) = params
                .iter()
                .map(|param| self.abi_type(&param.ty.node))
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            let Some(return_type) = self.abi_type(&return_ty.node) else {
                continue;
            };
            let resolved_name = self.resolve_item_name(item.span, name, attributes);
            let symbol = api_symbol(kind).unwrap_or_else(|| name.clone());
            let foreign = ForeignSymbol {
                symbol,
                signature: AbiSignature {
                    params: param_types,
                    return_type,
                    variadic: *c_variadic,
                },
            };
            if kind.name == "api" {
                self.foreign_imports.insert(resolved_name, foreign);
            } else {
                self.foreign_exports.insert(resolved_name, foreign);
            }
        }
        // Pre-pass: collect str_variadic fns, variadic @intrinsic, and @panic_handler names.
        let mut user_panic_handler: Option<String> = None;
        self.layout_intrinsics.clear();
        self.runtime_panic = None;
        for item in &program.items {
            // Skip @cfg-disabled items.
            if let ItemKind::Fn { attributes, .. } = &item.node
                && !item_cfg_active(attributes)
            {
                continue;
            }
            match &item.node {
                ItemKind::Fn {
                    name,
                    attributes,
                    params,
                    ..
                } => {
                    let has_str_variadic_param = crate::parser::format::is_format_variadic(params, attributes);
                    let resolved_name = self.resolve_item_name(item.span, name, attributes);
                    if self.declares_runtime_panic(item.span, name) {
                        let analysis_name = self.analysis_fn_name(item.span, name);
                        self.runtime_panic = Some(RuntimePanic {
                            names: HashSet::from([analysis_name, resolved_name.clone()]),
                            resolved: resolved_name.clone(),
                        });
                    }
                    if let Some(intrinsic) = layout_intrinsic_declared_by(attributes) {
                        let analysis_name = self.analysis_fn_name(item.span, name);
                        if resolved_name != analysis_name {
                            self.layout_intrinsics.insert(analysis_name, intrinsic);
                        }
                        self.layout_intrinsics.insert(resolved_name.clone(), intrinsic);
                    }
                    if has_str_variadic_param {
                        self.str_variadic_fns.insert(resolved_name.clone());
                    }
                    if attributes.iter().any(|a| a.name == "intrinsic")
                        && params.last().map(|p| p.variadic).unwrap_or(false)
                    {
                        self.variadic_intrinsic_fns.insert(resolved_name.clone());
                    }
                    if attributes.iter().any(|a| a.name == "panic_handler") {
                        user_panic_handler = Some(resolved_name.clone());
                    }
                }
                ItemKind::Impl {
                    for_ty, methods, ..
                } => {
                    let type_name = type_kind_base_name(&for_ty.node);
                    for method in methods {
                        if let ItemKind::Fn {
                            name,
                            attributes,
                            params,
                            ..
                        } = &method.node
                        {
                            let has_str_var =
                                crate::parser::format::is_format_variadic(params, attributes);
                            if let Some(intrinsic) = layout_intrinsic_declared_by(attributes)
                                && item_cfg_active(attributes)
                            {
                                self.layout_intrinsics.insert(format!("{type_name}.{name}"), intrinsic);
                            }
                            if has_str_var {
                                self.str_variadic_fns
                                    .insert(format!("{}.{}", type_name, name));
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Propagate alias imports: `import foo.bar as baz` → add baz to str_variadic_fns
        // and variadic_fn_info if the original is there. The import_path stores the
        // module-qualified target name (e.g. "core.write"), so look up by that.
        for entry in &self.report.symbol_table.entries {
            let sym = &entry.symbol;
            if matches!(sym.kind, SymbolKind::Function)
                && sym.is_import
                && let Some(path) = &sym.import_path
                && path != &entry.name
            {
                if self.str_variadic_fns.contains(path) {
                    self.str_variadic_fns.insert(entry.name.clone());
                }
                if let Some(&fixed) = self.variadic_fn_info.get(path) {
                    self.variadic_fn_info.insert(entry.name.clone(), fixed);
                }
            }
        }

        // Compute the set of functions reachable from main via the call graph.
        // Without main, every concrete callable is a root.
        let has_main = self.test_mode
            || program
                .items
                .iter()
                .any(|item| matches!(&item.node, ItemKind::Fn { name, .. } if name == "main"));

        // A dynamic receiver selects any implementation in its declared trait
        // target set. Retain those methods and their ordinary call dependencies
        // even though a dynamic call has no single named call-graph edge.
        let dynamic_traits = self
            .report
            .annotated_exprs
            .iter()
            .filter_map(|annotation| match annotation.ty.as_ref() {
                Some(TypeKind::Dyn { trait_name }) => Some(trait_name.clone()),
                _ => None,
            })
            .collect::<HashSet<_>>();
        let dynamic_roots = self
            .report
            .trait_impls
            .iter()
            .flat_map(|(ty, traits)| {
                traits
                    .iter()
                    .filter(|name| dynamic_traits.contains(*name))
                    .flat_map(|name| {
                        self.report
                            .trait_method_slots
                            .get(name)
                            .into_iter()
                            .flatten()
                    })
                    .map(move |method| format!("{ty}.{method}"))
            })
            .collect::<HashSet<_>>();
        let destructor_roots = collect_destructor_roots(program);
        let reachable: Option<std::collections::HashSet<String>> = if has_main {
            let mut set = std::collections::HashSet::new();
            if self.test_mode {
                set.extend(self.report.test_functions.iter().cloned());
            } else {
                set.insert("main".to_string());
            }
            // The project's exports are roots; library (prelude/std) exports
            // are kept only when referenced, e.g. as thread or context entries.
            // References name an export by its bare table name, while the
            // edges of its body use the module-qualified analysis name.
            let mut export_bodies: HashMap<String, String> = HashMap::new();
            for item in &program.items {
                if let ItemKind::Fn {
                    name, attributes, ..
                } = &item.node
                    && attributes.iter().any(|attribute| attribute.name == "export")
                {
                    let table_name = self.resolve_item_name(item.span, name, attributes);
                    if !self.is_library_span(item.span) {
                        set.insert(table_name.clone());
                    }
                    export_bodies.insert(table_name, self.analysis_fn_name(item.span, name));
                }
            }
            set.extend(dynamic_roots.iter().cloned());
            let mut queue = set.iter().cloned().collect::<Vec<_>>();
            while let Some(fn_name) = queue.pop() {
                if let Some(body) = export_bodies.get(&fn_name)
                    && set.insert(body.clone())
                {
                    queue.push(body.clone());
                }
                if let Some(targets) = self.report.dependency_graph.calls_from.get(&fn_name) {
                    for target in targets {
                        if set.insert(target.clone()) {
                            queue.push(target.clone());
                        }
                    }
                }
            }
            // @panic_handler functions are compiled under __quazi_panic_handler, while their
            // call edges retain the declared function name. Seed reachability with that
            // declaration so inherent methods and helpers used only by the handler are kept.
            if let Some(ph_name) = &user_panic_handler
                && set.insert(ph_name.clone())
            {
                let mut q2 = vec![ph_name.clone()];
                while let Some(fn_name) = q2.pop() {
                    if let Some(targets) = self.report.dependency_graph.calls_from.get(&fn_name) {
                        for target in targets {
                            if set.insert(target.clone()) {
                                q2.push(target.clone());
                            }
                        }
                    }
                }
            }
            // Generated cleanup calls destructors without call edges, so a
            // destructor is a root once reachable code can hold its type.
            self.extend_with_live_destructors(program, &destructor_roots, &mut set);
            Some(set)
        } else if let Some(excluded_paths) = &self.library_export_exclusions {
            let is_project_item = |span: Span| {
                self.source_files
                    .iter()
                    .find(|source| source.contains(span))
                    .is_none_or(|source| !excluded_paths.contains(Path::new(&source.path)))
            };
            let mut set = std::collections::HashSet::new();
            for item in &program.items {
                match &item.node {
                    ItemKind::Fn {
                        name,
                        attributes,
                        pub_fn: true,
                        ..
                    } if is_project_item(item.span) => {
                        set.insert(self.resolve_item_name(item.span, name, attributes));
                    }
                    ItemKind::Impl {
                        trait_ty,
                        for_ty,
                        methods,
                    } if is_project_item(item.span) => {
                        let type_name = type_kind_base_name(&for_ty.node);
                        for method in methods {
                            // A `free(self: T)` hook runs from consumers'
                            // generated cleanup whatever its visibility.
                            let hook = trait_ty.is_none()
                                && matches!(&method.node, ItemKind::Fn { name, params, .. }
                                    if name == "free"
                                        && params.first().is_some_and(|param| param.name == "self"
                                            && !matches!(param.ty.node, TypeKind::Ref { .. } | TypeKind::MutRef { .. })));
                            if matches!(&method.node, ItemKind::Fn { pub_fn: true, .. })
                                || trait_ty.is_some()
                                || hook
                            {
                                if let ItemKind::Fn { name, .. } = &method.node {
                                    set.insert(format!("{}.{}", type_name, name));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            let mut library_roots: Vec<String> = set.iter().cloned().collect();
            library_roots.sort();
            self.library_roots = library_roots;
            set.extend(dynamic_roots.iter().cloned());
            // Generated cleanup calls source destructors such as `String.free`;
            // without them a library would release owners without running them.
            set.extend(destructor_roots.iter().cloned());
            let mut queue = set.iter().cloned().collect::<Vec<_>>();
            while let Some(fn_name) = queue.pop() {
                if let Some(targets) = self.report.dependency_graph.calls_from.get(&fn_name) {
                    for target in targets {
                        if set.insert(target.clone()) {
                            queue.push(target.clone());
                        }
                    }
                }
            }
            // A QZI library exports no generics, and an uninstantiated generic
            // body has no code (its `T` has no layout): only the concrete
            // specializations the library uses are compiled.
            for item in &program.items {
                if let ItemKind::Fn {
                    name,
                    generic_params,
                    attributes,
                    body: Some(_),
                    ..
                } = &item.node
                    && !generic_params.is_empty()
                {
                    set.remove(&self.resolve_item_name(item.span, name, attributes));
                }
            }
            Some(set)
        } else {
            // Without `main`, every concrete callable is a root. Generic
            // templates have no layout for their parameters, so they and the
            // symbolic specializations they request are compiled only through
            // a concrete instantiation.
            let mut set: HashSet<String> = HashSet::new();
            for item in &program.items {
                match &item.node {
                    ItemKind::Fn {
                        name,
                        generic_params,
                        attributes,
                        ..
                    } if generic_params.is_empty() => {
                        set.insert(self.resolve_item_name(item.span, name, attributes));
                    }
                    ItemKind::Impl {
                        for_ty, methods, ..
                    } => {
                        let type_name = type_kind_base_name(&for_ty.node);
                        for method in methods {
                            if let ItemKind::Fn {
                                name,
                                generic_params,
                                ..
                            } = &method.node
                                && generic_params.is_empty()
                            {
                                let mangled = format!("{type_name}.{name}");
                                if self
                                    .report
                                    .impl_generic_params
                                    .get(&mangled)
                                    .is_none_or(Vec::is_empty)
                                {
                                    set.insert(mangled);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            set.extend(user_panic_handler.iter().cloned());
            set.extend(dynamic_roots.iter().cloned());
            set.extend(destructor_roots.iter().cloned());
            let mut queue = set.iter().cloned().collect::<Vec<_>>();
            while let Some(fn_name) = queue.pop() {
                if let Some(targets) = self.report.dependency_graph.calls_from.get(&fn_name) {
                    for target in targets {
                        if set.insert(target.clone()) {
                            queue.push(target.clone());
                        }
                    }
                }
            }
            Some(set)
        };

        let is_live = |name: &str| -> bool { reachable.as_ref().is_none_or(|r| r.contains(name)) };

        // Pass 1: assign each live function a table index.
        // Namespaced modules use `module.name`; entry files keep the bare name.
        let mut idx = 0usize;
        for item in &program.items {
            if let ItemKind::Fn {
                name, attributes, ..
            } = &item.node
            {
                let is_ph = attributes.iter().any(|a| a.name == "panic_handler");
                let is_export = attributes.iter().any(|a| a.name == "export");
                // When user has @panic_handler, skip the stdlib default.
                if name == "__quazi_panic_handler" && user_panic_handler.is_some() {
                    continue;
                }
                // @panic_handler fn is registered under the handler slot name.
                let index_name = if is_ph {
                    "__quazi_panic_handler".to_string()
                } else {
                    self.resolve_item_name(item.span, name, attributes)
                };
                // Library exports are compiled only when reachable.
                let live_export = is_export && !self.is_library_span(item.span);
                if is_live(&index_name) || is_ph || live_export {
                    let table_index = u16::try_from(idx)
                        .map_err(|_| "program exceeds the QZI function-table limit".to_string())?;
                    self.fn_index.insert(index_name.clone(), table_index);
                    idx += 1;
                }
            }
        }
        // Index live impl methods as "TypeName.method_name".
        for item in &program.items {
            if let ItemKind::Impl {
                for_ty, methods, ..
            } = &item.node
            {
                let type_name = type_kind_base_name(&for_ty.node);
                for method in methods {
                    if let ItemKind::Fn { name, .. } = &method.node {
                        let mangled = format!("{}.{}", type_name, name);
                        if is_live(&mangled) {
                            let table_index = u16::try_from(idx).map_err(|_| {
                                "program exceeds the QZI function-table limit".to_string()
                            })?;
                            self.fn_index.insert(mangled.clone(), table_index);
                            idx += 1;
                        }
                    }
                }
            }
        }

        // Index monomorphized specializations.
        for mono in &self.report.monomorphizations {
            if is_unresolved_layout_intrinsic_mono(mono, &self.layout_intrinsics, self.report) {
                continue;
            }
            let mono_name = &mono.mangled_name;
            // Only add if the specialized name is reachable.
            if is_live(mono_name) && !self.fn_index.contains_key(mono_name) {
                let table_index = u16::try_from(idx)
                    .map_err(|_| "program exceeds the QZI function-table limit".to_string())?;
                self.fn_index.insert(mono_name.clone(), table_index);
                idx += 1;
            }
        }

        // Add alias entries to fn_index: `import foo.bar as baz` → baz → same idx as bar.
        // These are extra name entries; the primary chunk name stays unchanged.
        let alias_entries: Vec<(String, u16)> = self
            .report
            .symbol_table
            .entries
            .iter()
            .filter_map(|entry| {
                let sym = &entry.symbol;
                if matches!(sym.kind, SymbolKind::Function)
                    && sym.is_import
                    && let Some(path) = &sym.import_path
                {
                    let leaf = path.rsplit('.').next().unwrap_or(path.as_str());
                    if leaf != entry.name {
                        // Namespaced imports live under their module-qualified name.
                        let lookup = {
                            let segs: Vec<&str> = path.split('.').collect();
                            if segs.len() >= 2 {
                                format!("{}.{}", segs[segs.len() - 2], segs[segs.len() - 1])
                            } else {
                                leaf.to_string()
                            }
                        };
                        if let Some(&orig_idx) = self.fn_index.get(&lookup)
                            && !self.fn_index.contains_key(&entry.name)
                        {
                            return Some((entry.name.clone(), orig_idx));
                        }
                    }
                }
                None
            })
            .collect();
        for (alias, orig_idx) in alias_entries {
            self.fn_index.insert(alias, orig_idx);
        }

        // Pass 2: compile each live function body.
        let mut chunks = Vec::new();
        for item in &program.items {
            if let ItemKind::Fn {
                name,
                generic_params,
                params,
                body,
                attributes,
                c_variadic,
                ..
            } = &item.node
            {
                if !item_cfg_active(attributes) {
                    continue;
                }
                let is_ph = attributes.iter().any(|a| a.name == "panic_handler");
                // Skip stdlib default handler when user has their own.
                if name == "__quazi_panic_handler" && user_panic_handler.is_some() {
                    continue;
                }
                // @panic_handler fn is compiled under the handler slot name.
                let compile_name = if is_ph {
                    "__quazi_panic_handler".to_string()
                } else {
                    self.resolve_item_name(item.span, name, attributes)
                };
                // Matches pass 1: library exports are compiled only when reachable.
                let is_export = attributes.iter().any(|a| a.name == "export")
                    && !self.is_library_span(item.span);
                if is_live(&compile_name) || is_ph || is_export {
                    let source_path = self.source_path_for_span(item.span);
                    let restored = if generic_params.is_empty() {
                        source_path
                            .as_deref()
                            .and_then(|path| self.restore_codegen_unit(&compile_name, path, &mut chunks))
                    } else {
                        None
                    };
                    let chunk = if let Some(chunk) = restored {
                        Some(chunk)
                    } else {
                        self.incremental_misses += 1;
                        self.compile_fn(
                            &compile_name,
                            params,
                            body.as_ref().map(|b| b as &Block),
                            attributes,
                            *c_variadic,
                            &mut chunks,
                        )?
                    };
                    if let Some(mut chunk) = chunk {
                        self.configure_native_symbol(&mut chunk, item.span);
                        if generic_params.is_empty()
                            && let Some(source_path) = source_path
                        {
                            incremental_unit_sources.insert(compile_name.clone(), source_path);
                        }
                        chunks.push(chunk);
                        if let Some(foreign) = self.foreign_exports.get(&compile_name).cloned() {
                            let adapter_name = export_adapter_name(&compile_name);
                            // The C entry exists exactly where its function does.
                            let mask = self.declared_targets.borrow().get(&compile_name).copied();
                            if let Some(mask) = mask {
                                self.declared_targets
                                    .borrow_mut()
                                    .insert(adapter_name.clone(), mask);
                            }
                            let adapter = self.export_adapter(adapter_name, foreign, &compile_name, params);
                            chunks.push(adapter);
                        }
                    }
                }
            }
        }
        // Compile live impl methods.
        // A method of a type whose parameters carry trait bounds (`struct
        // Map[K: Hash, V]`) calls bound methods on `K`: it has code only per
        // specialization, so its erased template is not compiled.
        let bounded_types: std::collections::HashSet<String> = program
            .items
            .iter()
            .filter_map(|item| match &item.node {
                ItemKind::Struct { name, attributes, .. }
                | ItemKind::Enum { name, attributes, .. }
                    if attributes.iter().any(|attribute| attribute.name == "bound") =>
                {
                    Some(name.clone())
                }
                _ => None,
            })
            .collect();
        for item in &program.items {
            if let ItemKind::Impl {
                for_ty, methods, ..
            } = &item.node
            {
                let type_name = type_kind_base_name(&for_ty.node);
                for method in methods {
                    if let ItemKind::Fn {
                        name,
                        generic_params,
                        params,
                        body,
                        attributes,
                        c_variadic,
                        ..
                    } = &method.node
                    {
                        if !item_cfg_active(attributes) {
                            continue;
                        }
                        let bounded_template = attributes
                            .iter()
                            .any(|attribute| attribute.name == "bound")
                            || matches!(&for_ty.node, TypeKind::Named { name, type_args }
                                if !type_args.is_empty() && bounded_types.contains(name));
                        if bounded_template {
                            continue;
                        }
                        let mangled = format!("{}.{}", type_name, name);
                        if is_live(&mangled) {
                            let source_path = self.source_path_for_span(method.span);
                            let restored = if generic_params.is_empty() {
                                source_path
                                    .as_deref()
                                    .and_then(|path| self.restore_codegen_unit(&mangled, path, &mut chunks))
                            } else {
                                None
                            };
                            let chunk = if let Some(chunk) = restored {
                                Some(chunk)
                            } else {
                                self.incremental_misses += 1;
                                self.compile_fn(
                                    &mangled,
                                    params,
                                    body.as_ref().map(|b| b as &Block),
                                    attributes,
                                    *c_variadic,
                                    &mut chunks,
                                )?
                            };
                            if let Some(mut chunk) = chunk {
                                self.configure_native_symbol(&mut chunk, method.span);
                                if generic_params.is_empty()
                                    && let Some(source_path) = source_path
                                {
                                    incremental_unit_sources.insert(mangled.clone(), source_path);
                                }
                                chunks.push(chunk);
                            }
                        }
                    }
                }
            }
        }

        // Compile monomorphized specializations (top-level fns and impl methods).
        let monos: Vec<_> = self.report.monomorphizations.clone();
        for mono in &monos {
            if is_unresolved_layout_intrinsic_mono(mono, &self.layout_intrinsics, self.report) {
                continue;
            }
            let mono_name = &mono.mangled_name;
            if !self.fn_index.contains_key(mono_name) {
                continue;
            }
            // Already compiled? Skip duplicate.
            if chunks.iter().any(|c| c.name == *mono_name) {
                continue;
            }

            if mono.fn_name.contains('.') {
                // Could be an impl method ("TypeName.method") or a module-namespaced
                // top-level generic function ("module.fn"). Try impl blocks first.
                let (type_part, method_part) = mono.fn_name.split_once('.').unwrap();
                // `struct Owner[T: Trait]` bounds every method of its impls.
                let owner_bounds: Vec<Attribute> = program
                    .items
                    .iter()
                    .find_map(|item| match &item.node {
                        ItemKind::Struct { name, attributes, .. } if name == type_part => Some(
                            attributes
                                .iter()
                                .filter(|attribute| attribute.name == "bound")
                                .cloned()
                                .collect(),
                        ),
                        _ => None,
                    })
                    .unwrap_or_default();
                let mut found = false;
                for item in &program.items {
                    if let ItemKind::Impl {
                        for_ty, methods, ..
                    } = &item.node
                    {
                        if type_kind_base_name(&for_ty.node) != type_part {
                            continue;
                        }
                        for m in methods {
                            if let ItemKind::Fn {
                                name,
                                params,
                                body,
                                attributes,
                                generic_params,
                                c_variadic,
                                ..
                            } = &m.node
                            {
                                if name != method_part {
                                    continue;
                                }
                                // A bounded method's symbolic specialization
                                // (`entry<T>` recorded inside another generic
                                // body) has no concrete bound targets; each
                                // concrete specialization is compiled instead.
                                let bounded: Vec<Attribute> =
                                    attributes.iter().chain(&owner_bounds).cloned().collect();
                                if self.symbolic_bounded_specialization(&bounded, &mono.type_args) {
                                    found = true;
                                    break;
                                }
                                // Build substitution: struct-level generic params first, then method-level.
                                let struct_params = self
                                    .report
                                    .impl_generic_params
                                    .get(&mono.fn_name)
                                    .cloned()
                                    .unwrap_or_default();
                                let target_args = match &for_ty.node {
                                    TypeKind::Named { type_args, .. } => type_args.as_slice(),
                                    _ => &[],
                                };
                                // A call without a receiver (`P.mk(x)` of `impl
                                // P[B, i64]`) carries the impl's parameters, a
                                // method call the struct's arguments (as
                                // `bc_specialization_substitution` tells them
                                // apart).
                                let mut subst = HashMap::new();
                                let own_at = if mono.type_args.len() == target_args.len() + generic_params.len() {
                                    for (argument, actual) in target_args.iter().zip(&mono.type_args) {
                                        if let TypeKind::Named { name, type_args } = &argument.node
                                            && type_args.is_empty()
                                            && struct_params.contains(name)
                                        {
                                            subst.insert(name.clone(), actual.clone());
                                        }
                                    }
                                    target_args.len()
                                } else if mono.type_args.len() == struct_params.len() + generic_params.len() {
                                    subst.extend(struct_params.iter().cloned().zip(mono.type_args.iter().cloned()));
                                    struct_params.len()
                                } else {
                                    return Err(format!("missing impl type argument for `{mono_name}`"));
                                };
                                for (param, actual) in generic_params.iter().zip(&mono.type_args[own_at..]) {
                                    subst.insert(param.clone(), actual.clone());
                                }
                                if let Some(mut chunk) = self.compile_fn_with_subst(
                                    mono_name,
                                    params,
                                    body.as_ref().map(|b| b as &Block),
                                    attributes,
                                    *c_variadic,
                                    &mut chunks,
                                    subst,
                                )? {
                                    self.configure_native_symbol(&mut chunk, m.span);
                                    chunks.push(chunk);
                                }
                                found = true;
                                break;
                            }
                        }
                        if found {
                            break;
                        }
                    }
                }
                // If no impl block matched, fall through to top-level lookup. This handles
                // module-namespaced generic functions, e.g. `ffi.nullptr` whose fn_name
                // contains a dot but is not an impl method.
                if !found {
                    let original = program.items.iter().find(|item| {
                        if let ItemKind::Fn {
                            name, attributes, ..
                        } = &item.node
                        {
                            self.resolve_item_name(item.span, name, attributes) == mono.fn_name
                        } else {
                            false
                        }
                    });
                    if let Some(Item {
                        span,
                        node:
                            ItemKind::Fn {
                                params,
                                body,
                                attributes,
                                generic_params,
                                c_variadic,
                                ..
                            },
                        ..
                    }) = original
                    {
                        if self.symbolic_bounded_specialization(attributes, &mono.type_args) {
                            continue;
                        }
                        let subst: HashMap<String, TypeKind> = generic_params
                            .iter()
                            .zip(mono.type_args.iter())
                            .map(|(p, t)| (p.clone(), t.clone()))
                            .collect();
                        if let Some(mut chunk) = self.compile_fn_with_subst(
                            mono_name,
                            params,
                            body.as_ref().map(|b| b as &Block),
                            attributes,
                            *c_variadic,
                            &mut chunks,
                            subst,
                        )? {
                            self.configure_native_symbol(&mut chunk, *span);
                            chunks.push(chunk);
                        }
                    }
                }
            } else {
                // Top-level function (bare name, no dot).
                let original = program.items.iter().find(|item| {
                    if let ItemKind::Fn {
                        name, attributes, ..
                    } = &item.node
                    {
                        self.resolve_item_name(item.span, name, attributes) == mono.fn_name
                    } else {
                        false
                    }
                });
                if let Some(Item {
                    span,
                    node:
                        ItemKind::Fn {
                            params,
                            body,
                            attributes,
                            generic_params,
                            c_variadic,
                            ..
                        },
                    ..
                }) = original
                {
                    if self.symbolic_bounded_specialization(attributes, &mono.type_args) {
                        continue;
                    }
                    let subst: HashMap<String, TypeKind> = generic_params
                        .iter()
                        .zip(mono.type_args.iter())
                        .map(|(p, t)| (p.clone(), t.clone()))
                        .collect();
                    if let Some(mut chunk) = self.compile_fn_with_subst(
                        mono_name,
                        params,
                        body.as_ref().map(|b| b as &Block),
                        attributes,
                        *c_variadic,
                        &mut chunks,
                        subst,
                    )? {
                        self.configure_native_symbol(&mut chunk, *span);
                        chunks.push(chunk);
                    }
                }
            }
        }

        for chunk in &mut chunks {
            chunk.bind_named_calls(&self.fn_index)?;
        }
        // Preserve reusable, pre-WPO function units. Restored and freshly compiled
        // chunks enter the same global optimization pipeline below.
        self.capture_codegen_snapshot(&chunks, &incremental_unit_sources);
        self.optimize_and_bind_calls(chunks)
    }

    /// Finish the function table after each body has been lowered.
    fn optimize_and_bind_calls(&mut self, mut chunks: Vec<Chunk>) -> Result<Vec<Chunk>, String> {
        // Post-pass: inline small functions that are inline candidates.
        let inline_set: std::collections::HashSet<String> = self
            .report
            .inline_candidates
            .iter()
            .map(|c| c.name.clone())
            .collect();

        // Variadic intrinsics must always be inlined so the caller's actual arg count
        // propagates into the Intrinsic instruction's flags field.  They have no AST
        // body so the semantic pass never adds them to inline_candidates; we include
        // them here unconditionally.
        let has_variadic_intrinsics = chunks.iter().any(|c| c.variadic && c.intrinsic);

        if !inline_set.is_empty() || has_variadic_intrinsics {
            // Build a snapshot of callee chunks before mutating.
            let callee_map: std::collections::HashMap<String, Chunk> = chunks
                .iter()
                .filter(|c| inline_set.contains(&c.name) || (c.variadic && c.intrinsic))
                .map(|c| (c.name.clone(), c.clone()))
                .collect();

            // Build reverse index: fn_idx -> name
            // Build reverse index: fn_idx → primary chunk name.
            // When aliases share an idx, prefer the name that matches an actual chunk.
            let chunk_name_set: std::collections::HashSet<&str> =
                chunks.iter().map(|c| c.name.as_str()).collect();
            let idx_to_name: std::collections::HashMap<u16, String> = {
                let mut map = std::collections::HashMap::new();
                for (name, &idx) in &self.fn_index {
                    let is_primary = chunk_name_set.contains(name.as_str());
                    if is_primary || !map.contains_key(&idx) {
                        map.insert(idx, name.clone());
                    }
                }
                map
            };

            for chunk in &mut chunks {
                let mut i = 0;
                while i < chunk.code.len() {
                    let instr = chunk.code[i];
                    if instr.opcode != Opcode::CallIdx as u8 {
                        i += 1;
                        continue;
                    }

                    let (dst, fn_idx) = instr.ri16();
                    let Some(callee_name) = idx_to_name.get(&fn_idx) else {
                        i += 1;
                        continue;
                    };
                    let Some(callee) = callee_map.get(callee_name) else {
                        i += 1;
                        continue;
                    };

                    // Skip inlining if callee contains jump instructions — jump targets are
                    // callee-relative offsets and the inline pass does not remap them.
                    let has_jumps = callee.code.iter().any(|ins| {
                        let op = ins.opcode;
                        op == Opcode::Jmp as u8
                            || op == Opcode::Je as u8
                            || op == Opcode::Jne as u8
                            || op == Opcode::Jg as u8
                            || op == Opcode::Jge as u8
                            || op == Opcode::Jl as u8
                            || op == Opcode::Jle as u8
                            || op == Opcode::Ja as u8
                            || op == Opcode::Jb as u8
                            || op == Opcode::Jz as u8
                            || op == Opcode::Jnz as u8
                            || op == Opcode::SetPad as u8
                            || op == Opcode::PadBegin as u8
                    });
                    if has_jumps {
                        i += 1;
                        continue;
                    }

                    // The inline pass only knows how to move a single return
                    // register into the caller's destination. Multi-slot
                    // register-block returns use a hidden sret buffer and are
                    // left as real calls until the inline expander is generalized.
                    let result_slots = self
                        .fn_value_layouts
                        .get(callee_name.as_str())
                        .and_then(|layout| layout.result.layout.slot_count())
                        .unwrap_or(1);
                    if result_slots > 1 {
                        i += 1;
                        continue;
                    }

                    // The call's cleanup-pad marker (D-041) sits between its
                    // arguments and the call; it stays first in the inlined
                    // code so calls inside it unwind with the caller's pad.
                    let set_pad = (i > 0 && chunk.code[i - 1].opcode == Opcode::SetPad as u8)
                        .then(|| chunk.code[i - 1]);
                    let args_end = if set_pad.is_some() { i - 1 } else { i };
                    // Collect preceding CallArg instructions.
                    let (call_start, arg_regs) = if callee.variadic {
                        // Variadic: scan backward for all consecutive CallArgs.
                        let mut start = args_end;
                        while start > 0 && chunk.code[start - 1].opcode == Opcode::CallArg as u8 {
                            start -= 1;
                        }
                        let min_args = callee.param_count.saturating_sub(1);
                        if args_end - start < min_args {
                            i += 1;
                            continue;
                        }
                        let regs: Vec<u8> =
                            chunk.code[start..args_end].iter().map(|ins| ins.ops[0]).collect();
                        (start, regs)
                    } else {
                        let arg_count = callee.param_count;
                        if args_end < arg_count {
                            i += 1;
                            continue;
                        }
                        let start = args_end - arg_count;
                        let all_callargs = chunk.code[start..args_end]
                            .iter()
                            .all(|ins| ins.opcode == Opcode::CallArg as u8);
                        if !all_callargs {
                            i += 1;
                            continue;
                        }
                        let regs: Vec<u8> =
                            chunk.code[start..args_end].iter().map(|ins| ins.ops[0]).collect();
                        (start, regs)
                    };

                    if arg_regs.len() > u8::MAX as usize {
                        return Err(format!(
                            "call in `{}` passes more than {} QZI register arguments",
                            chunk.name,
                            u8::MAX
                        ));
                    }
                    let base = chunk.reg_count;
                    let needed = callee.reg_count.max(arg_regs.len() as u8);
                    let Some(inlined_reg_count) = base.checked_add(needed) else {
                        // Inlining is optional. Keep the call when the combined virtual
                        // frame would exceed the QZI register encoding.
                        i += 1;
                        continue;
                    };
                    if chunk.constants.len() + callee.constants.len() > u16::MAX as usize {
                        i += 1;
                        continue;
                    }

                    // Merge callee's constant pool into caller's, recording index offset.
                    let const_base = chunk.constants.len() as u16;
                    for entry in &callee.constants {
                        chunk.constants.push(entry.clone());
                    }

                    // Remap and inline.
                    let remap = |r: u8| base + r;
                    let inlined_blocks: Vec<(u8, u8)> = callee
                        .reserved_blocks
                        .iter()
                        .map(|&(block, count)| (base + block, count))
                        .collect();
                    chunk.reserved_blocks.extend(inlined_blocks);

                    let mut inlined: Vec<crate::bytecode::instruction::Instruction> =
                        set_pad.into_iter().collect();

                    // Copy args into callee's param registers (base+0, base+1, ...).
                    for (k, &arg) in arg_regs.iter().enumerate() {
                        let param_reg = remap(k as u8);
                        if param_reg != arg {
                            inlined.push(rrr(Opcode::Mov, param_reg, arg, 0));
                        }
                    }

                    // Remap callee body, drop final Ret.
                    let body: &[_] = if callee
                        .code
                        .last()
                        .map(|x| x.opcode == Opcode::Ret as u8)
                        .unwrap_or(false)
                    {
                        &callee.code[..callee.code.len() - 1]
                    } else {
                        &callee.code[..]
                    };

                    for &ins in body {
                        let mut r = ins;
                        remap_instr_regs(&mut r, remap);
                        // Remap MovConst constant pool index.
                        if r.opcode == Opcode::MovConst as u8 {
                            let old_idx = u16::from_le_bytes([r.ops[1], r.ops[2]]);
                            let new_idx = old_idx + const_base;
                            let bytes = new_idx.to_le_bytes();
                            r.ops[1] = bytes[0];
                            r.ops[2] = bytes[1];
                        }
                        // For variadic intrinsics, update flags to the actual call-site
                        // arg count (flags was fixed at declaration param_count).
                        if r.opcode == Opcode::Intrinsic as u8 && callee.variadic {
                            r.flags = arg_regs.len() as u8;
                        }
                        inlined.push(r);
                    }

                    // Move return value (base+0 = remapped r0) to dst.
                    let ret_reg = remap(0);
                    if ret_reg != dst {
                        inlined.push(rrr(Opcode::Mov, dst, ret_reg, 0));
                    }

                    // Replace the CallArg* + CallIdx range.
                    let old_len = i - call_start + 1;
                    let new_len = inlined.len();
                    chunk.code.splice(call_start..=i, inlined);

                    // After the splice, any absolute jump targets that pointed past the
                    // replaced range must be adjusted by the size delta.  Targets inside
                    // the old range (the callarg/callidx instructions themselves) should
                    // never be jump destinations, so we leave them as-is.
                    let delta = new_len as isize - old_len as isize;
                    if delta != 0 {
                        let splice_end = call_start + old_len;
                        for instr in chunk.code.iter_mut() {
                            let is_jump = matches!(
                                instr.opcode,
                                x if x == Opcode::Jmp as u8
                                    || x == Opcode::Je as u8
                                    || x == Opcode::Jne as u8
                                    || x == Opcode::Jg as u8
                                    || x == Opcode::Jge as u8
                                    || x == Opcode::Jl as u8
                                    || x == Opcode::Jle as u8
                                    || x == Opcode::Ja as u8
                                    || x == Opcode::Jb as u8
                                    || x == Opcode::Jz as u8
                                    || x == Opcode::Jnz as u8
                            ) || (instr.opcode == Opcode::SetPad as u8
                                && u16::from_le_bytes([instr.ops[1], instr.ops[2]])
                                    != crate::bytecode::chunk::NO_PAD);
                            if is_jump {
                                let target =
                                    u16::from_le_bytes([instr.ops[1], instr.ops[2]]) as isize;
                                if target >= splice_end as isize {
                                    let adjusted = target + delta;
                                    let new_target = u16::try_from(adjusted).map_err(|_| {
                                        format!(
                                            "inlining `{}` makes a jump target unrepresentable",
                                            callee.name
                                        )
                                    })?;
                                    let [lo, hi] = new_target.to_le_bytes();
                                    instr.ops[1] = lo;
                                    instr.ops[2] = hi;
                                }
                            }
                        }
                    }

                    // For variadic callees the actual slot count is arg_regs.len()
                    // (may exceed callee.reg_count which was fixed at declaration time).
                    chunk.reg_count = inlined_reg_count;
                    // Adjust i: we removed (arg_count + 1) instrs, restart from call_start.
                    i = call_start;
                }
            }
        }

        // Variadic intrinsic chunks were fully inlined at every call site above.
        // Replace their bodies with a single Ret so the encoder emits a tiny stub
        // (~20 bytes) instead of the full expanded implementation (~300+ bytes).
        for chunk in &mut chunks {
            if chunk.variadic && chunk.intrinsic {
                chunk.code = vec![rrr(Opcode::Ret, 0, 0, 0)];
                chunk.constants.clear();
                chunk.reg_count = 0;
            }
        }

        // Dead chunk elimination: inline candidates with no remaining call sites
        // and no fn-pointer references are removed entirely, shrinking the binary.
        // fn_index stores both primary names and module-qualified aliases for the
        // same chunk (same idx value). We work on idx values, not names, so that
        // all aliases of a dead chunk are removed together.
        if !inline_set.is_empty() {
            let live_idx: HashSet<u16> = chunks
                .iter()
                .flat_map(|c| c.code.iter())
                .filter(|ins| ins.opcode == Opcode::CallIdx as u8)
                .map(|ins| u16::from_le_bytes([ins.ops[1], ins.ops[2]]))
                .collect();

            let fn_addr_refs: HashSet<&str> = chunks
                .iter()
                .flat_map(|chunk| &chunk.constants)
                .flat_map(|constant| match constant {
                    ConstPoolEntry::FnAddr(name) => std::slice::from_ref(name),
                    ConstPoolEntry::Vtable(layout) => layout.methods.as_slice(),
                    _ => &[],
                })
                .map(String::as_str)
                .collect();

            // Dead idx set: inline candidate, no remaining CallIdx, no FnAddr ref.
            let dead_indices: HashSet<u16> = inline_set
                .iter()
                .filter_map(|name| self.fn_index.get(name).copied())
                .filter(|&idx| !live_idx.contains(&idx))
                .filter(|idx| {
                    // Guard: no name mapping to this idx is referenced via fn-pointer.
                    !self
                        .fn_index
                        .iter()
                        .any(|(n, &i)| i == *idx && fn_addr_refs.contains(n.as_str()))
                })
                .collect();

            if !dead_indices.is_empty() {
                // Drop dead chunks (by primary name lookup).
                chunks.retain(|c| {
                    self.fn_index
                        .get(&c.name)
                        .is_none_or(|&idx| !dead_indices.contains(&idx))
                });

                // Remove ALL fn_index entries (primaries + aliases) for dead indices.
                self.fn_index.retain(|_, idx| !dead_indices.contains(idx));

                // Build old→new mapping from unique live indices (deduplicates aliases).
                let old_to_new: HashMap<u16, u16> = {
                    let mut seen = HashSet::new();
                    let mut sorted: Vec<u16> = self
                        .fn_index
                        .values()
                        .copied()
                        .filter(|i| seen.insert(*i))
                        .collect();
                    sorted.sort_unstable();
                    sorted
                        .iter()
                        .enumerate()
                        .map(|(new, &old)| (old, new as u16))
                        .collect()
                };

                // Patch all CallIdx operands.
                for chunk in &mut chunks {
                    for ins in &mut chunk.code {
                        if ins.opcode == Opcode::CallIdx as u8 {
                            let old = u16::from_le_bytes([ins.ops[1], ins.ops[2]]);
                            if let Some(&new) = old_to_new.get(&old) {
                                let [lo, hi] = new.to_le_bytes();
                                ins.ops[1] = lo;
                                ins.ops[2] = hi;
                            }
                        }
                    }
                }

                // Re-densify fn_index values.
                for idx in self.fn_index.values_mut() {
                    if let Some(&new) = old_to_new.get(idx) {
                        *idx = new;
                    }
                }
            }
        }

        // Cross-basic-block constant propagation and folding (P2 optimisation).
        // Runs after inline expansion so inlined constants are visible across BBs.
        for chunk in &mut chunks {
            crate::bytecode::constprop::const_prop_fold(chunk);
        }

        // Cleanup pads (D-041) run only when a panic ends a qoroutine or an
        // isolated thread; a closed program that can do neither drops them
        // here, before register allocation. Libraries and programs with QZI
        // dependencies keep them: linked code may isolate, and every copy of
        // a shared body (a prelude function) must stay identical. Their
        // native build drops unused pads after linking (`strip_unused_pads`).
        if self.report.closed_program && !self.links_qzi_dependencies {
            crate::bytecode::chunk::strip_unused_pads(&mut chunks);
        }

        // Dead register elimination then linear-scan slot sharing.
        for chunk in &mut chunks {
            crate::bytecode::regalloc::simplify_control_flow(chunk);
            crate::bytecode::regalloc::elim_dead_regs(chunk);
            // Removing dead definitions can leave a jump to the next instruction.
            crate::bytecode::regalloc::simplify_control_flow(chunk);
            crate::bytecode::regalloc::elim_redundant_pads(chunk);
            crate::bytecode::regalloc::linear_scan_alloc(chunk);
            crate::bytecode::regalloc::order_slots_by_use(chunk);
        }

        // Reorder chunks so regular functions occupy their fn_index slot.
        // Closures created during Pass 2 are inserted inline into `chunks` before
        // the enclosing function's chunk, which shifts subsequent entries and breaks
        // the fn_index ↔ fn_table position correspondence used by CallIdx.
        // Fix: place each chunk that has an fn_index entry at that position; append
        // all closure/anonymous chunks (no fn_index entry) at the end.
        {
            // Function indices can contain holes after imports, conditional items, or
            // optimisation remove a function. Flattening an indexed Option vector used
            // to shift every later chunk without rewriting CallIdx, so a call could land
            // in an unrelated function (including recursively in `main`). Compact from
            // the chunks that actually exist and rewrite every index atomically.
            let mut indexed: Vec<(u16, Chunk)> = Vec::new();
            let mut closures: Vec<Chunk> = Vec::new();
            for chunk in chunks {
                if let Some(&idx) = self.fn_index.get(&chunk.name) {
                    indexed.push((idx, chunk));
                } else {
                    closures.push(chunk);
                }
            }
            indexed.sort_unstable_by_key(|(idx, _)| *idx);

            let mut old_to_new = HashMap::with_capacity(indexed.len());
            for (new_idx, (old_idx, chunk)) in indexed.iter().enumerate() {
                let new_idx = u16::try_from(new_idx)
                    .map_err(|_| "program exceeds the QZI function-table limit".to_string())?;
                if old_to_new.insert(*old_idx, new_idx).is_some() {
                    return Err(format!(
                        "internal error: duplicate QZI function index {} while placing `{}`",
                        old_idx, chunk.name
                    ));
                }
            }

            let mut external_symbols: HashMap<u16, String> = HashMap::new();
            for (name, index) in &self.fn_index {
                if old_to_new.contains_key(index) {
                    continue;
                }
                let replace = external_symbols
                    .get(index)
                    .is_none_or(|current| !current.contains('.') && name.contains('.'));
                if replace {
                    external_symbols.insert(*index, name.clone());
                }
            }
            let mut pending_external = Vec::new();

            for (_, chunk) in &mut indexed {
                for (instruction_index, ins) in chunk.code.iter_mut().enumerate() {
                    if ins.opcode == Opcode::CallIdx as u8 {
                        let old_idx = u16::from_le_bytes([ins.ops[1], ins.ops[2]]);
                        let Some(&new_idx) = old_to_new.get(&old_idx) else {
                            let symbol = external_symbols.get(&old_idx).ok_or_else(|| {
                                format!(
                                    "internal error: `{}` calls missing QZI function index {}",
                                    chunk.name, old_idx
                                )
                            })?;
                            pending_external.push((
                                chunk.name.clone(),
                                instruction_index,
                                symbol.clone(),
                            ));
                            ins.ops[1] = 0;
                            ins.ops[2] = 0;
                            continue;
                        };
                        let [lo, hi] = new_idx.to_le_bytes();
                        ins.ops[1] = lo;
                        ins.ops[2] = hi;
                    }
                }
            }
            for chunk in &mut closures {
                for (instruction_index, ins) in chunk.code.iter_mut().enumerate() {
                    if ins.opcode == Opcode::CallIdx as u8 {
                        let old_idx = u16::from_le_bytes([ins.ops[1], ins.ops[2]]);
                        let Some(&new_idx) = old_to_new.get(&old_idx) else {
                            let symbol = external_symbols.get(&old_idx).ok_or_else(|| {
                                format!(
                                    "internal error: `{}` calls missing QZI function index {}",
                                    chunk.name, old_idx
                                )
                            })?;
                            pending_external.push((
                                chunk.name.clone(),
                                instruction_index,
                                symbol.clone(),
                            ));
                            ins.ops[1] = 0;
                            ins.ops[2] = 0;
                            continue;
                        };
                        let [lo, hi] = new_idx.to_le_bytes();
                        ins.ops[1] = lo;
                        ins.ops[2] = hi;
                    }
                }
            }

            self.fn_index.retain(|_, idx| old_to_new.contains_key(idx));
            for idx in self.fn_index.values_mut() {
                *idx = old_to_new[idx];
            }
            chunks = indexed
                .into_iter()
                .map(|(_, chunk)| chunk)
                .chain(closures)
                .collect();
            for (caller, instruction_index, symbol) in pending_external {
                let chunk_index = chunks
                    .iter()
                    .position(|chunk| chunk.name == caller)
                    .ok_or_else(|| format!("internal error: missing QZI caller `{caller}`"))?;
                self.external_call_relocations.push(QziCallRelocation {
                    chunk_index: u32::try_from(chunk_index)
                        .map_err(|_| "too many QZI chunks".to_string())?,
                    instruction_index: u32::try_from(instruction_index)
                        .map_err(|_| "QZI function has too many instructions".to_string())?,
                    symbol,
                });
            }
        }

        for chunk in &chunks {
            if chunk.code.len() > u16::MAX as usize {
                return Err(format!(
                    "function `{}` has {} instructions, exceeding the QZI jump-address limit",
                    chunk.name,
                    chunk.code.len()
                ));
            }
            if chunk.constants.len() > u16::MAX as usize {
                return Err(format!(
                    "function `{}` has too many constants for QZI",
                    chunk.name
                ));
            }
        }
        if let Some(error) = self.resolution_errors.borrow().first() {
            return Err(format!("code generation type resolution failed: {error}"));
        }
        crate::bytecode::chunk::validate_qzi_chunks(&chunks)
            .map_err(|error| format!("invalid generated bytecode: {error}"))?;
        Ok(chunks)
    }

    fn compile_fn(
        &self,
        name: &str,
        params: &[crate::parser::ast::Param],
        body: Option<&Block>,
        attributes: &[crate::parser::ast::Attribute],
        c_variadic: bool,
        output_chunks: &mut Vec<Chunk>,
    ) -> Result<Option<Chunk>, String> {
        self.compile_fn_with_subst(
            name,
            params,
            body,
            attributes,
            c_variadic,
            output_chunks,
            HashMap::new(),
        )
    }

    fn compile_fn_with_subst(
        &self,
        name: &str,
        params: &[crate::parser::ast::Param],
        body: Option<&Block>,
        attributes: &[crate::parser::ast::Attribute],
        c_variadic: bool,
        output_chunks: &mut Vec<Chunk>,
        type_subst: HashMap<String, TypeKind>,
    ) -> Result<Option<Chunk>, String> {
        self.declared_targets.borrow_mut().insert(
            name.to_string(),
            crate::semantic::target_views::declared_targets(attributes).unwrap_or(u8::MAX),
        );
        if params.len() > u8::MAX as usize {
            return Err(format!(
                "function `{name}` has {} parameters, exceeding the QZI limit of {}",
                params.len(),
                u8::MAX
            ));
        }
        // @intrinsic: emit a platform-neutral Intrinsic instruction.
        if let Some(attr) = attributes.iter().find(|a| a.name == "intrinsic") {
            return Ok(Some(self.compile_intrinsic_fn(
                name,
                params,
                attr,
                &type_subst,
            )?));
        }

        // @syscall: emit a single Syscall instruction instead of the function body.
        if let Some(attr) = attributes.iter().find(|a| a.name == "syscall") {
            return Ok(Some(self.compile_syscall_fn(name, params, attr)));
        }

        // @api: emit a single CallExt instruction instead of the function body.
        if let Some(attr) = attributes.iter().find(|a| a.name == "api") {
            return Ok(Some(self.compile_api_fn(name, params, attr, c_variadic)));
        }

        // Bodyless declaration — no code to emit; linker must resolve calls.
        let Some(body) = body else {
            return Ok(None);
        };

        // Parameter binding is driven by the recorded internal-ABI layouts so
        // multi-slot values (fixed arrays, and later owned generic blocks) occupy
        // consecutive virtual registers. The chunk's `param_count` becomes the
        // total number of parameter slots, not the logical parameter count.
        // Functions returning more than one slot receive a hidden sret pointer
        // in r0; explicit parameters start at r1.
        let has_variadic = params.last().map(|p| p.variadic).unwrap_or(false);
        let layouts = self.fn_value_layouts.get(name);
        let result_slots = layouts
            .and_then(|layout| layout.result.layout.slot_count())
            .unwrap_or(1);
        let needs_sret = result_slots > 1;
        let effective_param_count = layouts
            .map(|layout| {
                // A `void` parameter still takes one register, as in the
                // indirect-call and forwarder ABI (plan C20ea: a direct
                // caller passing none shifted every later argument).
                let fixed_slots: usize = layout
                    .params
                    .iter()
                    .map(|param| param.layout.slot_count().unwrap_or(1).max(1))
                    .sum();
                let sret_slot = if needs_sret { 1 } else { 0 };
                fixed_slots
                    + sret_slot
                    + if layout.variadic_element.is_some() {
                        2
                    } else {
                        0
                    }
            })
            .unwrap_or_else(|| params.len() + if has_variadic { 1 } else { 0 });
        let mut fc = FnCompiler::new(
            name,
            effective_param_count,
            &self.fn_index,
            &self.contiguous_element_containers,
            &self.const_map,
            &self.type_map,
            &self.autoderef_map,
            &self.import_names,
            &self.report.struct_defs,
            &self.report.struct_sizes,
            &self.report.struct_field_offsets,
            &self.report.struct_alignments,
            &self.report.bit_field_layouts,
            &self.report.repr_c_structs,
            &self.report.type_aliases,
            &self.foreign_imports,
            &self.report.foreign_globals,
            &self.report.trait_impls,
            &self.variadic_fn_info,
            &self.report.enum_defs,
            &self.report.enum_payloads,
            &self.report.explicit_shared_receiver_methods,
            &self.report.explicit_exclusive_receiver_methods,
            &self.report.consuming_receiver_methods,
            &self.str_variadic_fns,
            &self.variadic_intrinsic_fns,
            &self.layout_intrinsics,
            &self.runtime_panic,
            &self.report.monomorphizations,
            &self.fn_value_layouts,
            &self.report.trait_method_slots,
            &self.report.trait_method_signatures,
            output_chunks,
            type_subst,
            &self.named_call_slots,
            &self.source_files,
            &self.report.annotated_exprs,
            &self.annotation_positions,
            &self.report.terminal_statements,
            &self.report.match_pattern_tags,
            Rc::clone(&self.resolution_errors),
            self.callable_bound_names(name),
            self.report
                .symbol_table
                .entries
                .iter()
                .find(|entry| entry.scope_depth == 0 && entry.name == "fmt.format")
                .and_then(|entry| entry.symbol.ty.as_ref())
                .map(|ty| self.resolve_type_for_layout(ty, &HashMap::new())),
            &self.report.symbol_table,
            &self.report.impl_generic_params,
            &self.report.checked_string_abi,
            &self.report.type_name_bindings,
            &self.report.struct_generic_params,
        );
        // The function owns ordinary by-value parameters. A bare inherent
        // receiver is likewise owned, except in its `.free` destructor: that
        // hook performs the destruction itself and must not recursively invoke
        // its own cleanup action.
        fc.drop_scopes.push(Vec::new());
        fc.chunk.pad_tracking = Some(crate::bytecode::chunk::PadTracking::default());
        if needs_sret {
            let sret_reg = fc.alloc_reg();
            fc.regs.insert("__quazi_sret".to_string(), sret_reg);
        }
        let mut parameter_drops = Vec::new();
        let mut variadic_tail = None;
        for (index, p) in params.iter().enumerate() {
            if p.variadic {
                let pointer = fc.bind(p.name.clone());
                fc.local_types
                    .insert(p.name.clone(), fc.resolve_type(&p.ty.node));
                let length = fc.bind(format!("__len_{}", p.name));
                // The callee owns the packed elements (plan item 49).
                let element_ty = fc.resolve_type(&p.ty.node);
                if let Some(element) = fc.drop_action_for_type(&element_ty) {
                    let element_slots = crate::runtime_layout::runtime_value_layout(&element_ty)
                        .slot_count()
                        .and_then(|slots| u8::try_from(slots).ok())
                        .unwrap_or(1);
                    variadic_tail = Some((p.name.clone(), pointer, length, element_slots, element));
                }
            } else {
                let param_slots = layouts
                    .and_then(|layout| layout.params.get(index))
                    .and_then(|param| param.layout.slot_count())
                    .unwrap_or(1);
                let reg = if param_slots > 1 {
                    let base = fc.reserve_reg_block(param_slots);
                    fc.regs.insert(p.name.clone(), base);
                    // Reads of the parameter copy its whole block.
                    fc.binding_slots.insert(base, param_slots);
                    base
                } else {
                    fc.bind(p.name.clone())
                };
                let param_ty = fc.resolve_type(&p.ty.node);
                fc.local_types.insert(p.name.clone(), param_ty.clone());
                // A QZI per-target copy (`T.free@t<mask>`) is the same hook.
                let source_name = crate::semantic::target_views::strip_variant_markers(name);
                let declared_name = source_name.split('<').next().unwrap_or(&source_name);
                let is_bare_self = p.name == "self"
                    && self
                        .report
                        .consuming_receiver_methods
                        .contains(declared_name);
                let is_destructor = declared_name.ends_with(".free");
                if is_bare_self && is_destructor {
                    if let TypeKind::Named { name: owner, type_args } = &param_ty
                        && self.report.struct_defs.contains_key(owner)
                        && !self.report.repr_c_structs.contains(owner)
                    {
                        // The hook runs first; then the compiler destroys
                        // the fields it did not move out and releases the
                        // aggregate (D-028). A whole-receiver transfer
                        // deactivates this entry without recursive free.
                        let action = fc
                            .structural_drop_action_for_named(owner, type_args, &mut HashSet::new())
                            .unwrap_or(DropAction::ReleaseStorage);
                        parameter_drops.push((p.name.clone(), reg, action, None));
                    } else if let TypeKind::Named { name: owner, type_args } = &param_ty
                        && fc.enum_defs.contains_key(owner.as_str())
                    {
                        // An enum's hook: then its active payload and its
                        // storage (plan C20am: both leaked).
                        let action = fc
                            .enum_drop_action(owner, type_args, &mut HashSet::new())
                            .unwrap_or(DropAction::ReleaseStorage);
                        parameter_drops.push((p.name.clone(), reg, action, None));
                    }
                } else if (p.name != "self" || is_bare_self)
                    && let Some(action) = fc.drop_action_for_type(&param_ty)
                {
                    // A by-value receiver of a type with a `free` hook may
                    // have fields moved out (D-028): keep its structural plan
                    // and run the hook only while nothing has moved.
                    let receiver_plan = match (&action, &param_ty) {
                        (DropAction::Call(hook), TypeKind::Named { name: owner, type_args })
                            if is_bare_self && self.report.struct_defs.contains_key(owner) =>
                        {
                            fc.structural_drop_action_for_named(owner, type_args, &mut HashSet::new())
                                .map(|plan| (plan, hook.clone()))
                        }
                        _ => None,
                    };
                    match receiver_plan {
                        Some((plan @ DropAction::Structural(_), hook)) => {
                            parameter_drops.push((p.name.clone(), reg, plan, Some(hook)));
                        }
                        _ => parameter_drops.push((p.name.clone(), reg, action, None)),
                    }
                }
            }
        }
        // D-030: the startup code hands `main` an `Array[str]` of C string
        // pointers (one word each); with a fat `str` rewrite it in place
        // into `{ptr, len}` elements, once, before anything reads it.
        if name == "main"
            && fc.str_slots() > 1
            && let [param] = params
            && matches!(
                fc.resolve_type(&param.ty.node),
                TypeKind::Named { ref name, ref type_args }
                    if name == "Array" && type_args.len() == 1
                        && matches!(fc.resolve_type(&type_args[0].node), TypeKind::Str)
            )
        {
            let header = fc.reg_of(&param.name);
            fc.emit_fat_main_args(header);
        }
        // Guards must follow the complete ABI prefix, including variadic slots.
        if let Some((name, pointer, length, element_slots, element)) = variadic_tail {
            let consumed = fc.alloc_reg();
            fc.chunk.emit(ri16(Opcode::MovI, consumed, 0));
            fc.regs.insert(format!("__consumed_{name}"), consumed);
            fc.register_drop_action(
                &format!("__variadic_{name}"),
                pointer,
                DropAction::VariadicTail { length, consumed, element_slots, element: Box::new(element) },
                true,
            );
        }
        for (parameter, reg, action, hook) in parameter_drops {
            fc.register_drop_action(&parameter, reg, action, true);
            if let Some(hook) = hook
                && let Some(local) = fc.drop_local(&parameter)
            {
                let guard = local.initialized;
                fc.hook_unless_moved.insert(guard, hook);
            }
        }
        if attributes
            .iter()
            .any(|attribute| attribute.name == "contiguous_element_replace")
        {
            fc.emit_contiguous_element_replacement(params);
        } else if attributes
            .iter()
            .any(|attribute| attribute.name == "contiguous_element_remove")
        {
            fc.emit_contiguous_element_removal(params);
        } else if attributes
            .iter()
            .any(|attribute| attribute.name == "contiguous_element_borrow")
        {
            fc.emit_contiguous_element_borrow(params);
        } else {
            fc.compile_block(body);
        }
        // Guarantee every path ends with Ret.
        if fc.chunk.code.last().map(|i| i.opcode) != Some(Opcode::Ret as u8) {
            fc.emit_scope_cleanup();
            fc.chunk.emit(ri16(Opcode::MovI, 0, 0));
            let result_slots = fc.result_slot_count();
            let mut ret = rrr(Opcode::Ret, 0, 0, 0);
            ret.flags = result_slots as u8;
            fc.chunk.emit(ret);
        }
        fc.emit_cleanup_pads();
        fc.drop_scopes.pop();
        if let Some(error) = fc.codegen_error {
            return Err(error);
        }
        fc.chunk.reg_count = fc.next_reg.max(fc.reg_high_water) as u8;
        Ok(Some(fc.chunk))
    }

    fn compile_syscall_fn(
        &self,
        name: &str,
        params: &[crate::parser::ast::Param],
        attr: &crate::parser::ast::Attribute,
    ) -> Chunk {
        use crate::parser::ast::{AttrArg, AttrVal};
        let mut chunk = Chunk::with_params(name, params.len());
        // Store name or raw number in const pool — arch-neutral QZI.
        let entry = match attr.args.first() {
            Some(AttrArg::Positional(AttrVal::Int(n))) => ConstPoolEntry::Int(*n as i64),
            Some(AttrArg::Positional(AttrVal::Str(s))) => ConstPoolEntry::Str(s.clone()),
            _ => ConstPoolEntry::Str(String::new()),
        };
        let idx = chunk.add_constant(entry);
        let arg_count = params.len() as u8;
        // D-030: a fat `str` argument passes a NUL-terminated pointer (the
        // kernel reads paths up to a NUL); compact the first word of every
        // parameter into r0, r1, ... as the kernel expects.
        let empty = HashMap::new();
        let slots: Vec<usize> = params
            .iter()
            .map(|param| {
                crate::runtime_layout::runtime_value_layout(&self.resolve_type_for_layout(&param.ty.node, &empty))
                    .slot_count()
                    .unwrap_or(1)
                    .max(1)
            })
            .collect();
        let total: usize = slots.iter().sum();
        let mut next = total.max(params.len());
        let mut source = 0usize;
        let mut pairs = Vec::new();
        for slot_count in &slots {
            if *slot_count == 2 {
                pairs.push((source as u8, (source + 1) as u8));
            }
            source += slot_count;
        }
        // Out of registers (more than 255): pass the views as they are.
        let strings = emit_c_string_arguments(&mut chunk, &pairs, &mut next)
            .unwrap_or_else(|_| pairs.iter().map(|&(pointer, _)| (pointer, 0)).collect());
        for ((pointer, _), (argument, _)) in pairs.iter().zip(&strings) {
            chunk.emit(rrr(Opcode::Mov, *pointer, *argument, 0));
        }
        let mut source = 0usize;
        for (index, slot_count) in slots.iter().enumerate() {
            if source != index {
                chunk.emit(rrr(Opcode::Mov, index as u8, source as u8, 0));
            }
            source += slot_count;
        }
        if total != params.len() {
            chunk.param_count = total;
        }
        let mut instr = ri16(Opcode::Syscall, 0, idx);
        instr.flags = arg_count;
        chunk.emit(instr);
        let owned: Vec<u8> = strings.iter().map(|(_, owned)| *owned).collect();
        let _ = emit_release_c_strings(&mut chunk, &owned, &mut next);
        chunk.reg_count = chunk.reg_count.max(u8::try_from(next).unwrap_or(u8::MAX));
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        chunk
    }

    fn compile_intrinsic_fn(
        &self,
        name: &str,
        params: &[crate::parser::ast::Param],
        attr: &crate::parser::ast::Attribute,
        type_subst: &HashMap<String, TypeKind>,
    ) -> Result<Chunk, String> {
        let mut chunk = Chunk::with_params(name, params.len());
        let instr_name = attr
            .args
            .first()
            .and_then(|a| match a {
                crate::parser::ast::AttrArg::Positional(crate::parser::ast::AttrVal::Str(s)) => {
                    Some(s.as_str())
                }
                _ => None,
            })
            .unwrap_or("");
        // The uninstantiated `size_of[T]`/`align_of[T]` template (kept when a
        // library build compiles every function) has no value: it traps if it
        // is ever called; real calls use the specializations.
        if matches!(instr_name, "quazi.size_of" | "quazi.align_of")
            && (type_subst.is_empty()
                || type_subst.values().any(|ty| Self::has_unresolved_layout_param(ty, type_subst)))
        {
            chunk.emit(rrr(Opcode::Trap, 0, 0, 0));
            chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
            chunk.reg_count = 1;
            return Ok(chunk);
        }
        if let Some(value) = self.layout_intrinsic_value(instr_name, type_subst)? {
            if value <= u16::MAX as usize {
                chunk.emit(ri16(Opcode::MovI, 0, value as u16));
            } else {
                let value = i64::try_from(value).map_err(|_| {
                    format!("layout intrinsic `{instr_name}` value does not fit in a QZI integer")
                })?;
                let idx = chunk.add_constant(ConstPoolEntry::Int(value));
                chunk.emit(ri16(Opcode::MovConst, 0, idx));
            }
            chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
            chunk.reg_count = 1;
            return Ok(chunk);
        }
        // Intrinsics with dedicated opcodes (not routed through Intrinsic case_id).
        {
            static INTRINSIC_OPCODE_MAP: LazyLock<HashMap<&'static str, Opcode>> =
                LazyLock::new(|| {
                    let mut m = HashMap::new();
                    m.insert("quazi.array.store", Opcode::ArrayStore);
                    m.insert("quazi.array.load", Opcode::ArrayLoad);
                    m.insert("quazi.str.from_ptr", Opcode::StrAsStr);
                    m.insert("quazi.atomic.add", Opcode::AtomicAdd);
                    m.insert("quazi.atomic.cas", Opcode::AtomicCas);
                    m
                });
            if let Some(fat) = self.compile_fat_str_intrinsic(name, params, instr_name, type_subst)? {
                return Ok(fat);
            }
            if let Some(&op) = INTRINSIC_OPCODE_MAP.get(instr_name) {
                // RRR: ops[0]=val/dst, ops[1]=base_ptr, ops[2]=idx
                // Params are bound to r0, r1, r2 in declaration order.
                match op {
                    Opcode::ArrayStore => {
                        // fn __ptr_store[T](base: *u8, idx: usize, val: T) void
                        // ArrayStore: val=ops[0], base=ops[1], idx=ops[2], flags=slots(T)
                        // The `val` parameter occupies a contiguous register block.
                        let element_slots = self.intrinsic_element_slots(params, type_subst);
                        let mut instr = rrr(op, 2, 0, 1);
                        instr.flags = element_slots as u8;
                        chunk.emit(instr);
                        chunk.reg_count = (2 + element_slots) as u8;
                    }
                    Opcode::ArrayLoad => {
                        // fn __ptr_load[T](base: *u8, idx: usize) T
                        // For single-slot T: dst=ops[0], base=ops[0], idx=ops[1], flags=1.
                        // For multi-slot T: the caller passes a hidden sret pointer in
                        // r0; base is r1 and idx is r2. ArrayLoad writes into [r0].
                        let element_slots = self.intrinsic_element_slots(&[], type_subst);
                        let mut instr = if element_slots > 1 {
                            rrr(op, 0, 1, 2)
                        } else {
                            rrr(op, 0, 0, 1)
                        };
                        instr.flags = element_slots as u8;
                        chunk.emit(instr);
                        chunk.reg_count = if element_slots > 1 { 3 } else { 2 };
                    }
                    Opcode::AtomicAdd => {
                        // fn add(target: *i64, delta: i64) i64: returns the
                        // previous value of a sequentially consistent add.
                        chunk.emit(rrr(op, 0, 0, 1));
                        chunk.reg_count = 2;
                    }
                    Opcode::AtomicCas => {
                        // fn cas(target: *i64, expected: i64, desired: i64) i64:
                        // r1 enters as `expected` and leaves as the observed value.
                        chunk.emit(rrr(op, 1, 0, 2));
                        chunk.emit(rrr(Opcode::Mov, 0, 1, 0));
                        chunk.reg_count = 3;
                    }
                    _ => {
                        chunk.emit(rrr(op, 0, 0, 0));
                        chunk.reg_count = params.len() as u8;
                    }
                }
                chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
                chunk.param_count = chunk.reg_count as usize;
                return Ok(chunk);
            }
        }
        let Some(id) = intrinsic_id(attr) else {
            return Err(format!(
                "unknown intrinsic `{instr_name}` on function `{name}`"
            ));
        };
        let arg_count = params.len() as u8;
        let mut instr = ri16(Opcode::Intrinsic, 0, id);
        instr.flags = arg_count;
        chunk.emit(instr);
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        chunk.intrinsic = true;
        chunk.reg_count = arg_count; // ensure frame covers all param slots
        chunk.variadic = params.last().map(|p| p.variadic).unwrap_or(false);
        Ok(chunk)
    }

    /// D-030 adapter for intrinsics whose signature has a fat `str`: the
    /// backend implementations take one word per parameter, so a `str`
    /// parameter passes its pointer, and a `str` result is completed with
    /// its length (one `strlen`). `strlen` itself reads the length slot.
    /// `None` when no parameter or result is wider than one slot.
    fn compile_fat_str_intrinsic(
        &self,
        name: &str,
        params: &[crate::parser::ast::Param],
        instr_name: &str,
        type_subst: &HashMap<String, TypeKind>,
    ) -> Result<Option<Chunk>, String> {
        const STRLEN_CASE: u16 = 10;
        let slots_of = |ty: &TypeKind| {
            let resolved = self.resolve_type_for_layout(ty, type_subst);
            (
                crate::runtime_layout::runtime_value_layout(&resolved).slot_count().unwrap_or(1),
                matches!(resolved, TypeKind::Str),
            )
        };
        if params.iter().any(|param| param.variadic) {
            return Ok(None);
        }
        let shapes: Vec<(usize, bool)> = params.iter().map(|param| slots_of(&param.ty.node)).collect();
        let result_slots = self
            .fn_value_layouts
            .get(name)
            .and_then(|layout| layout.result.layout.slot_count())
            .unwrap_or(1);
        if shapes.iter().all(|(slots, _)| *slots <= 1) && result_slots <= 1 {
            return Ok(None);
        }
        if let Some((slots, is_str)) = shapes.iter().find(|(slots, is_str)| *slots > 1 && !(*slots == 2 && *is_str)) {
            let _ = (slots, is_str);
            return Err(format!("intrinsic `{name}` takes a multi-slot value other than `str`"));
        }
        if result_slots > 2 {
            return Err(format!("intrinsic `{name}` returns a value wider than `str`"));
        }
        let total: usize = usize::from(result_slots > 1) + shapes.iter().map(|(slots, _)| *slots).sum::<usize>();
        let mut chunk = Chunk::with_params(name, total);
        if instr_name == "quazi.strlen" && shapes == [(2, true)] && result_slots == 1 {
            chunk.emit(rrr(Opcode::Mov, 0, 1, 0));
            chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
            chunk.reg_count = 2;
            chunk.param_count = 2;
            return Ok(Some(chunk));
        }
        let scratch = u8::try_from(total).map_err(|_| format!("intrinsic `{name}` has too many parameter slots"))?;
        let sret = result_slots > 1;
        if sret {
            chunk.emit(rrr(Opcode::Mov, scratch, 0, 0));
        }
        if instr_name == "quazi.str.from_parts" {
            // `{ptr, len}` from its two words: no measuring, no copy.
            if !sret || shapes != [(1, false), (1, false)] {
                return Err(format!("intrinsic `{name}` must be `fn(*u8, usize) str`"));
            }
            chunk.emit(mem_store(scratch, 1, 0));
            chunk.emit(mem_store(scratch, 2, -8));
            chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
            chunk.intrinsic = true;
            chunk.reg_count = scratch + 1;
            return Ok(Some(chunk));
        }
        // Implementations that hand the text to C or the OS need a
        // NUL-terminated string: a `str` view has no terminator (D-030).
        let mut next_register = scratch as usize + 1;
        let mut copies = Vec::new();
        if NUL_TERMINATED_STR_INTRINSICS.contains(&instr_name) {
            let mut source = usize::from(sret);
            let mut pairs = Vec::new();
            for (slots, is_str) in &shapes {
                if *slots == 2 && *is_str {
                    pairs.push((source as u8, (source + 1) as u8));
                }
                source += slots;
            }
            let arguments = emit_c_string_arguments(&mut chunk, &pairs, &mut next_register)
                .map_err(|error| format!("intrinsic `{name}`: {error}"))?;
            for ((pointer, _), (argument, owned)) in pairs.iter().zip(arguments) {
                chunk.emit(rrr(Opcode::Mov, *pointer, argument, 0));
                copies.push(owned);
            }
        }
        // Backend implementations that read lengths take every word of their
        // `str` parameters (pointer, length); the others take the pointer.
        let length_aware = LENGTH_AWARE_STR_INTRINSICS.contains(&instr_name);
        let mut argument_words = 0usize;
        let mut source = usize::from(sret);
        for (slots, _) in &shapes {
            let words = if length_aware { *slots } else { 1 };
            for word in 0..words {
                let target = argument_words + word;
                if source + word != target {
                    chunk.emit(rrr(Opcode::Mov, target as u8, (source + word) as u8, 0));
                }
            }
            argument_words += words;
            source += slots;
        }
        // A concatenation's length is the sum of its inputs' lengths (an
        // embedded NUL must not shorten it): computed before the call.
        let concat_length = (instr_name == "quazi.str_concat" && sret && argument_words == 4)
            .then(|| {
                let register = next_register as u8;
                next_register += 1;
                chunk.emit(rrr(Opcode::Add, register, 1, 3));
                register
            });
        if instr_name == "quazi.str.from_ptr" {
            // `str_from_ptr` is a pure reinterpretation of its pointer.
        } else {
            let id = intrinsic_id_by_name(instr_name)
                .ok_or_else(|| format!("unknown intrinsic `{instr_name}` on function `{name}`"))?;
            let mut instr = ri16(Opcode::Intrinsic, 0, id);
            instr.flags = argument_words as u8;
            chunk.emit(instr);
        }
        if let Some(length) = concat_length {
            chunk.emit(mem_store(scratch, 0, 0));
            chunk.emit(mem_store(scratch, length, -8));
        } else if sret {
            // r0 holds the pointer: store it, then measure it once. The
            // result block is a register block: slot k lies 8k bytes below
            // slot 0.
            chunk.emit(mem_store(scratch, 0, 0));
            let mut measure = ri16(Opcode::Intrinsic, 0, STRLEN_CASE);
            measure.flags = 1;
            chunk.emit(measure);
            chunk.emit(mem_store(scratch, 0, -8));
        }
        emit_release_c_strings(&mut chunk, &copies, &mut next_register)
            .map_err(|error| format!("intrinsic `{name}`: {error}"))?;
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        chunk.intrinsic = true;
        chunk.reg_count = u8::try_from(next_register)
            .unwrap_or(u8::MAX)
            .max(scratch.saturating_add(1))
            .max(params.len() as u8);
        chunk.param_count = total;
        Ok(Some(chunk))
    }

    /// Number of QZI slots occupied by the element type of an array intrinsic.
    /// For the generic `__ptr_store[T]` / `__ptr_load[T]` helpers this is the
    /// concrete substitution of `T`; non-generic array intrinsics default to one
    /// slot for backward compatibility.
    fn intrinsic_element_slots(
        &self,
        params: &[crate::parser::ast::Param],
        type_subst: &HashMap<String, TypeKind>,
    ) -> usize {
        let ty = type_subst
            .get("T")
            .cloned()
            .or_else(|| type_subst.values().next().cloned())
            .or_else(|| params.last().map(|p| p.ty.node.clone()))
            .unwrap_or(TypeKind::Void);
        let resolved = self.resolve_type_for_layout(&ty, type_subst);
        crate::runtime_layout::runtime_value_layout(&resolved)
            .slot_count()
            .unwrap_or(1)
    }

    fn layout_intrinsic_value(
        &self,
        instr_name: &str,
        type_subst: &HashMap<String, TypeKind>,
    ) -> Result<Option<usize>, String> {
        if !matches!(instr_name, "quazi.size_of" | "quazi.align_of") {
            return Ok(None);
        }
        if type_subst.len() != 1 {
            return Err(format!(
                "layout intrinsic `{instr_name}` requires exactly one concrete type argument"
            ));
        }
        let ty = type_subst
            .get("T")
            .or_else(|| type_subst.values().next())
            .expect("length checked");
        let resolved = self.resolve_type_for_layout(ty, type_subst);
        if Self::has_unresolved_layout_param(&resolved, type_subst) {
            return Err(format!(
                "layout intrinsic `{instr_name}` requires a concrete type argument, got `{resolved}`"
            ));
        }
        let layout = crate::runtime_layout::runtime_value_layout(&resolved);
        let value = match instr_name {
            "quazi.size_of" => layout.byte_size(),
            "quazi.align_of" => layout.align(),
            _ => unreachable!(),
        }
        .ok_or_else(|| {
            format!("layout intrinsic `{instr_name}` cannot represent type `{resolved}`")
        })?;
        Ok(Some(value))
    }

    fn resolve_type_for_layout(
        &self,
        ty: &TypeKind,
        type_subst: &HashMap<String, TypeKind>,
    ) -> TypeKind {
        match crate::type_resolution::resolve_type(
            ty,
            &self.report.type_aliases,
            type_subst,
            &type_subst.keys().cloned().collect(),
            |name| {
                self.report
                    .type_name_bindings
                    .get(name)
                    .map(|binding| binding.name.clone())
            },
        ) {
            Ok(resolved) => resolved,
            Err(error) => {
                self.resolution_errors.borrow_mut().push(error.to_string());
                TypeKind::Error
            }
        }
    }

    /// A bounded generic's specialization recorded with a still-symbolic type
    /// argument (inside another generic body) has no concrete bound targets;
    /// only its concrete specializations are compiled.
    fn symbolic_bounded_specialization(&self, attributes: &[Attribute], type_args: &[TypeKind]) -> bool {
        attributes.iter().any(|attribute| attribute.name == "bound")
            && type_args.iter().any(|argument| {
                matches!(argument, TypeKind::Named { name, type_args }
                    if type_args.is_empty()
                        && !self.report.struct_defs.contains_key(name.as_str())
                        && !self.report.enum_defs.contains_key(name.as_str()))
            })
    }

    fn callable_bound_names(&self, emitted: &str) -> HashSet<String> {
        let callable = self
            .report
            .monomorphizations
            .iter()
            .find(|mono| mono.mangled_name == emitted)
            .map_or(emitted, |mono| mono.fn_name.as_str());
        let mut names = self
            .report
            .impl_generic_params
            .get(callable)
            .into_iter()
            .flatten()
            .cloned()
            .collect::<HashSet<_>>();
        if let Some(entry) = self
            .report
            .symbol_table
            .entries
            .iter()
            .find(|entry| entry.scope_depth == 0 && entry.name == callable)
        {
            names.extend(entry.symbol.generic_params.iter().cloned());
        }
        names
    }

    fn has_unresolved_layout_param(ty: &TypeKind, type_subst: &HashMap<String, TypeKind>) -> bool {
        match ty {
            TypeKind::Named { name, type_args } => {
                (type_args.is_empty() && type_subst.contains_key(name))
                    || type_args
                        .iter()
                        .any(|arg| Self::has_unresolved_layout_param(&arg.node, type_subst))
            }
            TypeKind::Ref { inner }
            | TypeKind::MutRef { inner }
            | TypeKind::RawPtr { inner, .. }
            | TypeKind::FlexibleArray { elem_ty: inner }
            | TypeKind::Slice { elem_ty: inner } => {
                Self::has_unresolved_layout_param(&inner.node, type_subst)
            }
            TypeKind::Array { elem_ty, .. } => {
                Self::has_unresolved_layout_param(&elem_ty.node, type_subst)
            }
            TypeKind::Fn { params, return_ty } | TypeKind::CFn { params, return_ty } => {
                params
                    .iter()
                    .any(|param| Self::has_unresolved_layout_param(&param.node, type_subst))
                    || Self::has_unresolved_layout_param(&return_ty.node, type_subst)
            }
            _ => false,
        }
    }

    /// The C entry of an `@export` function: C arguments are one word each.
    /// D-030: a C string (`char*`) for a fat `str` parameter is measured once;
    /// a fat `str` result returns its pointer to C.
    fn export_adapter(
        &self,
        adapter_name: String,
        foreign: ForeignSymbol,
        target: &str,
        params: &[crate::parser::ast::Param],
    ) -> Chunk {
        let empty = HashMap::new();
        let slots = |ty: &TypeKind| {
            crate::runtime_layout::runtime_value_layout(&self.resolve_type_for_layout(ty, &empty))
                .slot_count()
                .unwrap_or(1)
                .max(1)
        };
        let result_slots = self
            .fn_value_layouts
            .get(target)
            .and_then(|layout| layout.result.layout.slot_count())
            .unwrap_or(1);
        let mut adapter = Chunk::with_params(adapter_name, params.len());
        adapter.export = Some(foreign);
        let mut next = params.len();
        let mut arguments = Vec::new();
        for (index, param) in params.iter().enumerate() {
            arguments.push(index as u8);
            if slots(&param.ty.node) == 2 {
                let length = next as u8;
                next += 1;
                adapter.emit(rrr(Opcode::StrLen, length, index as u8, 0));
                arguments.push(length);
            }
        }
        let result_block = (result_slots > 1).then(|| {
            let base = next as u8;
            let pointer = base + result_slots as u8;
            next += result_slots + 1;
            adapter.emit(mem_lea_block(base, pointer, 0, result_slots as u8));
            adapter.emit(rrr(Opcode::CallArg, pointer, 0, 0));
            base
        });
        for argument in arguments {
            adapter.emit(rrr(Opcode::CallArg, argument, 0, 0));
        }
        adapter.emit_named_call(target, 0, result_slots.max(1) as u8);
        if let Some(base) = result_block {
            adapter.emit(rrr(Opcode::Mov, 0, base, 0));
        }
        adapter.emit(rrr(Opcode::Ret, 0, 0, 0));
        adapter.reg_count = next.max(1) as u8;
        adapter
    }

    fn compile_api_fn(
        &self,
        name: &str,
        params: &[crate::parser::ast::Param],
        attr: &crate::parser::ast::Attribute,
        c_variadic: bool,
    ) -> Chunk {
        let mut chunk = Chunk::with_params(name, params.len());
        chunk.c_variadic = c_variadic;
        // Keep the Quazi wrapper private and distinct from the undefined C
        // symbol it calls, otherwise the relocation resolves recursively to
        // the wrapper itself when local and foreign names match.
        chunk.intrinsic = true;
        let foreign = self
            .foreign_imports
            .get(name)
            .cloned()
            .unwrap_or_else(|| ForeignSymbol {
                symbol: api_symbol(attr).unwrap_or_else(|| name.to_string()),
                signature: AbiSignature {
                    params: vec![AbiType::Pointer; params.len()],
                    return_type: AbiType::Pointer,
                    variadic: c_variadic,
                },
            });
        let sym_idx = chunk.add_constant(ConstPoolEntry::ForeignSymbol(foreign));
        // D-030: a fat `str` crosses into C as its pointer (`char*`); a
        // `str` result is measured once and returned through the hidden
        // result pointer.
        let empty = HashMap::new();
        let slots: Vec<usize> = params
            .iter()
            .map(|param| {
                crate::runtime_layout::runtime_value_layout(
                    &self.resolve_type_for_layout(&param.ty.node, &empty),
                )
                .slot_count()
                .unwrap_or(1)
                .max(1)
            })
            .collect();
        let result_slots = self
            .fn_value_layouts
            .get(name)
            .and_then(|layout| layout.result.layout.slot_count())
            .unwrap_or(1);
        let sret = result_slots > 1;
        // A `str` reaches C as a NUL-terminated `char*` (a copy when the view
        // is not terminated).
        let parameter_slots = usize::from(sret) + slots.iter().sum::<usize>();
        let mut next = parameter_slots + usize::from(sret) + 1;
        let mut register = usize::from(sret);
        let mut pairs = Vec::new();
        for slot_count in &slots {
            if *slot_count == 2 {
                pairs.push((register as u8, (register + 1) as u8));
            }
            register += slot_count;
        }
        // Out of registers (more than 255): pass the views as they are.
        let strings = emit_c_string_arguments(&mut chunk, &pairs, &mut next)
            .unwrap_or_else(|_| pairs.iter().map(|&(pointer, _)| (pointer, 0)).collect());
        // Normalize fixed Quazi parameters into an explicit foreign-call argument list.
        let mut register = usize::from(sret);
        let mut string_index = 0;
        for slot_count in &slots {
            if *slot_count == 2 {
                chunk.emit(rrr(Opcode::CallArg, strings[string_index].0, 0, 0));
                string_index += 1;
            } else {
                chunk.emit(rrr(Opcode::CallArg, register as u8, 0, 0));
            }
            register += slot_count;
        }
        let mut instr = ri16(Opcode::CallExt, 0, sym_idx);
        instr.flags = 0;
        if sret {
            // The call result lands in r0, which held the result pointer.
            let pointer = register as u8;
            chunk.emit(rrr(Opcode::Mov, pointer, 0, 0));
            chunk.emit(instr);
            // Register-block result: slot k lies 8k bytes below slot 0.
            chunk.emit(mem_store(pointer, 0, 0));
            let mut measure = ri16(Opcode::Intrinsic, 0, 10);
            measure.flags = 1;
            chunk.emit(measure);
            chunk.emit(mem_store(pointer, 0, -8));
            chunk.reg_count = chunk.reg_count.max(pointer + 1);
        } else {
            chunk.emit(instr);
        }
        let owned: Vec<u8> = strings.iter().map(|(_, owned)| *owned).collect();
        let _ = emit_release_c_strings(&mut chunk, &owned, &mut next);
        chunk.reg_count = chunk.reg_count.max(u8::try_from(next).unwrap_or(u8::MAX));
        if register != params.len() || sret {
            chunk.param_count = register;
            chunk.reg_count = chunk.reg_count.max(register as u8 + u8::from(sret));
        }
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        chunk
    }
}

// ── Per-function compiler ─────────────────────────────────────────────────────

struct FnCompiler<'a> {
    chunk: Chunk,
    regs: HashMap<String, u8>,
    /// Declared or inferred local types. Expression annotations can be `Any`
    /// after a generic helper call, but an explicit local annotation remains
    /// authoritative for direct method dispatch.
    local_types: HashMap<String, TypeKind>,
    /// Physical binding widths proven while lowering initializers, including
    /// enum constructors whose semantic result annotation is not available yet.
    /// Register identities are monotonic, so lexical restoration of `regs`
    /// also selects the corresponding width without leaking shadow metadata.
    binding_slots: HashMap<u8, usize>,
    /// Monotonic virtual-register counter.  Keep this wider than the QZI
    /// physical register encoding so exhaustion is diagnosed instead of
    /// silently wrapping back to r0.
    next_reg: u16,
    /// Highest `next_reg` ever reached. Statement temporaries are released
    /// (see `release_statement_temporaries`), so the frame size and the
    /// inliner's register offset must use this high-water mark.
    reg_high_water: u16,
    /// Drop-guard register reserved with the binding being declared; see
    /// `reserve_scalar_binding`.
    reserved_drop_guard: Option<u8>,
    /// Drop guards of locals some field has moved out of so far (in code
    /// order). Only their cleanup consults the moved-field mask; a move can
    /// precede a cleanup at run time only if it precedes it in code, since a
    /// loop cannot move out of a local declared outside it.
    field_moved_guards: HashSet<u8>,
    /// Drop guards of by-value receivers whose type has a `free` hook
    /// (D-028), mapped to that hook. Such a receiver's cleanup runs the hook
    /// while no field has moved out; after a move it destroys the remaining
    /// fields through its structural plan instead.
    hook_unless_moved: HashMap<u8, String>,
    codegen_error: Option<String>,
    resolution_errors: Rc<RefCell<Vec<String>>>,
    bound_names: HashSet<String>,
    drop_scopes: Vec<Vec<DropLocal>>,
    /// Cleanup states named by `SetPad`s (D-041) as a tree of prefixes: a
    /// node destroys one live owner and continues with its parent's pad, so
    /// pad code grows with the number of owners, not of states.
    pad_nodes: Vec<(Option<usize>, PadEntry)>,
    pad_node_keys: HashMap<PadNodeKey, usize>,
    /// Lent views (`exclusive_view_lend`) whose expression is being
    /// compiled: inside it the expression keeps its `&X!` type; only the
    /// value loaded afterwards is the `&X`.
    view_lends_in_progress: HashSet<(usize, usize)>,
    /// `Copy` aggregate places and assignment values copied for their
    /// consumer (plan C20et): an enclosing group does not copy them again,
    /// and the consumer's move leaves the place owned (a `match`, `?` or
    /// `as` of a field marked it moved and leaked it).
    copied_values: HashSet<(usize, usize)>,
    fn_index: &'a HashMap<String, u16>,
    contiguous_element_containers: &'a HashMap<String, ContiguousElementContainer>,
    const_map: &'a HashMap<(usize, usize), ConstValue>,
    type_map: &'a HashMap<(usize, usize), TypeKind>,
    /// Spans marked for auto-deref by semantic analysis.
    autoderef_map: &'a HashMap<(usize, usize), AutoDeref>,
    import_names: &'a HashSet<String>,
    struct_defs: &'a HashMap<String, Vec<(String, TypeKind)>>,
    struct_sizes: &'a HashMap<String, usize>,
    struct_field_offsets: &'a HashMap<String, Vec<(String, usize)>>,
    struct_alignments: &'a HashMap<String, usize>,
    bit_field_layouts: &'a HashMap<String, HashMap<String, crate::semantic::BitFieldLayout>>,
    repr_c_structs: &'a HashSet<String>,
    type_aliases: &'a HashMap<String, (Vec<String>, TypeKind)>,
    foreign_imports: &'a HashMap<String, ForeignSymbol>,
    foreign_globals: &'a HashMap<String, crate::semantic::ForeignGlobalInfo>,
    trait_impls: &'a HashMap<String, std::collections::HashSet<String>>,
    /// Maps variadic function name → number of fixed (non-variadic) params.
    variadic_fn_info: &'a HashMap<String, usize>,
    /// Enum variant tags: enum name → variant name → discriminant.
    enum_defs: &'a HashMap<String, HashMap<String, usize>>,
    /// Enum payload types by discriminant (with the enum's generic params).
    enum_payloads: &'a HashMap<String, (Vec<String>, Vec<Vec<TypeKind>>)>,
    /// Methods whose explicit `self` receiver is a shared reference.
    explicit_shared_receiver_methods: &'a HashSet<String>,
    /// Methods whose explicit `self` receiver is an exclusive reference.
    explicit_exclusive_receiver_methods: &'a HashSet<String>,
    /// Methods whose explicit `self` receiver consumes its owner.
    consuming_receiver_methods: &'a HashSet<String>,
    /// Variadic-str functions: auto-coerce args to str at call sites.
    str_variadic_fns: &'a HashSet<String>,
    /// Variadic @intrinsic functions: coerce args and call directly.
    variadic_intrinsic_fns: &'a HashSet<String>,
    layout_intrinsics: &'a HashMap<String, &'static str>,
    /// The loader-selected prelude `panic`; only its calls get location arguments.
    runtime_panic: &'a Option<RuntimePanic>,
    /// Monomorphization info: used to resolve mangled names for generic calls.
    monomorphizations: &'a [crate::semantic::MonomorphizationInfo],
    /// Recorded internal-ABI layouts: used to size parameter blocks at call sites.
    fn_value_layouts: &'a HashMap<String, crate::runtime_layout::FnValueLayout>,
    /// Vtable method slot order per trait: trait name → ordered method names.
    trait_method_slots: &'a HashMap<String, Vec<String>>,
    trait_method_signatures:
        &'a HashMap<String, HashMap<String, crate::semantic::TraitMethodSignature>>,
    /// Output chunks accumulator — closure chunks are pushed here.
    output_chunks: &'a mut Vec<Chunk>,
    /// Repeated lowering of one lexical closure within this callable.
    closure_occurrences: HashMap<usize, usize>,
    /// Tracks which local variable registers hold closure environment struct pointers.
    /// Used at call sites to dispatch through the env-wrapper convention.
    closure_env_regs: HashSet<u8>,
    /// Drop functions of recursive enums whose bodies are being emitted.
    generating_drop_glue: HashSet<String>,
    dyn_coercions_in_progress: HashSet<(usize, usize)>,
    /// Locals the arms of a `match` method receiver lend (plan C20ia).
    lent_arms: HashSet<(usize, usize)>,
    /// Destruction of a value is being emitted.
    destroying: bool,
    /// Type substitution map for monomorphized functions: generic param name → concrete type.
    type_subst: HashMap<String, TypeKind>,
    /// Semantic declaration-slot mappings for source call sites.
    named_call_slots: &'a NamedCallSlots,
    source_files: &'a [SourceFile],
    /// Expression annotations from semantic analysis (resolved function names, types, etc.)
    annotated_exprs: &'a [crate::semantic::ExprAnnotation],
    annotation_positions: &'a HashMap<(usize, usize), usize>,
    terminal_statements: &'a std::collections::BTreeSet<(usize, usize)>,
    match_pattern_tags: &'a HashMap<(usize, usize), usize>,
    loop_stack: Vec<LoopFrame>,
    expression_depth: usize,
    pending_consumption: HashSet<(usize, usize)>,
    /// Spans of named call arguments: a call with any of them evaluates its
    /// arguments in written order, then passes them in declared order
    /// (asks.txt В57 -> А, plan C20dz).
    named_argument_spans: HashSet<(usize, usize)>,
    /// Values of named call arguments already evaluated in written order
    /// by `evaluate_actuals_in_written_order`, keyed by argument span.
    written_order_values: HashMap<(usize, usize), u8>,
    expression_temporaries: Vec<ExpressionTemporary>,
    format_result_type: Option<TypeKind>,
    /// Whether the `match` being compiled reaches its scrutinee through an
    /// exclusive reference: its `ref` bindings are `&T!` (D-047).
    exclusive_ref_bindings: bool,
    symbol_table: &'a crate::semantic::SymbolTable,
    impl_generic_params: &'a HashMap<String, Vec<String>>,
    checked_string_abi: &'a Option<crate::semantic::CheckedStringAbi>,
    type_name_bindings: &'a HashMap<String, crate::semantic::ResolvedBinding>,
    /// Declared type parameters of generic structs, for concrete layouts.
    struct_generic_params: &'a HashMap<String, Vec<String>>,
    /// Heap digit buffers of the format calls being compiled (innermost
    /// last); released once the call has copied its arguments.
    format_scratch: Vec<Option<Vec<u8>>>,
    /// Owned display texts (`T.to_string()` results) of the format call in
    /// progress, destroyed once the call has used their views.
    format_owners: Vec<Vec<(u8, DropAction)>>,
}

/// One guarded owner in the current full expression. A local identifier only
/// acquires this owner slot while it is an argument awaiting transfer.
/// A full-expression owner site: span, drop action, producer, synthetic
/// format result, borrowed trait-object block, `Display` text.
type OwnerSite = ((usize, usize), DropAction, bool, bool, bool, bool);

#[derive(Clone)]
struct ExpressionTemporary {
    span: (usize, usize),
    slot: u8,
    action: DropAction,
    producer: bool,
    consumed: bool,
    produced: bool,
    value_reg: Option<u8>,
    synthetic_format: bool,
    /// The trait-object block of a `&Concrete` argument passed as
    /// `&dyn Trait`: it borrows the value, so only the block is released.
    borrowed_dyn: bool,
    /// The `to_string` text of a format value shown through `Display`
    /// (plan C20ef): it outlives the later values, and a `?` in one of
    /// them releases it.
    display_text: bool,
    /// The trait object built around the value at `span` (plan C20ib).
    converted: bool,
    /// The copy an arm binding of the `match` over the value at `span` holds
    /// (plan C20ei). Only one arm runs, so the arms share a slot for their
    /// bindings of the same position and type.
    binding: Option<BindingCopy>,
}

/// The ordinal of the copy an arm yields (`dying_arm_value`).
const ARM_VALUE_COPY: usize = usize::MAX;

/// The position in its pattern and the type of a copied arm binding.
#[derive(Clone, PartialEq, Eq)]
struct BindingCopy {
    ordinal: usize,
    ty: String,
}

impl ExpressionTemporary {
    /// Whether this is the owner slot of the value `expr` produces, not of a
    /// block, text or copy made beside it.
    fn holds_value_of(&self, expr: &Expr) -> bool {
        !self.synthetic_format
            && !self.borrowed_dyn
            && !self.display_text
            && !self.converted
            && self.binding.is_none()
            && self.span == (expr.span.start, expr.span.end)
    }
}

/// A flat slot index into a fixed-array register block.
#[derive(Clone, Copy)]
enum FlatIndex {
    Literal(u64),
    Register(u8),
}

/// One owner a cleanup pad destroys (D-041).
#[derive(Clone)]
enum PadEntry {
    /// A drop local, destroyed when its guard is set.
    Local(DropLocal),
    /// An expression temporary, destroyed when its slot is non-zero.
    Temporary(ExpressionTemporary),
}

#[derive(Clone)]
struct DropLocal {
    name: String,
    reg: u8,
    action: DropAction,
    initialized: u8,
}

/// A binding of a `match` arm that is not compiled yet.
#[derive(Clone)]
struct ArmBinding {
    name: String,
    /// The cleanup it will own its part by, if any.
    action: Option<DropAction>,
    /// Whether the storage it names is destroyed at the end of an arm: its
    /// own part, or a part of a value destroyed whole.
    dies: bool,
    /// Whether a reference it holds may point into such storage.
    borrows: bool,
}

/// Closure environment layout: the function at +0, an optional drop
/// function for owned captures at +8 (zero when none), captures from +16.
const CLOSURE_DROP_OFFSET: u16 = 8;
const CLOSURE_CAPTURE_OFFSET: u16 = 16;

impl DropAction {
    /// Words a value with this action occupies when stored inline (a fixed
    /// array spans its elements; every other owned value is one handle).
    fn inline_slots(&self) -> usize {
        match self {
            DropAction::FixedArray { len, element_slots, .. } => {
                (*len as usize * *element_slots as usize).max(1)
            }
            _ => 1,
        }
    }

    /// Other frame registers the action reads (a variadic tail's length and
    /// consumed index): cleanup-pad scratch code must not reuse them.
    fn extra_inputs(&self) -> Vec<u8> {
        match self {
            DropAction::VariadicTail { length, consumed, .. } => vec![*length, *consumed],
            _ => Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
enum DropAction {
    /// Compiler-owned source aggregate storage, after source teardown.
    ReleaseStorage,
    Call(String),
    Structural(Vec<StructuralFieldDrop>),
    /// A container declaration cannot make an element copyable. This sentinel
    /// keeps unsupported recursive destruction from degrading to raw storage
    /// release while preserving the originating container type for diagnostics.
    UnsupportedContiguousElement {
        container: String,
        element: TypeKind,
    },
    /// A concrete container cleanup must never dispatch to its unresolved
    /// generic source hook. Semantic ownership planning records this
    /// specialization as a root before code generation.
    UnsupportedContiguousRelease {
        container: String,
        release: String,
    },
    /// Destroy each initialized contiguous element, then invoke the container's
    /// ordinary consuming release hook for its backing allocation.
    ContiguousElements {
        pointer_offset: u16,
        length_offset: u16,
        element_slots: u8,
        element_action: Option<Box<DropAction>>,
        release: String,
    },
    FreeClosureEnv,
    /// Destroy the active variant's owned payloads, then the enum storage.
    EnumPayloads(Vec<EnumVariantDrop>),
    /// A value of a recursive type (`List` in `List`, `Node` in
    /// `Option[Node]`): its generated drop function, called through its
    /// address, destroys it.
    RecursiveDrop { glue: String, ty: TypeKind },
    /// A `dyn Trait` value: a 24-byte block (value, vtable, destroy). The
    /// destroy word is 0 when the value owns nothing or a by-value method
    /// consumed it, `DYN_DESTROY_STORAGE` when only the value's storage is
    /// released, and otherwise the address of the concrete type's drop glue.
    DynObject,
    /// A fixed array in a register block: destroy each element (its
    /// `element_slots` consecutive registers) in order.
    FixedArray {
        len: u8,
        element_slots: u8,
        element: Box<DropAction>,
    },
    /// A variadic parameter's owned elements (the callee owns the caller's
    /// packed block): destroy those from index `consumed` (a register a
    /// by-value iteration advances) to `length` (plan item 49).
    VariadicTail {
        length: u8,
        consumed: u8,
        element_slots: u8,
        element: Box<DropAction>,
    },
}

/// The destroy word of a trait object whose value needs only its storage
/// released (no glue function).
const DYN_DESTROY_STORAGE: u16 = 1;

/// How a trait object destroys its concrete value.
enum DynDestroy {
    Nothing,
    Storage,
    Glue(String),
}

/// The owned payload slots of one enum variant.
#[derive(Clone, Debug)]
struct EnumVariantDrop {
    tag: u16,
    payloads: Vec<StructuralFieldDrop>,
}

/// A compiler-generated cleanup step for a field of an eligible aggregate.
///
/// This initial structural-drop slice intentionally covers only acyclic,
/// non-generic, non-C-layout structs without a source destructor hook. Keeping
/// the field action explicit makes it impossible to silently recurse through a
/// manual `free(self)` implementation or an unsupported container/enum shape.
#[derive(Clone, Debug)]
struct StructuralFieldDrop {
    offset: u16,
    action: Box<DropAction>,
}

struct LoopFrame {
    /// Scopes below this depth persist for the lifetime of the loop.
    cleanup_depth: usize,
    break_jumps: Vec<usize>,
    continue_jumps: Vec<usize>,
}

/// Address of an lvalue so it can be loaded and stored without re-evaluating
/// the base expression twice. This makes compound assignment and inc/dec on
/// non-identifier targets correct even when register allocation reuses slots.
enum LvalueAddr {
    Ident {
        name: String,
    },
    /// A multi-slot field of a plain struct (a fixed array stored inline):
    /// slot `k` at `offset + 8k`.
    FieldBlock {
        obj: u8,
        offset: u16,
        slots: usize,
    },
    Deref {
        ptr: u8,
        width: MemWidth,
        signed: bool,
        float32: bool,
    },
    /// `*r` of a safe reference to a multi-slot value (`&str!`): slots
    /// follow the reference's stride tag (`fixed_array_reference_layout`).
    ReferenceBlock {
        reference: u8,
        slots: usize,
    },
    ForeignGlobal {
        ptr: u8,
        width: MemWidth,
        signed: bool,
        float32: bool,
    },
    Field {
        obj: u8,
        offset: u16,
        width: MemWidth,
        signed: bool,
        float32: bool,
    },
    BitField {
        obj: u8,
        layout: crate::semantic::BitFieldLayout,
    },
    IndexArray {
        obj: u8,
        idx: u8,
        index_target: String,
        set_target: String,
    },
    IndexSlice {
        ptr: u8,
        idx: u8,
    },
    IndexFixed {
        base: u8,
        idx: u8,
        literal: Option<u64>,
        block_length: u8,
        /// Register slots of one element (`[str; 2]`: 2); `idx` and
        /// `literal` are slot offsets when it exceeds 1.
        slots: u8,
    },
}

impl LoopFrame {
    fn new(cleanup_depth: usize) -> Self {
        Self {
            cleanup_depth,
            break_jumps: Vec::new(),
            continue_jumps: Vec::new(),
        }
    }
}

impl<'a> FnCompiler<'a> {
    fn new(
        name: &str,
        param_count: usize,
        fn_index: &'a HashMap<String, u16>,
        contiguous_element_containers: &'a HashMap<String, ContiguousElementContainer>,
        const_map: &'a HashMap<(usize, usize), ConstValue>,
        type_map: &'a HashMap<(usize, usize), TypeKind>,
        autoderef_map: &'a HashMap<(usize, usize), AutoDeref>,
        import_names: &'a HashSet<String>,
        struct_defs: &'a HashMap<String, Vec<(String, TypeKind)>>,
        struct_sizes: &'a HashMap<String, usize>,
        struct_field_offsets: &'a HashMap<String, Vec<(String, usize)>>,
        struct_alignments: &'a HashMap<String, usize>,
        bit_field_layouts: &'a HashMap<String, HashMap<String, crate::semantic::BitFieldLayout>>,
        repr_c_structs: &'a HashSet<String>,
        type_aliases: &'a HashMap<String, (Vec<String>, TypeKind)>,
        foreign_imports: &'a HashMap<String, ForeignSymbol>,
        foreign_globals: &'a HashMap<String, crate::semantic::ForeignGlobalInfo>,
        trait_impls: &'a HashMap<String, std::collections::HashSet<String>>,
        variadic_fn_info: &'a HashMap<String, usize>,
        enum_defs: &'a HashMap<String, HashMap<String, usize>>,
        enum_payloads: &'a HashMap<String, (Vec<String>, Vec<Vec<TypeKind>>)>,
        explicit_shared_receiver_methods: &'a HashSet<String>,
        explicit_exclusive_receiver_methods: &'a HashSet<String>,
        consuming_receiver_methods: &'a HashSet<String>,
        str_variadic_fns: &'a HashSet<String>,
        variadic_intrinsic_fns: &'a HashSet<String>,
        layout_intrinsics: &'a HashMap<String, &'static str>,
        runtime_panic: &'a Option<RuntimePanic>,
        monomorphizations: &'a [crate::semantic::MonomorphizationInfo],
        fn_value_layouts: &'a HashMap<String, crate::runtime_layout::FnValueLayout>,
        trait_method_slots: &'a HashMap<String, Vec<String>>,
        trait_method_signatures: &'a HashMap<
            String,
            HashMap<String, crate::semantic::TraitMethodSignature>,
        >,
        output_chunks: &'a mut Vec<Chunk>,
        type_subst: HashMap<String, TypeKind>,
        named_call_slots: &'a NamedCallSlots,
        source_files: &'a [SourceFile],
        annotated_exprs: &'a [crate::semantic::ExprAnnotation],
        annotation_positions: &'a HashMap<(usize, usize), usize>,
        terminal_statements: &'a std::collections::BTreeSet<(usize, usize)>,
        match_pattern_tags: &'a HashMap<(usize, usize), usize>,
        resolution_errors: Rc<RefCell<Vec<String>>>,
        bound_names: HashSet<String>,
        format_result_type: Option<TypeKind>,
        symbol_table: &'a crate::semantic::SymbolTable,
        impl_generic_params: &'a HashMap<String, Vec<String>>,
        checked_string_abi: &'a Option<crate::semantic::CheckedStringAbi>,
        type_name_bindings: &'a HashMap<String, crate::semantic::ResolvedBinding>,
        struct_generic_params: &'a HashMap<String, Vec<String>>,
    ) -> Self {
        Self {
            chunk: Chunk::with_params(name, param_count),
            regs: HashMap::new(),
            local_types: HashMap::new(),
            binding_slots: HashMap::new(),
            next_reg: 0,
            reg_high_water: 0,
            reserved_drop_guard: None,
            field_moved_guards: HashSet::new(),
            hook_unless_moved: HashMap::new(),
            codegen_error: None,
            resolution_errors,
            bound_names,
            drop_scopes: Vec::new(),
            pad_nodes: Vec::new(),
            pad_node_keys: HashMap::new(),
            view_lends_in_progress: HashSet::new(),
            copied_values: HashSet::new(),
            fn_index,
            contiguous_element_containers,
            const_map,
            type_map,
            autoderef_map,
            import_names,
            struct_defs,
            struct_sizes,
            struct_field_offsets,
            struct_alignments,
            bit_field_layouts,
            repr_c_structs,
            type_aliases,
            foreign_imports,
            foreign_globals,
            trait_impls,
            variadic_fn_info,
            enum_defs,
            enum_payloads,
            explicit_shared_receiver_methods,
            explicit_exclusive_receiver_methods,
            consuming_receiver_methods,
            str_variadic_fns,
            variadic_intrinsic_fns,
            layout_intrinsics,
            runtime_panic,
            monomorphizations,
            fn_value_layouts,
            trait_method_slots,
            trait_method_signatures,
            output_chunks,
            closure_occurrences: HashMap::new(),
            closure_env_regs: HashSet::new(),
            generating_drop_glue: HashSet::new(),
            dyn_coercions_in_progress: HashSet::new(),
            lent_arms: HashSet::new(),
            destroying: false,
            type_subst,
            named_call_slots,
            source_files,
            annotated_exprs,
            annotation_positions,
            terminal_statements,
            match_pattern_tags,
            loop_stack: Vec::new(),
            expression_depth: 0,
            pending_consumption: HashSet::new(),
            named_argument_spans: HashSet::new(),
            written_order_values: HashMap::new(),
            expression_temporaries: Vec::new(),
            format_result_type,
            exclusive_ref_bindings: false,
            symbol_table,
            impl_generic_params,
            checked_string_abi,
            type_name_bindings,
            struct_generic_params,
            format_scratch: Vec::new(),
            format_owners: Vec::new(),
        }
    }

    fn merge_named_args(
        &mut self,
        span: Span,
        positional: &[Expr],
        named: &[(String, Expr)],
    ) -> Result<Vec<Expr>, String> {
        self.named_argument_spans
            .extend(named.iter().map(|(_, value)| (value.span.start, value.span.end)));
        order_named_arguments(
            self.named_call_slots.get(&(span.start, span.end)),
            positional,
            named,
        )
    }

    /// A call's actuals in declared parameter order, so that the `index`th
    /// is the `index`th parameter's (batch 5 review round 2: `mid("{}",
    /// s=st, v=nstr()?)` checked `s=st` against parameter `v`, and `st`
    /// leaked). Without a resolved mapping they stay in written order.
    fn declared_order_actuals<'e>(
        &self,
        span: Span,
        positional: &'e [Expr],
        named: &'e [(String, Expr)],
    ) -> Vec<&'e Expr> {
        if !named.is_empty()
            && let Some(slots) = self.named_call_slots.get(&(span.start, span.end)).and_then(Option::as_ref)
            && let Ok(ordered) = crate::evaluation::ordered_call_arguments(
                slots.iter().map(|(role, slot)| (role, *slot)),
                positional,
                named,
            )
        {
            return ordered;
        }
        positional.iter().chain(named.iter().map(|(_, value)| value)).collect()
    }

    /// Compile the by-value arguments of a call (each consumed by it) and
    /// return their registers in declared order. A call with named
    /// arguments evaluates them in written order: positional ones precede
    /// named ones in the source, so ascending source position is that order.
    fn compile_consumed_arguments(&mut self, args: &[Expr]) -> Vec<u8> {
        let mut registers = vec![0u8; args.len()];
        for index in self.written_argument_order(args) {
            registers[index] = self.argument_value(&args[index], true);
        }
        registers
    }

    /// The order a call evaluates its actuals (given in declared order) in:
    /// written order, which differs only when some of them are named.
    fn written_argument_order(&self, args: &[Expr]) -> Vec<usize> {
        let mut order: Vec<usize> = (0..args.len()).collect();
        if args
            .iter()
            .any(|arg| self.named_argument_spans.contains(&(arg.span.start, arg.span.end)))
        {
            order.sort_by_key(|&index| args[index].span.start);
        }
        order
    }

    /// The value of a call argument: the one `evaluate_actuals_in_written_order`
    /// already computed, or a new one (consumed by the call when `consumed`).
    fn argument_value(&mut self, arg: &Expr, consumed: bool) -> u8 {
        if let Some(value) = self.written_order_values.remove(&(arg.span.start, arg.span.end)) {
            return value;
        }
        if consumed {
            self.mark_consumed_expr(arg);
        }
        self.compile_value(arg)
    }

    /// A call path that assembles its actuals in declared order around a
    /// variadic tail or a format template evaluates a named call's actuals
    /// first, in written order (asks.txt В57 -> А, plan C20dz); the path
    /// then takes each value through `argument_value`. `mode` says how the
    /// path evaluates actual `index`: `None` when it evaluates nothing (a
    /// literal template, a forwarded `...tail`), else whether it consumes it.
    fn evaluate_actuals_in_written_order(
        &mut self,
        args: &[Expr],
        mode: impl Fn(&Self, usize, &Expr) -> Option<bool>,
    ) {
        let order = self.written_argument_order(args);
        if order.iter().enumerate().all(|(position, &index)| position == index) {
            return;
        }
        let modes: Vec<Option<bool>> = args
            .iter()
            .enumerate()
            .map(|(index, arg)| mode(self, index, arg))
            .collect();
        for index in order {
            let Some(consumed) = modes[index] else {
                continue;
            };
            let arg = &args[index];
            let value = self.argument_value(arg, consumed);
            self.written_order_values.insert((arg.span.start, arg.span.end), value);
        }
    }

    /// Resolve a type through the monomorphization substitution map.
    /// Generic param references `T` → concrete type; all others pass through.
    fn resolve_type(&self, ty: &TypeKind) -> TypeKind {
        match crate::type_resolution::resolve_type(
            ty,
            self.type_aliases,
            &self.type_subst,
            &self.bound_names,
            |name| {
                self.type_name_bindings
                    .get(name)
                    .map(|binding| binding.name.clone())
            },
        ) {
            Ok(resolved) => resolved,
            Err(error) => {
                self.resolution_errors.borrow_mut().push(error.to_string());
                TypeKind::Error
            }
        }
    }

    /// Look up the type for a span from the type_map, resolving generic params through
    /// the monomorphization substitution map.
    fn type_of_span(&self, key: (usize, usize)) -> Option<TypeKind> {
        if let Some(view) = self.exclusive_view_lend(key) {
            return Some(view);
        }
        let ty = self.type_map.get(&key).map(|ty| self.resolve_type(ty))?;
        // The slot itself while it is being read: the `&X!`.
        if self.view_lends_in_progress.contains(&key)
            && self.autoderef_map.get(&key) == Some(&AutoDeref::SharedExclusiveRead)
            && let TypeKind::Ref { inner } = ty
        {
            return Some(TypeKind::MutRef { inner });
        }
        Some(ty)
    }

    /// The `&X` view a `&X!` lent as `&X` becomes in this specialization,
    /// when `&X` is a `str` view rather than a pointer (`X` = `str`,
    /// `&str`, or a type parameter bound to one): the expression then loads
    /// the view out of the variable it points to (C20ey).
    fn exclusive_view_lend(&self, key: (usize, usize)) -> Option<TypeKind> {
        if self.view_lends_in_progress.contains(&key) {
            return None;
        }
        let inner = match (self.autoderef_map.get(&key)?, self.resolve_type(self.type_map.get(&key)?)) {
            (AutoDeref::ExclusiveViewLend, TypeKind::MutRef { inner })
            | (AutoDeref::SharedExclusiveRead, TypeKind::Ref { inner }) => inner,
            _ => return None,
        };
        // `&X` of a `str` chain is `X`'s value (`&str` the view, `&(&str!)`
        // the `&str!`), while `&X!` is the address of the variable.
        let pointee = self.resolve_type(&inner.node);
        crate::evaluation::is_string_view_type(&pointee).then(|| TypeKind::Ref {
            inner: Box::new(Type::new(pointee, inner.span)),
        })
    }

    /// Resolve an aggregate receiver for field layout lookup. Explicit method
    /// receivers keep their `&T` / `&T!` type for ownership analysis, but the
    /// runtime field address is the referenced aggregate itself.
    /// The aggregate a field access reaches: every reference level is
    /// dereferenced, as `aggregate_handle` loads them (plan C20eq).
    fn aggregate_type_of_span(&self, key: (usize, usize)) -> Option<TypeKind> {
        let mut ty = self.resolve_type(&self.type_of_span(key)?);
        while let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = ty {
            ty = self.resolve_type(&inner.node);
        }
        Some(ty)
    }

    fn type_of_expr(&self, expr: &Expr) -> Option<TypeKind> {
        if let ExprKind::Group(inner) = &expr.node {
            // A loaded `(r)` has the loaded type, not `r`'s (C20ey).
            if self.should_autoderef(expr.span) {
                return self.type_of_span((expr.span.start, expr.span.end));
            }
            return self.type_of_expr(inner);
        }
        if let ExprKind::Cast { ty, .. } = &expr.node {
            return Some(self.resolve_type(&ty.node));
        }
        // A variadic parameter's local type is its element type; the
        // parameter itself is a slice (`...xs: CB`, plan C20fg).
        if let ExprKind::Ident(name) = &expr.node
            && let Some(ty) = self.local_types.get(name)
            && !self.regs.contains_key(&format!("__len_{name}"))
        {
            let local = self.resolve_type(ty);
            if matches!(local, TypeKind::CFn { .. }) {
                return Some(local);
            }
        }
        self.type_of_span((expr.span.start, expr.span.end))
    }

    /// `p as *T` (possibly grouped) where `T` is a type parameter of the
    /// specialization being compiled.
    fn raw_pointer_to_type_parameter(&self, pointer: &Expr) -> bool {
        let mut pointer = pointer;
        while let ExprKind::Group(inner) = &pointer.node {
            pointer = inner;
        }
        let ExprKind::Cast { ty, .. } = &pointer.node else {
            return false;
        };
        matches!(&ty.node, TypeKind::RawPtr { inner, .. }
            if matches!(&inner.node, TypeKind::Named { name, type_args }
                if type_args.is_empty() && self.type_subst.contains_key(name)))
    }

    /// Whether `expr` is `*(p as *T)` of a type parameter `T`, which takes
    /// the value out of raw storage (safety.md).
    fn takes_raw_storage(&self, expr: &Expr) -> bool {
        matches!(&strip_codegen_groups(expr).node, ExprKind::Unary { op: UnaryOpKind::Deref, expr: pointer }
            if self.raw_pointer_to_type_parameter(pointer))
    }

    /// Resolve the physical access required by an explicit raw-pointer
    /// dereference, sharing C scalar conversion rules with fields and globals.
    /// Safe-reference accesses retain the VM's 8-byte slot layout.
    fn raw_pointee_access(&self, ptr_expr: &Expr) -> (MemWidth, bool, bool) {
        let Some(TypeKind::RawPtr { inner, .. }) = self.type_of_expr(ptr_expr) else {
            // Safe references point at VM slots, including internal f32 values.
            return (MemWidth::Qword, false, false);
        };
        let (width, signed, _, float32) = self.c_memory_access(&inner.node);
        (width, signed, float32)
    }

    fn c_memory_access(&self, ty: &TypeKind) -> (MemWidth, bool, u64, bool) {
        match self.resolve_type(ty) {
            TypeKind::Int8 => (MemWidth::Byte, true, 1, false),
            TypeKind::Uint8 | TypeKind::Bool => (MemWidth::Byte, false, 1, false),
            TypeKind::Int16 => (MemWidth::Word, true, 2, false),
            TypeKind::Uint16 => (MemWidth::Word, false, 2, false),
            TypeKind::Int32 => (MemWidth::Dword, true, 4, false),
            TypeKind::Uint32 => (MemWidth::Dword, false, 4, false),
            TypeKind::Float32 => (MemWidth::Dword, false, 4, true),
            _ => (MemWidth::Qword, false, 8, false),
        }
    }

    fn emit_c_load(&mut self, address: u8, width: MemWidth, signed: bool, float32: bool) -> u8 {
        let dst = self.alloc_reg();
        let mut instruction = mem_load_w(address, dst, 0, width, signed);
        if float32 {
            instruction.flags |= FLOAT_FLAG;
        }
        self.chunk.emit(instruction);
        dst
    }

    fn emit_c_store(&mut self, address: u8, source: u8, width: MemWidth, float32: bool) {
        let mut instruction = mem_store_w(address, source, 0, width);
        if float32 {
            instruction.flags |= FLOAT_FLAG;
        }
        self.chunk.emit(instruction);
    }

    fn emit_indexed_c_address(&mut self, base: u8, index: u8, elem_size: u64) -> u8 {
        if elem_size == 1 {
            let address = self.alloc_reg();
            self.chunk.emit(rrr(Opcode::Add, address, base, index));
            return address;
        }
        let size = self.emit_u64_constant(elem_size);
        let offset = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mul, offset, index, size));
        let address = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Add, address, base, offset));
        address
    }

    /// The latest annotation of the span `key`.
    fn annotation_at(&self, key: (usize, usize)) -> Option<&'a crate::semantic::ExprAnnotation> {
        let annotations: &'a [crate::semantic::ExprAnnotation] = self.annotated_exprs;
        self.annotation_positions.get(&key).map(|position| &annotations[*position])
    }

    /// Look up the resolved function name annotation for a span, if any.
    fn inferred_type_args_for_span(&self, span: crate::parser::ast::Span) -> Vec<Type> {
        self.annotation_at((span.start, span.end))
            .map(|ann| {
                ann.inferred_type_args
                    .iter()
                    .map(|ty| Spanned::new(ty.clone(), span))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The function that `Type.f(..)` or `module.f(..)` names: `object` is no
    /// value there, so the actuals are the function's parameters from the
    /// first one on, without a receiver.
    fn qualified_call_target(
        &self,
        expr: &Expr,
        object: &Expr,
        method: &str,
        enclosing: &[ArmBinding],
    ) -> Option<String> {
        if self.module_import_base(object).is_none() {
            let ExprKind::Ident(name) = &object.node else {
                return None;
            };
            if self.regs.contains_key(name)
                || enclosing.iter().any(|binding| binding.name == *name)
                || self.type_of_expr(object).is_some()
            {
                return None;
            }
        }
        self.resolved_fn_for_span(expr.span).or_else(|| match &object.node {
            ExprKind::Ident(name) => {
                // Through an alias too (`type LA = L; LA.log(..)`).
                let named = TypeKind::Named { name: name.clone(), type_args: Vec::new() };
                Some(format!("{}.{method}", type_kind_base_name(&self.resolve_type(&named))))
            }
            _ => None,
        })
    }

    fn resolved_fn_for_span(&self, span: crate::parser::ast::Span) -> Option<String> {
        self.annotation_at((span.start, span.end)).and_then(|ann| ann.resolved_fn.clone())
    }

    fn foreign_global_for_span(
        &self,
        span: crate::parser::ast::Span,
    ) -> Option<crate::semantic::ForeignGlobalInfo> {
        let resolved = self
            .annotation_at((span.start, span.end))?
            .resolved_global
            .as_ref()?;
        self.foreign_globals.get(resolved).cloned()
    }

    fn emit_foreign_global_address(&mut self, global: &crate::semantic::ForeignGlobalInfo) -> u8 {
        let Some(ty) = abi_type_from_layout(
            &global.ty,
            self.struct_defs,
            self.struct_sizes,
            self.struct_field_offsets,
            self.struct_alignments,
            self.bit_field_layouts,
            self.repr_c_structs,
            self.type_aliases,
            self.type_name_bindings,
            &self.resolution_errors,
        ) else {
            self.codegen_error.get_or_insert_with(|| {
                format!(
                    "unsupported ABI type for foreign global `{}`",
                    global.symbol
                )
            });
            return self.alloc_reg();
        };
        let constant = self
            .chunk
            .add_constant(ConstPoolEntry::ForeignGlobal(AbiForeignGlobal {
                symbol: global.symbol.clone(),
                ty,
            }));
        let address = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovConst, address, constant));
        address
    }

    fn foreign_global_lvalue(&mut self, span: crate::parser::ast::Span) -> Option<LvalueAddr> {
        let global = self.foreign_global_for_span(span)?;
        let address = self.emit_foreign_global_address(&global);
        let (width, signed, _, float32) = self.c_memory_access(&global.ty);
        Some(LvalueAddr::ForeignGlobal {
            ptr: address,
            width,
            signed,
            float32,
        })
    }

    /// The typechecker marked `expr` as a concrete value used where a trait
    /// object is expected. Nested expressions with the same span (a call and
    /// its callee) see the claim and are left alone.
    /// A recorded `dyn` coercion of `expr`: the concrete type, its type
    /// arguments, the trait, and whether `expr` is a `&Concrete` borrowed as
    /// `&dyn Trait` (see `borrowed_dyn_reference`).
    fn claim_dyn_coercion(
        &mut self,
        expr: &Expr,
    ) -> Option<(String, Vec<TypeKind>, String, bool)> {
        let key = (expr.span.start, expr.span.end);
        if !self.dyn_coercions_in_progress.insert(key) {
            return None;
        }
        let trait_name = self.annotation_at(key).and_then(|annotation| annotation.dyn_coercion.clone());
        let concrete = trait_name.as_ref().and_then(|_| self.type_of_span(key));
        match (trait_name, concrete) {
            (Some(trait_name), Some(TypeKind::Named { name, type_args })) => Some((
                name,
                type_args.into_iter().map(|argument| argument.node).collect(),
                trait_name,
                false,
            )),
            // A type parameter `T: Trait` specialized with a reference
            // (`T = &K`) would become an owned trait object around the
            // reference: no impl targets `&K`, and the `&dyn` layout built
            // for a borrowed argument is not a `dyn` value (C20es; batch 1
            // review: `[x, a]` of `a: T` crashed).
            (Some(trait_name), Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. }))
                if self.type_map.get(&key).is_some_and(|written| {
                    matches!(written, TypeKind::Named { name, type_args }
                        if type_args.is_empty() && self.type_subst.contains_key(name))
                }) =>
            {
                let concrete = self.type_of_span(key).expect("matched above");
                self.codegen_error.get_or_insert_with(|| {
                    format!(
                        "a type parameter specialized with the reference `{concrete}` cannot become `dyn {trait_name}`: a trait object owns its value; pass the value, or take the parameter by reference (`x: &T`)"
                    )
                });
                self.dyn_coercions_in_progress.remove(&key);
                None
            }
            (Some(trait_name), Some(TypeKind::Ref { inner }))
                if let TypeKind::Named { name, type_args } = self.resolve_type(&inner.node) =>
            {
                Some((
                    name,
                    type_args.into_iter().map(|argument| argument.node).collect(),
                    trait_name,
                    true,
                ))
            }
            // A generic `T: Trait` specialized with a type that has no
            // trait-object representation (a primitive): never skip silently.
            (Some(trait_name), Some(other)) => {
                self.codegen_error.get_or_insert_with(|| {
                    format!("`{other}` cannot become `dyn {trait_name}`: trait objects hold named types")
                });
                self.dyn_coercions_in_progress.remove(&key);
                None
            }
            _ => {
                self.dyn_coercions_in_progress.remove(&key);
                None
            }
        }
    }

    /// Whether the typechecker converted `expr`, a `&Concrete` call
    /// argument, to `&dyn Trait`.
    fn is_borrowed_dyn_coercion(&self, expr: &Expr) -> bool {
        let key = (expr.span.start, expr.span.end);
        self.annotation_at(key)
            .is_some_and(|annotation| annotation.dyn_coercion.is_some())
            && matches!(self.type_of_span(key), Some(TypeKind::Ref { .. }))
    }

    /// `&Concrete` passed as `&dyn Trait`: a trait object block whose value
    /// word is the referenced value and whose destroy word is 0 (it borrows),
    /// released by the full expression's cleanup; the argument is the
    /// address of the block's slot, like any `&dyn` reference.
    fn borrowed_dyn_reference(
        &mut self,
        expr: &Expr,
        reference: u8,
        type_name: &str,
        type_args: &[TypeKind],
        trait_name: &str,
    ) -> u8 {
        let value = self.alloc_reg();
        self.chunk.emit(mem_load(reference, value, 0));
        let block = self.coerce_to_dyn(value, type_name, type_args, trait_name);
        let nothing = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, nothing, 0));
        self.chunk.emit(rrr(Opcode::FieldStore, nothing, block, 16));
        let key = (expr.span.start, expr.span.end);
        match self
            .expression_temporaries
            .iter_mut()
            .find(|temp| temp.borrowed_dyn && temp.span == key)
        {
            Some(temp) => {
                self.chunk.emit(rrr(Opcode::Mov, temp.slot, block, 0));
                temp.produced = true;
                temp.value_reg = Some(block);
            }
            None => {
                self.codegen_error.get_or_insert_with(|| {
                    "a `&dyn` argument block has no full-expression owner slot".to_string()
                });
            }
        }
        let address = self.alloc_reg();
        self.chunk.emit(mem_lea_block(block, address, 0, 1));
        address
    }

    fn is_c_abi_function_span(&self, span: crate::parser::ast::Span) -> bool {
        self.annotation_at((span.start, span.end))
            .is_some_and(|annotation| annotation.c_abi_function)
    }

    fn c_callback_signature(&self, ty: &TypeKind) -> Option<AbiSignature> {
        let TypeKind::CFn { params, return_ty } = self.resolve_type(ty) else {
            return None;
        };
        Some(AbiSignature {
            params: params
                .iter()
                .map(|param| {
                    abi_type_from_layout(
                        &param.node,
                        self.struct_defs,
                        self.struct_sizes,
                        self.struct_field_offsets,
                        self.struct_alignments,
                        self.bit_field_layouts,
                        self.repr_c_structs,
                        self.type_aliases,
                        self.type_name_bindings,
                        &self.resolution_errors,
                    )
                })
                .collect::<Option<Vec<_>>>()?,
            return_type: abi_type_from_layout(
                &return_ty.node,
                self.struct_defs,
                self.struct_sizes,
                self.struct_field_offsets,
                self.struct_alignments,
                self.bit_field_layouts,
                self.repr_c_structs,
                self.type_aliases,
                self.type_name_bindings,
                &self.resolution_errors,
            )?,
            variadic: false,
        })
    }

    /// True if semantic analysis marked this expression span for auto-deref.
    fn should_autoderef(&self, span: crate::parser::ast::Span) -> bool {
        match self.autoderef_map.get(&(span.start, span.end)) {
            Some(AutoDeref::Load) => true,
            Some(AutoDeref::ExclusiveViewLend | AutoDeref::SharedExclusiveRead) => {
                self.exclusive_view_lend((span.start, span.end)).is_some()
            }
            None => false,
        }
    }

    /// If `span` is marked auto-deref, load the value at the pointer in `ptr_reg`
    /// and return the register holding the loaded value. Otherwise returns `ptr_reg`.
    fn emit_autoderef_load(&mut self, span: crate::parser::ast::Span, ptr_reg: u8) -> u8 {
        if !self.should_autoderef(span) {
            return ptr_reg;
        }
        // Analysis marks physical VM-slot loads. Shared &str views need no
        // load, while exclusive &str! references address the view's slot.
        // The span's type is the loaded value's: a multi-slot value (a fat
        // `str` behind `&str!`) loads all its words, following the
        // reference's stride tag (`fixed_array_reference_layout`).
        let slots = self
            .type_of_span((span.start, span.end))
            .map(|ty| self.resolve_type(&ty))
            .and_then(|ty| crate::runtime_layout::runtime_value_layout(&ty).slot_count())
            .unwrap_or(1);
        if slots > 1 {
            return self.emit_reference_block_load(ptr_reg, slots);
        }
        let dst = self.alloc_reg();
        self.chunk.emit(mem_load(ptr_reg, dst, 0));
        dst
    }

    /// Lower a numeric `as` conversion of the one-slot `value`. Integers keep
    /// a canonical slot (sign- or zero-extended from their width), so a
    /// narrower or differently signed target truncates and re-extends; casts
    /// across the integer/float families and f64 -> f32 use the private
    /// conversion intrinsics. Other casts keep the value unchanged.
    fn emit_numeric_cast(&mut self, value: u8, source: &TypeKind, target: &TypeKind) -> u8 {
        use crate::bytecode::instruction::numeric_cast as id;
        let Some(target_kind) = NumericKind::of(target) else {
            return value;
        };
        let Some(source_kind) = NumericKind::of(source) else {
            return value;
        };
        let intrinsic = match (source_kind, target_kind) {
            (NumericKind::Integer { .. }, NumericKind::Integer { bits: 64, .. }) => return value,
            (NumericKind::Integer { .. }, NumericKind::Integer { bits, signed }) => {
                if source_kind == target_kind {
                    return value;
                }
                return self.emit_integer_narrowing(value, bits, signed);
            }
            (NumericKind::Integer { signed, .. }, NumericKind::Float { single }) => {
                match (signed, single) {
                    (true, false) => id::SIGNED_TO_F64,
                    (false, false) => id::UNSIGNED_TO_F64,
                    (true, true) => id::SIGNED_TO_F32,
                    (false, true) => id::UNSIGNED_TO_F32,
                }
            }
            (NumericKind::Float { .. }, NumericKind::Integer { bits, signed }) => {
                match (signed, bits) {
                    (true, 8) => id::F64_TO_I8,
                    (true, 16) => id::F64_TO_I16,
                    (true, 32) => id::F64_TO_I32,
                    (true, _) => id::F64_TO_I64,
                    (false, 8) => id::F64_TO_U8,
                    (false, 16) => id::F64_TO_U16,
                    (false, 32) => id::F64_TO_U32,
                    (false, _) => id::F64_TO_U64,
                }
            }
            (NumericKind::Float { single: false }, NumericKind::Float { single: true }) => {
                id::F64_TO_F32
            }
            (NumericKind::Float { .. }, NumericKind::Float { .. }) => return value,
        };
        let converted = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mov, converted, value, 0));
        let mut instruction = ri16(Opcode::Intrinsic, converted, intrinsic);
        instruction.flags = 1;
        self.chunk.emit(instruction);
        converted
    }

    /// Integer arithmetic runs on 64-bit slots; a result of a narrower type
    /// wraps to its width (platform contract: native wrap, not checked) so the
    /// slot stays sign- or zero-extended like every other value of the type.
    fn wrap_narrow_integer(&mut self, value: u8, key: (usize, usize)) -> u8 {
        match self.type_of_span(key).as_ref().and_then(NumericKind::of) {
            Some(NumericKind::Integer { bits, signed }) if bits < 64 => {
                self.emit_integer_narrowing(value, bits, signed)
            }
            _ => value,
        }
    }

    /// Integer `+ - *` are checked (like `**`, D-016): a result outside the
    /// operand type panics with Rust's message. Narrow types compare the
    /// exact 64-bit result with its value re-extended from the type width;
    /// 64-bit types use sign tests, unsigned comparisons or the multiply
    /// overflow flag. Returns the (canonical) result.
    fn emit_overflow_checked(
        &mut self,
        op: OverflowOp,
        left: u8,
        right: u8,
        result: u8,
        key: (usize, usize),
        span: Span,
    ) -> u8 {
        let Some(NumericKind::Integer { bits, signed }) =
            self.type_of_span(key).as_ref().and_then(NumericKind::of)
        else {
            return result;
        };
        // Scratch registers (probes and the panic call) are dead after the
        // check; release them so long expressions stay within 255 slots.
        let mark = self.next_reg;
        let message = match op {
            OverflowOp::Add => "attempt to add with overflow",
            OverflowOp::Sub => "attempt to subtract with overflow",
            OverflowOp::Mul => "attempt to multiply with overflow",
            OverflowOp::Negate => "attempt to negate with overflow",
        };
        if bits < 64 {
            let narrowed = self.emit_integer_narrowing(result, bits, signed);
            self.chunk.emit(rrr(Opcode::Cmp, 0, result, narrowed));
            let fits = self.chunk.emit(ri16(Opcode::Je, 0, 0));
            self.emit_language_panic(span, message);
            self.chunk.patch_jump(fits, self.chunk.len() as u16);
            self.release_scratch_registers(mark);
            return result;
        }
        let fits = match (op, signed) {
            (OverflowOp::Mul, _) => {
                let probe = self.alloc_reg();
                let second = self.alloc_reg();
                debug_assert_eq!(second, probe + 1, "consecutive intrinsic arguments");
                self.chunk.emit(rrr(Opcode::Mov, probe, left, 0));
                self.chunk.emit(rrr(Opcode::Mov, second, right, 0));
                let mut overflows = ri16(
                    Opcode::Intrinsic,
                    probe,
                    if signed {
                        crate::bytecode::instruction::integer_arithmetic::SIGNED_MUL_OVERFLOWS
                    } else {
                        crate::bytecode::instruction::integer_arithmetic::UNSIGNED_MUL_OVERFLOWS
                    },
                );
                overflows.flags = 2;
                self.chunk.emit(overflows);
                self.chunk.emit(ri16(Opcode::Jz, probe, 0))
            }
            (OverflowOp::Add | OverflowOp::Sub | OverflowOp::Negate, true) => {
                // Signed overflow: the result's sign differs from the sign
                // both operands share (add) or from the minuend's when the
                // operands' signs differ (sub).
                let first = self.alloc_reg();
                let second = self.alloc_reg();
                if matches!(op, OverflowOp::Add) {
                    self.chunk.emit(rrr(Opcode::Xor, first, left, result));
                    self.chunk.emit(rrr(Opcode::Xor, second, right, result));
                } else {
                    self.chunk.emit(rrr(Opcode::Xor, first, left, right));
                    self.chunk.emit(rrr(Opcode::Xor, second, left, result));
                }
                self.chunk.emit(rrr(Opcode::And, first, first, second));
                let zero = self.alloc_reg();
                self.chunk.emit(ri16(Opcode::MovI, zero, 0));
                self.chunk.emit(rrr(Opcode::Cmp, 0, first, zero));
                self.chunk.emit(ri16(Opcode::Jge, 0, 0))
            }
            (OverflowOp::Add, false) => {
                self.chunk.emit(rrr(Opcode::Cmp, 0, result, left));
                let mut jump = ri16(Opcode::Jge, 0, 0);
                jump.flags |= UNSIGNED_FLAG;
                self.chunk.emit(jump)
            }
            (OverflowOp::Sub | OverflowOp::Negate, false) => {
                self.chunk.emit(rrr(Opcode::Cmp, 0, left, right));
                let mut jump = ri16(Opcode::Jge, 0, 0);
                jump.flags |= UNSIGNED_FLAG;
                self.chunk.emit(jump)
            }
        };
        self.emit_language_panic(span, message);
        self.chunk.patch_jump(fits, self.chunk.len() as u16);
        self.release_scratch_registers(mark);
        result
    }

    /// Hand back the registers that a `match` arm or an array element used,
    /// all from `mark` on: its value is in registers of the whole, so the
    /// next arm or element may take the same (plan C20hs). An owner left in
    /// its slot is found there from here on, no longer by its register.
    fn release_part_registers(&mut self, mark: u16) {
        let mut live_end = mark;
        for temporary in &mut self.expression_temporaries {
            live_end = live_end.max(temporary.slot as u16 + temporary.action.inline_slots().max(1) as u16);
            temporary.value_reg = temporary.value_reg.filter(|&reg| (reg as u16) < mark);
        }
        for &value in self.written_order_values.values() {
            live_end = live_end.max(value as u16 + 1);
        }
        for local in self.drop_scopes.iter().flatten() {
            let width = self.binding_slots.get(&local.reg).copied().unwrap_or(1);
            live_end = live_end.max(local.reg as u16 + width as u16).max(local.initialized as u16 + 1);
        }
        if live_end < self.next_reg {
            self.closure_env_regs.retain(|&reg| (reg as u16) < live_end);
            self.release_scratch_registers(live_end);
        }
    }

    /// Release scratch registers above `mark` once the code that used them
    /// has been emitted (the frame keeps their high-water size).
    fn release_scratch_registers(&mut self, mark: u16) {
        self.reg_high_water = self.reg_high_water.max(self.next_reg);
        self.binding_slots.retain(|&reg, _| (reg as u16) < mark);
        self.next_reg = mark;
    }

    /// Signed `MIN / -1` and `MIN % -1` overflow (and fault in hardware).
    fn emit_signed_division_guard(
        &mut self,
        dividend: u8,
        divisor: u8,
        key: (usize, usize),
        span: Span,
        remainder: bool,
    ) {
        let Some(NumericKind::Integer { bits, signed: true }) =
            self.type_of_span(key).as_ref().and_then(NumericKind::of)
        else {
            return;
        };
        let mark = self.next_reg;
        let minus_one = self.emit_u64_constant(u64::MAX);
        self.chunk.emit(rrr(Opcode::Cmp, 0, divisor, minus_one));
        let not_minus_one = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
        let minimum = self.emit_u64_constant((i64::MIN >> (64 - bits)) as u64);
        self.chunk.emit(rrr(Opcode::Cmp, 0, dividend, minimum));
        let not_minimum = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
        self.emit_language_panic(
            span,
            if remainder {
                "attempt to calculate the remainder with overflow"
            } else {
                "attempt to divide with overflow"
            },
        );
        let end = self.chunk.len() as u16;
        self.chunk.patch_jump(not_minus_one, end);
        self.chunk.patch_jump(not_minimum, end);
        self.release_scratch_registers(mark);
    }

    fn emit_integer_narrowing(&mut self, value: u8, bits: u32, signed: bool) -> u8 {
        let narrowed = self.alloc_reg();
        if signed {
            let shift = self.emit_u64_constant(u64::from(64 - bits));
            self.chunk.emit(rrr(Opcode::Shl, narrowed, value, shift));
            self.chunk.emit(rrr(Opcode::Sar, narrowed, narrowed, shift));
        } else {
            let mask = self.emit_u64_constant((1u64 << bits) - 1);
            self.chunk.emit(rrr(Opcode::And, narrowed, value, mask));
        }
        narrowed
    }

    fn is_float_span(&self, key: (usize, usize)) -> bool {
        matches!(
            self.type_of_span(key),
            Some(TypeKind::Float16 | TypeKind::Float32 | TypeKind::Float64)
        )
    }

    fn is_unsigned_span(&self, key: (usize, usize)) -> bool {
        matches!(
            self.type_of_span(key),
            Some(
                TypeKind::Uint8
                    | TypeKind::Uint16
                    | TypeKind::Uint32
                    | TypeKind::Uint64
                    | TypeKind::Usize
            )
        )
    }

    fn is_str_span(&self, key: (usize, usize)) -> bool {
        self.type_of_span(key)
            .as_ref()
            .is_some_and(|ty| self.is_string_type(ty))
    }

    fn is_string_type(&self, ty: &TypeKind) -> bool {
        is_string_view_type(ty) || self.owned_string_data_offset(ty).is_some()
    }

    /// Only the selected runtime declaration can supply the owned-string ABI.
    /// The semantic proof records the checked layout; spelling and field names
    /// at an individual use never establish a representation.
    fn owned_string_data_offset(&self, ty: &TypeKind) -> Option<u16> {
        let proof = self.checked_string_abi.as_ref()?;
        if let TypeKind::Named { name, .. } = ty
            && self.bound_names.contains(name)
            && !self.type_subst.contains_key(name)
        {
            return None;
        }
        if !proof.matches_type(ty) {
            return None;
        }
        self.symbol_table
            .entries
            .iter()
            .any(|entry| {
                entry.scope_depth == 0
                    && entry.name == proof.declaration.name
                    && entry.symbol.span == proof.declaration.span
                    && entry.symbol.kind == proof.declaration.kind
            })
            .then_some(proof.data_offset)
    }

    fn string_data_reg(&mut self, expr: &Expr, value: u8) -> u8 {
        if let Some(offset) = self
            .receiver_value_type(expr)
            .as_ref()
            .and_then(|ty| self.owned_string_data_offset(ty))
        {
            let value = self.aggregate_handle(value, self.type_of_expr(expr));
            let data = self.emit_inline_load(value, offset, self.str_slots());
            data
        } else {
            value
        }
    }

    /// Return -1, 0, or 1 for lexicographic UTF-8 string comparison.
    fn emit_string_cmp(&mut self, left: &Expr, right: &Expr) -> u8 {
        let left_value = self.compile_value(left);
        let left_data = self.string_data_reg(left, left_value);
        let right_value = self.compile_expr(right);
        let right_data = self.string_data_reg(right, right_value);
        // Pointers and lengths of both views (D-030): an embedded NUL is text.
        let words = self.str_slots();
        let arguments = self.reserve_reg_block(2 * words);
        for word in 0..words {
            self.chunk.emit(rrr(Opcode::Mov, arguments + word as u8, left_data + word as u8, 0));
            self.chunk.emit(rrr(Opcode::Mov, arguments + (words + word) as u8, right_data + word as u8, 0));
        }
        let mut compare = ri16(Opcode::Intrinsic, arguments, 33);
        compare.flags = (2 * words) as u8;
        self.chunk.emit(compare);
        let result = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mov, result, arguments, 0));
        result
    }

    /// Look up the monomorphized name for a generic function call.
    /// When inside a monomorphized function (type_subst non-empty), applies the substitution
    /// to resolve type variables (e.g. T→i32) before looking up the concrete specialization.
    fn resolve_monomorphized_name(&self, fn_name: &str, type_args: &[Type]) -> Option<String> {
        let raw_kinds: Vec<TypeKind> = type_args.iter().map(|t| t.node.clone()).collect();
        // Fast path: exact match on raw type args.
        if let Some(m) = self
            .monomorphizations
            .iter()
            .find(|m| m.fn_name == fn_name && types_equal_slice(&m.type_args, &raw_kinds))
        {
            // Verify the raw match resolves to a live name; if so, return it.
            if self.fn_index.contains_key(&m.mangled_name) {
                return Some(m.mangled_name.clone());
            }
        }
        // If inside a monomorphized context, substitute type vars and retry.
        if !self.type_subst.is_empty() {
            let subst_kinds: Vec<TypeKind> =
                raw_kinds.iter().map(|t| self.resolve_type(t)).collect();
            if !types_equal_slice(&subst_kinds, &raw_kinds) {
                // Look for a concrete monomorphization with the substituted types.
                if let Some(m) = self
                    .monomorphizations
                    .iter()
                    .find(|m| m.fn_name == fn_name && types_equal_slice(&m.type_args, &subst_kinds))
                {
                    return Some(m.mangled_name.clone());
                }
                // Not in the mono list; check if the mangled name is already in fn_index
                // (e.g. registered by a direct call from another site).
                let mangled =
                    crate::semantic::typecheck::mangle_monomorphized(fn_name, &subst_kinds);
                if self.fn_index.contains_key(&mangled) {
                    return Some(mangled);
                }
            }
        }

        // Call-site annotations may have expanded a type alias (for example
        // `Rune` to `u32`) while semantic monomorphization retained the source
        // spelling. Specializations are keyed by concrete runtime shape, so
        // compare the resolved forms before declaring a real missing chunk.
        let resolved_kinds: Vec<TypeKind> =
            raw_kinds.iter().map(|ty| self.resolve_type(ty)).collect();
        if let Some(mono) = self.monomorphizations.iter().find(|mono| {
            let resolved_mono_args: Vec<TypeKind> = mono
                .type_args
                .iter()
                .map(|ty| {
                    // Stored specialization arguments belong to their own
                    // declaration context. Applying this caller's substitution
                    // could turn a symbolic helper into a concrete candidate.
                    match crate::type_resolution::resolve_type(
                        ty,
                        self.type_aliases,
                        &HashMap::new(),
                        &self.bound_names,
                        |_| None,
                    ) {
                        Ok(resolved) => resolved,
                        Err(error) => {
                            self.resolution_errors.borrow_mut().push(error.to_string());
                            TypeKind::Error
                        }
                    }
                })
                .collect();
            mono.fn_name == fn_name
                && self.fn_index.contains_key(&mono.mangled_name)
                && types_equal_slice(&resolved_mono_args, &resolved_kinds)
        }) {
            return Some(mono.mangled_name.clone());
        }
        // Fall back to a raw match. emit_call_by_name reports a codegen error if
        // the resulting specialization was not registered in the function table.
        self.monomorphizations
            .iter()
            .find(|m| m.fn_name == fn_name && types_equal_slice(&m.type_args, &raw_kinds))
            .map(|m| m.mangled_name.clone())
    }

    /// Resolve a generic call to an emitted specialization. Falling back to an
    /// unmangled template would reintroduce the historical one-slot ABI for a
    /// concrete multi-slot value, so missing specializations are fatal.
    fn require_monomorphized_name(&mut self, fn_name: &str, type_args: &[Type]) -> Option<String> {
        let specialization = self.resolve_monomorphized_name(fn_name, type_args);
        if let Some(name) = specialization.as_ref()
            && self.fn_index.contains_key(name)
        {
            return specialization;
        }

        if self.codegen_error.is_none() {
            let args = type_args
                .iter()
                .map(|arg| self.resolve_type(&arg.node).to_string())
                .collect::<Vec<_>>()
                .join(", ");
            self.codegen_error = Some(format!(
                "internal codegen error: required specialization `{fn_name}<{args}>` is missing from the function table (in `{}`)",
                self.chunk.name
            ));
        }
        None
    }

    fn layout_intrinsic_call_value(&mut self, fn_name: &str, type_args: &[Type]) -> Option<usize> {
        let intrinsic = *self.layout_intrinsics.get(fn_name)?;
        if type_args.len() != 1 {
            self.codegen_error.get_or_insert_with(|| {
                format!("layout intrinsic `{intrinsic}` requires exactly one type argument")
            });
            return Some(0);
        }
        let resolved = self.resolve_type(&type_args[0].node);
        if self.has_unresolved_layout_param(&resolved) {
            let function = self.chunk.name.clone();
            self.codegen_error.get_or_insert_with(|| {
                if let TypeKind::Named { name, .. } = &resolved
                    && self.type_subst.get(name).is_some_and(|bound| binds_same_named(name, bound))
                {
                    // Known limitation: generic parameters are identified by
                    // name, so a type named like the parameter is ambiguous.
                    return format!(
                        "type `{name}` has the same name as a generic parameter of `{function}`; rename the type"
                    );
                }
                format!(
                    "layout intrinsic `{intrinsic}` requires a concrete type argument, got `{resolved}` (in `{function}`)"
                )
            });
            return Some(0);
        }
        let layout = crate::runtime_layout::runtime_value_layout(&resolved);
        let value = match intrinsic {
            "quazi.size_of" => layout.byte_size(),
            "quazi.align_of" => layout.align(),
            _ => unreachable!(),
        };
        value.or_else(|| {
            self.codegen_error.get_or_insert_with(|| {
                format!("layout intrinsic `{intrinsic}` cannot represent type `{resolved}`")
            });
            Some(0)
        })
    }

    fn has_unresolved_layout_param(&self, ty: &TypeKind) -> bool {
        match ty {
            TypeKind::Named { name, type_args } => {
                (type_args.is_empty() && self.type_subst.contains_key(name))
                    || type_args
                        .iter()
                        .any(|arg| self.has_unresolved_layout_param(&arg.node))
            }
            TypeKind::Ref { inner }
            | TypeKind::MutRef { inner }
            | TypeKind::RawPtr { inner, .. }
            | TypeKind::FlexibleArray { elem_ty: inner }
            | TypeKind::Slice { elem_ty: inner } => self.has_unresolved_layout_param(&inner.node),
            TypeKind::Array { elem_ty, .. } => self.has_unresolved_layout_param(&elem_ty.node),
            TypeKind::Fn { params, return_ty } | TypeKind::CFn { params, return_ty } => {
                params
                    .iter()
                    .any(|param| self.has_unresolved_layout_param(&param.node))
                    || self.has_unresolved_layout_param(&return_ty.node)
            }
            _ => false,
        }
    }

    fn emit_usize_constant(&mut self, dst: u8, value: usize) {
        if value <= u16::MAX as usize {
            self.chunk.emit(ri16(Opcode::MovI, dst, value as u16));
        } else if let Ok(value) = i64::try_from(value) {
            let idx = self.chunk.add_constant(ConstPoolEntry::Int(value));
            self.chunk.emit(ri16(Opcode::MovConst, dst, idx));
        } else {
            self.codegen_error.get_or_insert_with(|| {
                "layout intrinsic value does not fit in a QZI integer".to_string()
            });
            self.chunk.emit(ri16(Opcode::MovI, dst, 0));
        }
    }

    fn enum_ctor_tag(&mut self, name: &str, result_ty: Option<TypeKind>) -> Option<usize> {
        if let Some(TypeKind::Named { name: target, .. }) = result_ty
            && let Some(variants) = self.enum_defs.get(&target)
        {
            return variants.get(name).copied();
        }
        let tags: std::collections::BTreeSet<_> = self
            .enum_defs
            .values()
            .filter_map(|variants| variants.get(name).copied())
            .collect();
        if tags.len() > 1 {
            self.codegen_error.get_or_insert_with(|| {
                format!("ambiguous enum constructor `{name}`; qualify the enum namespace")
            });
            None
        } else {
            tags.first().copied()
        }
    }

    fn field_offset_by_name(&mut self, struct_name: &str, field_name: &str) -> u16 {
        if let Some(offsets) = self.struct_field_offsets.get(struct_name) {
            for (fname, offset) in offsets {
                if fname == field_name {
                    return u16::try_from(*offset).unwrap_or_else(|_| {
                        self.codegen_error.get_or_insert_with(|| {
                            format!(
                                "field `{struct_name}.{field_name}` has byte offset {offset}, exceeding the QZI limit of {}",
                                u16::MAX
                            )
                        });
                        0
                    });
                }
            }
        }
        0
    }

    /// Field byte offsets of struct `name` instantiated with `type_args`. A
    /// generic struct's fields take their substituted slot counts (a `str`
    /// field is two words); concrete structs use the declaration's table.
    fn struct_offsets_for(&self, name: &str, type_args: &[Type]) -> Vec<(String, usize)> {
        if let Some(offsets) = self.instance_field_offsets(name, type_args) {
            return offsets.0;
        }
        self.struct_field_offsets.get(name).cloned().unwrap_or_default()
    }

    /// Byte size of struct `name` instantiated with `type_args`.
    fn struct_size_for(&self, name: &str, type_args: &[Type]) -> Option<usize> {
        if let Some((_, size)) = self.instance_field_offsets(name, type_args) {
            return Some(size);
        }
        self.struct_sizes.get(name).copied()
    }

    fn instance_field_offsets(&self, name: &str, type_args: &[Type]) -> Option<(Vec<(String, usize)>, usize)> {
        if type_args.is_empty() || self.repr_c_structs.contains(name) {
            return None;
        }
        let params = self.struct_generic_params.get(name)?;
        if params.len() != type_args.len()
            || type_args.iter().any(|argument| self.mentions_unresolved_param(&argument.node))
        {
            return None;
        }
        let substitution: HashMap<String, TypeKind> = params
            .iter()
            .cloned()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        let mut offset = 0usize;
        let mut offsets = Vec::new();
        for (field, field_ty) in self.struct_defs.get(name)? {
            let resolved = self.resolve_type(&crate::semantic::typecheck::substitute_type_kind(
                field_ty,
                &substitution,
            ));
            offsets.push((field.clone(), offset));
            offset += crate::runtime_layout::runtime_value_layout(&resolved)
                .slot_count()
                .unwrap_or(1)
                .max(1)
                * 8;
        }
        Some((offsets, offset))
    }

    fn ffi_field_access_by_name(
        &self,
        struct_name: &str,
        field_name: &str,
    ) -> (MemWidth, bool, bool) {
        if !self.repr_c_structs.contains(struct_name) {
            return (MemWidth::Qword, false, false);
        }
        let Some((_, ty)) = self
            .struct_defs
            .get(struct_name)
            .and_then(|fields| fields.iter().find(|(name, _)| name == field_name))
        else {
            return (MemWidth::Qword, false, false);
        };
        let resolved = self.resolve_type(ty);
        match resolved {
            TypeKind::Int8 => (MemWidth::Byte, true, false),
            TypeKind::Uint8 | TypeKind::Bool => (MemWidth::Byte, false, false),
            TypeKind::Int16 => (MemWidth::Word, true, false),
            TypeKind::Uint16 => (MemWidth::Word, false, false),
            TypeKind::Int32 => (MemWidth::Dword, true, false),
            TypeKind::Uint32 => (MemWidth::Dword, false, false),
            TypeKind::Float32 => (MemWidth::Dword, false, true),
            _ => (MemWidth::Qword, false, false),
        }
    }

    fn ffi_field_access(&self, object: &Expr, field_name: &str) -> (MemWidth, bool, bool) {
        let key = (object.span.start, object.span.end);
        if let Some(TypeKind::Named { name, .. }) = self.aggregate_type_of_span(key) {
            self.ffi_field_access_by_name(&name, field_name)
        } else {
            (MemWidth::Qword, false, false)
        }
    }

    fn bit_field_layout_by_name(
        &self,
        aggregate_name: &str,
        field_name: &str,
    ) -> Option<crate::semantic::BitFieldLayout> {
        self.bit_field_layouts
            .get(aggregate_name)
            .and_then(|fields| fields.get(field_name))
            .copied()
    }

    fn bit_field_layout(
        &self,
        object: &Expr,
        field_name: &str,
    ) -> Option<crate::semantic::BitFieldLayout> {
        let key = (object.span.start, object.span.end);
        let TypeKind::Named { name, .. } = self.aggregate_type_of_span(key)? else {
            return None;
        };
        self.bit_field_layout_by_name(&name, field_name)
    }

    fn emit_u64_constant(&mut self, value: u64) -> u8 {
        let reg = self.alloc_reg();
        if value <= u16::MAX as u64 {
            self.chunk.emit(ri16(Opcode::MovI, reg, value as u16));
        } else {
            let index = self.chunk.add_constant(ConstPoolEntry::Int(value as i64));
            self.chunk.emit(ri16(Opcode::MovConst, reg, index));
        }
        reg
    }

    fn qzi_u16(&mut self, value: usize, description: &str) -> u16 {
        match u16::try_from(value) {
            Ok(value) => value,
            Err(_) => {
                if self.codegen_error.is_none() {
                    self.codegen_error = Some(format!(
                        "{description} {value} exceeds the QZI u16 encoding limit"
                    ));
                }
                0
            }
        }
    }

    fn qzi_u16_from_u64(&mut self, value: u64, description: &str) -> u16 {
        match u16::try_from(value) {
            Ok(value) => value,
            Err(_) => {
                if self.codegen_error.is_none() {
                    self.codegen_error = Some(format!(
                        "{description} {value} exceeds the QZI u16 encoding limit"
                    ));
                }
                0
            }
        }
    }

    fn qzi_u8(&mut self, value: usize, description: &str) -> u8 {
        match u8::try_from(value) {
            Ok(value) => value,
            Err(_) => {
                if self.codegen_error.is_none() {
                    self.codegen_error = Some(format!(
                        "{description} {value} exceeds the QZI u8 encoding limit"
                    ));
                }
                0
            }
        }
    }

    fn bit_storage_width(bytes: u8) -> MemWidth {
        match bytes {
            1 => MemWidth::Byte,
            2 => MemWidth::Word,
            4 => MemWidth::Dword,
            _ => MemWidth::Qword,
        }
    }

    fn emit_bit_field_load(&mut self, object: u8, layout: crate::semantic::BitFieldLayout) -> u8 {
        let mut value = self.alloc_reg();
        self.chunk.emit(field_load_typed(
            value,
            object,
            u16::try_from(layout.byte_offset).unwrap_or_else(|_| {
                self.codegen_error.get_or_insert_with(|| {
                    format!(
                        "bit-field byte offset {} exceeds the QZI limit",
                        layout.byte_offset
                    )
                });
                0
            }),
            Self::bit_storage_width(layout.storage_bytes),
            false,
            false,
        ));
        if layout.bit_offset != 0 {
            let shift = self.emit_u64_constant(layout.bit_offset as u64);
            let shifted = self.alloc_reg();
            self.chunk.emit(rrr(Opcode::Shr, shifted, value, shift));
            value = shifted;
        }
        let storage_bits = u32::from(layout.storage_bytes) * 8;
        if u32::from(layout.bit_width) < storage_bits {
            let mask = (1u64 << layout.bit_width) - 1;
            let mask_reg = self.emit_u64_constant(mask);
            let masked = self.alloc_reg();
            self.chunk.emit(rrr(Opcode::And, masked, value, mask_reg));
            value = masked;
            if layout.signed {
                let amount = 64 - u64::from(layout.bit_width);
                let shift = self.emit_u64_constant(amount);
                let extended = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Shl, extended, value, shift));
                self.chunk.emit(rrr(Opcode::Sar, extended, extended, shift));
                value = extended;
            }
        }
        value
    }

    fn emit_bit_field_store(
        &mut self,
        object: u8,
        source: u8,
        layout: crate::semantic::BitFieldLayout,
    ) {
        let storage_bits = u32::from(layout.storage_bytes) * 8;
        let value_mask = if u32::from(layout.bit_width) == storage_bits {
            u64::MAX
        } else {
            (1u64 << layout.bit_width) - 1
        };
        let positioned_mask = value_mask << layout.bit_offset;
        let old = self.alloc_reg();
        self.chunk.emit(field_load_typed(
            old,
            object,
            u16::try_from(layout.byte_offset).unwrap_or_else(|_| {
                self.codegen_error.get_or_insert_with(|| {
                    format!(
                        "bit-field byte offset {} exceeds the QZI limit",
                        layout.byte_offset
                    )
                });
                0
            }),
            Self::bit_storage_width(layout.storage_bytes),
            false,
            false,
        ));
        let clear_mask = self.emit_u64_constant(!positioned_mask);
        let cleared = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::And, cleared, old, clear_mask));
        let value_mask_reg = self.emit_u64_constant(value_mask);
        let mut positioned = self.alloc_reg();
        self.chunk
            .emit(rrr(Opcode::And, positioned, source, value_mask_reg));
        if layout.bit_offset != 0 {
            let shift = self.emit_u64_constant(layout.bit_offset as u64);
            let shifted = self.alloc_reg();
            self.chunk
                .emit(rrr(Opcode::Shl, shifted, positioned, shift));
            positioned = shifted;
        }
        let merged = self.alloc_reg();
        self.chunk
            .emit(rrr(Opcode::Or, merged, cleared, positioned));
        self.chunk.emit(field_store_typed(
            merged,
            object,
            u16::try_from(layout.byte_offset).unwrap_or_else(|_| {
                self.codegen_error.get_or_insert_with(|| {
                    format!(
                        "bit-field byte offset {} exceeds the QZI limit",
                        layout.byte_offset
                    )
                });
                0
            }),
            Self::bit_storage_width(layout.storage_bytes),
            false,
        ));
    }

    /// Scan the body of an `ExprKind::Closure` for identifiers that reference
    /// outer-scope local variables. Returns the deduplicated list of capture names.
    fn capture_ident_names(&self, body: &Expr, closure_params: &[String]) -> Vec<String> {
        let mut names = Vec::new();
        collect_idents(body, &mut names);
        names.sort();
        names.dedup();
        names.retain(|n| self.regs.contains_key(n) && !closure_params.contains(n));
        names
    }

    fn field_offset(&mut self, object: &Expr, field_name: &str) -> u16 {
        let key = (object.span.start, object.span.end);
        if let Some(TypeKind::Named {
            name: struct_name,
            type_args,
        }) = self.aggregate_type_of_span(key)
        {
            let offsets = self.struct_offsets_for(&struct_name, &type_args);
            for (fname, offset) in &offsets {
                if fname == field_name {
                    return u16::try_from(*offset).unwrap_or_else(|_| {
                        self.codegen_error.get_or_insert_with(|| {
                            format!(
                                "field `{struct_name}.{field_name}` has byte offset {offset}, exceeding the QZI limit of {}",
                                u16::MAX
                            )
                        });
                        0
                    });
                }
            }
        }
        0
    }

    /// Compute the address of an lvalue once so it can be loaded and stored
    /// without re-evaluating side-effect-free base/index expressions.
    fn compute_lvalue_addr(&mut self, target: &Expr) -> LvalueAddr {
        // Strip grouping parentheses so e.g. `(arr[0]) += 1` and `(*p)++` work.
        let mut target = target;
        while let ExprKind::Group(inner) = &target.node {
            target = inner;
        }
        match &target.node {
            ExprKind::Ident(name) => {
                if let Some(addr) = self.foreign_global_lvalue(target.span) {
                    addr
                } else {
                    LvalueAddr::Ident { name: name.clone() }
                }
            }
            ExprKind::Unary {
                op: UnaryOpKind::Deref,
                expr: ptr_expr,
            } => {
                let ptr = self.compile_value(ptr_expr);
                let reference_slots = self.reference_pointee_slots(self.type_of_expr(ptr_expr).as_ref());
                if reference_slots > 1 {
                    return LvalueAddr::ReferenceBlock {
                        reference: ptr,
                        slots: reference_slots,
                    };
                }
                if self.raw_pointee_is_zero_sized(self.type_of_expr(ptr_expr).as_ref()) {
                    return LvalueAddr::FieldBlock {
                        obj: ptr,
                        offset: 0,
                        slots: 0,
                    };
                }
                let slots = self.raw_pointee_slots(self.type_of_expr(ptr_expr).as_ref());
                if slots > 1 {
                    return LvalueAddr::FieldBlock {
                        obj: ptr,
                        offset: 0,
                        slots,
                    };
                }
                let (width, signed, float32) = self.raw_pointee_access(ptr_expr);
                LvalueAddr::Deref {
                    ptr,
                    width,
                    signed,
                    float32,
                }
            }
            ExprKind::Field {
                object,
                name: field_name,
            } => {
                let obj = self.compile_aggregate_object(object);
                let obj = self.snapshot_slots(obj, 1);
                if let Some(layout) = self.bit_field_layout(object, field_name) {
                    LvalueAddr::BitField { obj, layout }
                } else if let Some(slots) = self
                    .known_value_slot_count(target)
                    .filter(|slots| *slots > 1)
                {
                    let byte_offset = self.field_offset(object, field_name);
                    LvalueAddr::FieldBlock {
                        obj,
                        offset: byte_offset,
                        slots,
                    }
                } else {
                    let byte_offset = self.field_offset(object, field_name);
                    let (width, signed, float32) = self.ffi_field_access(object, field_name);
                    LvalueAddr::Field {
                        obj,
                        offset: byte_offset,
                        width,
                        signed,
                        float32,
                    }
                }
            }
            ExprKind::Index { object, indices } => {
                let obj_ty = self.receiver_value_type(object);
                let index = indices.first().expect("index must have at least one index");

                if let Some(address) = self.referenced_fixed_array_element(target) {
                    return address;
                }

                if let Some(TypeKind::FlexibleArray { elem_ty }) = &obj_ty {
                    let base = self.compile_value(object);
                    let idx = self.compile_value(index);
                    let (width, signed, elem_size, float32) = self.c_memory_access(&elem_ty.node);
                    let ptr = self.emit_indexed_c_address(base, idx, elem_size);
                    LvalueAddr::Deref {
                        ptr,
                        width,
                        signed,
                        float32,
                    }
                } else if matches!(&obj_ty, Some(TypeKind::Named { name, .. }) if name == "Array") {
                    let type_kinds: Vec<TypeKind> =
                        if let Some(TypeKind::Named { type_args, .. }) = &obj_ty {
                            type_args.iter().map(|t| t.node.clone()).collect()
                        } else {
                            vec![]
                        };
                    let (set_target, index_target) = if type_kinds.is_empty() {
                        ("Array.set".to_string(), "Array.index".to_string())
                    } else {
                        let set_mangled = crate::semantic::typecheck::mangle_monomorphized(
                            "Array.set",
                            &type_kinds,
                        );
                        let index_mangled = crate::semantic::typecheck::mangle_monomorphized(
                            "Array.index",
                            &type_kinds,
                        );
                        let set_target = if self.fn_index.contains_key(&set_mangled) {
                            set_mangled
                        } else {
                            "Array.set".to_string()
                        };
                        let index_target = if self.fn_index.contains_key(&index_mangled) {
                            index_mangled
                        } else {
                            "Array.index".to_string()
                        };
                        (set_target, index_target)
                    };
                    let obj = self.compile_expr(object);
                    let obj =
                        self.prepare_method_receiver(obj, self.type_of_expr(object), &set_target);
                    let idx = self.compile_value(index);
                    LvalueAddr::IndexArray {
                        obj,
                        idx,
                        index_target,
                        set_target,
                    }
                } else if matches!(obj_ty, Some(TypeKind::Slice { .. })) {
                    let ptr = self.compile_value(object);
                    let ptr = self.load_reference_value(ptr, self.type_of_expr(object));
                    let idx = self.compile_value(index);
                    let length = ptr + 1;
                    self.emit_bounds_guard(idx, length, index.span);
                    LvalueAddr::IndexSlice { ptr, idx }
                } else if let Some(address) = self.inline_array_field_element(object, index) {
                    address
                } else if let Some(TypeKind::Array { elem_ty, .. }) = &obj_ty
                    && let Some((base, flat, total)) = self.nested_fixed_array_place(target)
                {
                    let element = self.resolve_type(&elem_ty.node);
                    let element_slots = crate::runtime_layout::runtime_value_layout(&element)
                        .slot_count()
                        .unwrap_or(1);
                    // A multi-slot leaf with nothing to destroy (`[[str; 2]; 2]`)
                    // is written slot by slot; a whole row is not.
                    let slots = if element_slots > 1
                        && element_slots <= u8::MAX as usize
                        && !matches!(element, TypeKind::Array { .. })
                        && self.drop_action_for_type(&element).is_none()
                    {
                        element_slots as u8
                    } else {
                        if element_slots > 1 {
                            self.codegen_error.get_or_insert_with(|| {
                                "assigning a whole nested fixed-array row is not supported yet; assign its elements".to_string()
                            });
                        }
                        1
                    };
                    let block_length = self.fixed_array_block_length(total as u64);
                    match flat {
                        FlatIndex::Literal(n) => LvalueAddr::IndexFixed {
                            base,
                            idx: 0,
                            literal: Some(n),
                            block_length,
                            slots,
                        },
                        FlatIndex::Register(idx) => LvalueAddr::IndexFixed {
                            base,
                            idx,
                            literal: None,
                            block_length,
                            slots,
                        },
                    }
                } else if let Some(TypeKind::Array { elem_ty, .. }) = &obj_ty
                    && let element = self.resolve_type(&elem_ty.node)
                    && let Some(slots) = crate::runtime_layout::runtime_value_layout(&element)
                        .slot_count()
                        .filter(|slots| *slots > 1 && *slots <= u8::MAX as usize)
                    && !matches!(element, TypeKind::Array { .. })
                    && self.drop_action_for_type(&element).is_none()
                    && let Some((base, flat, total)) = self.fixed_array_place(target)
                {
                    // An element of several slots with nothing to destroy
                    // (`a[0] = t.as_str()` of a `[str; 2]`, plan C20m): every
                    // slot is written.
                    let block_length = self.fixed_array_block_length(total as u64);
                    let (idx, literal) = match flat {
                        FlatIndex::Literal(n) => (0, Some(n)),
                        FlatIndex::Register(idx) => (idx, None),
                    };
                    LvalueAddr::IndexFixed { base, idx, literal, block_length, slots: slots as u8 }
                } else {
                    // A fixed array reached through a field or element
                    // (`w.m[0][0]`, `v[0][1]` of an `Array`) compiles to a
                    // copy here: the write was lost (review of plan C20m).
                    if !self.is_register_fixed_array_local(object) {
                        self.codegen_error.get_or_insert_with(|| {
                            "assigning an element of a fixed array that is not a local variable is not supported yet; copy the array into a local, assign, and store it back".to_string()
                        });
                    }
                    // A whole row of a nested fixed array (`a[1] = [6, 7]`)
                    // spans several slots; this address names one (it wrote
                    // the row's first value into the wrong element).
                    if let Some(TypeKind::Array { elem_ty, .. }) = &obj_ty
                        && crate::runtime_layout::runtime_value_layout(&self.resolve_type(&elem_ty.node))
                            .slot_count()
                            .unwrap_or(1)
                            > 1
                    {
                        self.codegen_error.get_or_insert_with(|| {
                            "assigning a whole nested fixed-array row is not supported yet; assign its elements".to_string()
                        });
                    }
                    let array_length = match &obj_ty {
                        Some(TypeKind::Array { len, .. }) => Some(*len),
                        _ => None,
                    };
                    let block_length = array_length
                        .map(|length| self.fixed_array_block_length(length))
                        .unwrap_or(0);
                    let base = self.compile_expr(object);
                    if let ExprKind::Literal(Literal::Int(n)) = &index.node
                        && *n <= u8::MAX as u64
                    {
                        LvalueAddr::IndexFixed {
                            base,
                            idx: 0,
                            literal: Some(*n),
                            block_length,
                            slots: 1,
                        }
                    } else {
                        let idx = self.compile_value(index);
                        if let Some(length) = array_length {
                            let length_reg = self.emit_length_constant(length);
                            self.emit_bounds_guard(idx, length_reg, index.span);
                        }
                        LvalueAddr::IndexFixed {
                            base,
                            idx,
                            literal: None,
                            block_length,
                            slots: 1,
                        }
                    }
                }
            }
            _ => LvalueAddr::Ident {
                name: String::new(),
            },
        }
    }

    /// Load the current value from an lvalue address.
    fn load_lvalue(&mut self, addr: &LvalueAddr) -> u8 {
        match addr {
            LvalueAddr::Ident { name, .. } => self.reg_of(name),
            LvalueAddr::ReferenceBlock { reference, slots } => {
                self.emit_reference_block_load(*reference, *slots)
            }
            LvalueAddr::FieldBlock { obj, offset, slots } => {
                let dst = self.reserve_reg_block((*slots).max(1));
                if *slots == 0 {
                    // A zero-sized pointee reads nothing (plan C20ea).
                    self.chunk.emit(ri16(Opcode::MovI, dst, 0));
                }
                for slot in 0..*slots {
                    self.chunk
                        .emit(field_load(dst + slot as u8, *obj, *offset + 8 * slot as u16));
                }
                dst
            }
            LvalueAddr::Deref {
                ptr,
                width,
                signed,
                float32,
            } => self.emit_c_load(*ptr, *width, *signed, *float32),
            LvalueAddr::ForeignGlobal {
                ptr,
                width,
                signed,
                float32,
            } => self.emit_c_load(*ptr, *width, *signed, *float32),
            LvalueAddr::Field {
                obj,
                offset,
                width,
                signed,
                float32,
            } => {
                let dst = self.alloc_reg();
                self.chunk.emit(field_load_typed(
                    dst, *obj, *offset, *width, *signed, *float32,
                ));
                dst
            }
            LvalueAddr::BitField { obj, layout } => self.emit_bit_field_load(*obj, *layout),
            LvalueAddr::IndexArray {
                obj,
                idx,
                index_target,
                ..
            } => {
                let dst = self.alloc_result_block(index_target);
                self.emit_call_by_name(index_target, &[*obj, *idx], dst);
                dst
            }
            LvalueAddr::IndexSlice { ptr, idx } => {
                let eight = self.alloc_reg();
                self.chunk.emit(ri16(Opcode::MovI, eight, 8));
                let offset = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Mul, offset, *idx, eight));
                let addr_reg = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Sub, addr_reg, *ptr, offset));
                let dst = self.alloc_reg();
                self.chunk.emit(mem_load(addr_reg, dst, 0));
                dst
            }
            LvalueAddr::IndexFixed {
                base,
                idx,
                literal,
                block_length,
                slots,
            } => {
                if let Some(n) = literal {
                    return *base + *n as u8;
                }
                let ptr = self.alloc_reg();
                self.chunk.emit(mem_lea_block(*base, ptr, 0, *block_length));
                let eight = self.alloc_reg();
                self.chunk.emit(ri16(Opcode::MovI, eight, 8));
                let offset = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Mul, offset, *idx, eight));
                self.chunk.emit(rrr(Opcode::Sub, ptr, ptr, offset));
                let dst = self.reserve_reg_block(usize::from(*slots));
                for slot in 0..*slots {
                    self.chunk.emit(mem_load(ptr, dst + slot, -(i16::from(slot) * 8)));
                }
                dst
            }
        }
    }

    /// Register slots of one element of a fixed array or slice type.
    fn sequence_element_slots(&self, ty: Option<&TypeKind>) -> usize {
        match ty {
            Some(TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty }) => {
                let element = self.resolve_type(&elem_ty.node);
                // An erased `...values: Display` element is the value's text.
                if matches!(&element, TypeKind::Named { name, .. } if name == "Display") {
                    return self.str_slots();
                }
                crate::runtime_layout::runtime_value_layout(&element)
                    .slot_count()
                    .unwrap_or(1)
                    .max(1)
            }
            _ => 1,
        }
    }

    /// Load element `index` of a register-block sequence whose slot 0 is at
    /// `base_addr` (slots descend in memory) into `dst..dst + slots`.
    fn emit_block_element_load(&mut self, base_addr: u8, index: u8, slots: usize, dst: u8) {
        let stride = self.alloc_reg();
        self.chunk
            .emit(ri16(Opcode::MovI, stride, (8 * slots).min(u16::MAX as usize) as u16));
        let offset = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mul, offset, index, stride));
        let address = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Sub, address, base_addr, offset));
        for slot in 0..slots {
            let displacement = -((slot * 8).min(i16::MAX as usize) as i16);
            self.chunk.emit(mem_load(address, dst + slot as u8, displacement));
        }
    }

    /// `a[i][j]...` where `a` is a fixed array of fixed arrays: the root
    /// register block, the flat slot index of the element (bounds-checked at
    /// every level) and the root's total slot count. `None` when the chain
    /// has a single level (the ordinary path handles it).
    fn nested_fixed_array_place(&mut self, expr: &Expr) -> Option<(u8, FlatIndex, usize)> {
        let ExprKind::Index { object, .. } = &expr.node else {
            return None;
        };
        let ExprKind::Index { .. } = &object.node else {
            return None;
        };
        self.fixed_array_place(expr)
    }

    /// A local (or by-value parameter) whose fixed-array value lives in its
    /// own registers.
    fn is_register_fixed_array_local(&self, object: &Expr) -> bool {
        let ExprKind::Ident(name) = &strip_codegen_groups(object).node else {
            return false;
        };
        self.regs.contains_key(name.as_str())
            && matches!(self.type_of_expr(object).map(|ty| self.resolve_type(&ty)), Some(TypeKind::Array { .. }))
    }

    fn fixed_array_place(&mut self, expr: &Expr) -> Option<(u8, FlatIndex, usize)> {
        let ExprKind::Index { object, indices } = &expr.node else {
            return None;
        };
        let index = indices.first()?;
        let Some(TypeKind::Array { len, elem_ty }) = self.receiver_value_type(object) else {
            return None;
        };
        let element = self.resolve_type(&elem_ty.node);
        let element_slots = crate::runtime_layout::runtime_value_layout(&element)
            .slot_count()?
            .max(1);
        let (base, parent, total) = match self.fixed_array_place(object) {
            Some(place) => place,
            None => {
                // Only a fixed array held in a local's registers is
                // addressed in place: anything else (`w.m`, `v[0]` of an
                // `Array`) compiles to a copy, and a write to it was lost.
                if !self.is_register_fixed_array_local(object) {
                    return None;
                }
                let total = usize::try_from(len).ok()?.checked_mul(element_slots)?;
                (self.compile_expr(object), FlatIndex::Literal(0), total)
            }
        };
        let step = match &index.node {
            ExprKind::Literal(Literal::Int(n)) if *n < len => {
                FlatIndex::Literal(n.checked_mul(element_slots as u64)?)
            }
            _ => {
                let idx = self.compile_value(index);
                let length_reg = self.emit_length_constant(len);
                self.emit_bounds_guard(idx, length_reg, index.span);
                let scaled = self.alloc_reg();
                let slots = self.alloc_reg();
                self.chunk.emit(ri16(Opcode::MovI, slots, element_slots as u16));
                self.chunk.emit(rrr(Opcode::Mul, scaled, idx, slots));
                FlatIndex::Register(scaled)
            }
        };
        let flat = match (parent, step) {
            (FlatIndex::Literal(a), FlatIndex::Literal(b)) => FlatIndex::Literal(a.checked_add(b)?),
            (FlatIndex::Literal(a), FlatIndex::Register(r))
            | (FlatIndex::Register(r), FlatIndex::Literal(a)) => {
                let sum = self.alloc_reg();
                let constant = self.alloc_reg();
                self.chunk.emit(ri16(Opcode::MovI, constant, u16::try_from(a).ok()?));
                self.chunk.emit(rrr(Opcode::Add, sum, r, constant));
                FlatIndex::Register(sum)
            }
            (FlatIndex::Register(a), FlatIndex::Register(b)) => {
                let sum = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Add, sum, a, b));
                FlatIndex::Register(sum)
            }
        };
        Some((base, flat, total))
    }

    /// `s.array[i]` where `array` is a fixed array stored inline in a plain
    /// struct: the element's memory address (bounds-checked), so writes reach
    /// the struct rather than a register copy.
    fn inline_array_field_element(&mut self, object: &Expr, index: &Expr) -> Option<LvalueAddr> {
        let mut field = object;
        while let ExprKind::Group(inner) = &field.node {
            field = inner;
        }
        let ExprKind::Field { object: owner, name } = &field.node else {
            return None;
        };
        let Some(TypeKind::Array { len, elem_ty }) = self.receiver_value_type(field) else {
            return None;
        };
        let element = self.resolve_type(&elem_ty.node);
        let element_slots = crate::runtime_layout::runtime_value_layout(&element).slot_count()?;
        if element_slots != 1 || self.bit_field_layout(owner, name).is_some() {
            if element_slots > 1 {
                self.codegen_error.get_or_insert_with(|| {
                    "writing an element of a nested fixed array stored in a struct field is not supported yet".to_string()
                });
            }
            return None;
        }
        let obj = self.compile_aggregate_object(owner);
        let obj = self.snapshot_slots(obj, 1);
        let byte_offset = self.field_offset(owner, name);
        let idx = self.compile_value(index);
        let length = self.emit_length_constant(len);
        self.emit_bounds_guard(idx, length, index.span);
        let eight = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, eight, 8));
        let scaled = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mul, scaled, idx, eight));
        let base_offset = self.emit_u64_constant(byte_offset as u64);
        let ptr = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Add, ptr, obj, base_offset));
        self.chunk.emit(rrr(Opcode::Add, ptr, ptr, scaled));
        Some(LvalueAddr::Deref {
            ptr,
            width: MemWidth::Qword,
            signed: false,
            float32: false,
        })
    }

    /// Store `src` into an lvalue address.
    fn store_lvalue(&mut self, addr: &LvalueAddr, src: u8) {
        match addr {
            LvalueAddr::ReferenceBlock { reference, slots } => {
                let (address, stride) = self.fixed_array_reference_layout(*reference);
                for slot in 0..*slots {
                    self.chunk.emit(mem_store(address, src + slot as u8, 0));
                    if slot + 1 < *slots {
                        self.chunk.emit(rrr(Opcode::Add, address, address, stride));
                    }
                }
            }
            LvalueAddr::FieldBlock { obj, offset, slots } => {
                for slot in 0..*slots {
                    self.chunk
                        .emit(field_store(src + slot as u8, *obj, *offset + 8 * slot as u16));
                }
            }
            LvalueAddr::Ident { name, .. } => {
                self.drop_local_now(name);
                let dst = self.reg_of(name);
                if dst != src {
                    self.chunk.emit(rrr(Opcode::Mov, dst, src, 0));
                }
                self.reactivate_drop_local(name);
            }
            LvalueAddr::Deref {
                ptr,
                width,
                float32,
                ..
            } => self.emit_c_store(*ptr, src, *width, *float32),
            LvalueAddr::ForeignGlobal {
                ptr,
                width,
                float32,
                ..
            } => self.emit_c_store(*ptr, src, *width, *float32),
            LvalueAddr::Field {
                obj,
                offset,
                width,
                float32,
                ..
            } => {
                self.chunk
                    .emit(field_store_typed(src, *obj, *offset, *width, *float32));
            }
            LvalueAddr::BitField { obj, layout } => {
                self.emit_bit_field_store(*obj, src, *layout);
            }
            LvalueAddr::IndexArray {
                obj,
                idx,
                set_target,
                ..
            } => {
                let _dst = self.alloc_reg();
                self.emit_call_by_name(set_target, &[*obj, *idx, src], _dst);
            }
            LvalueAddr::IndexSlice { ptr, idx } => {
                let eight = self.alloc_reg();
                self.chunk.emit(ri16(Opcode::MovI, eight, 8));
                let offset = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Mul, offset, *idx, eight));
                let addr_reg = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Sub, addr_reg, *ptr, offset));
                self.chunk.emit(mem_store(addr_reg, src, 0));
            }
            LvalueAddr::IndexFixed {
                base,
                idx,
                literal,
                block_length,
                slots,
            } => {
                if let Some(n) = literal {
                    for slot in 0..*slots {
                        let elem_reg = *base + *n as u8 + slot;
                        self.chunk.emit(rrr(Opcode::Mov, elem_reg, src + slot, 0));
                    }
                } else {
                    let ptr = self.alloc_reg();
                    self.chunk.emit(mem_lea_block(*base, ptr, 0, *block_length));
                    let eight = self.alloc_reg();
                    self.chunk.emit(ri16(Opcode::MovI, eight, 8));
                    let offset = self.alloc_reg();
                    self.chunk.emit(rrr(Opcode::Mul, offset, *idx, eight));
                    self.chunk.emit(rrr(Opcode::Sub, ptr, ptr, offset));
                    for slot in 0..*slots {
                        self.chunk.emit(mem_store(ptr, src + slot, -(i16::from(slot) * 8)));
                    }
                }
            }
        }
    }

    fn alloc_reg(&mut self) -> u8 {
        if self.next_reg >= u8::MAX as u16 {
            self.codegen_error.get_or_insert_with(|| {
                format!(
                    "function `{}` needs more than 255 QZI register slots; split the function or reduce expression complexity",
                    self.chunk.name
                )
            });
            return 0;
        }
        let r = self.next_reg as u8;
        self.next_reg += 1;
        r
    }

    fn next_reg_slot(&mut self) -> u8 {
        if self.next_reg >= u8::MAX as u16 {
            let _ = self.alloc_reg();
            0
        } else {
            self.next_reg as u8
        }
    }

    /// A closure environment's capture layout: each captured binding's type
    /// (when known), slot count and byte offset. Multi-slot captures (`str`
    /// views, slices, wide values) occupy consecutive slots (D-038 item 1).
    fn closure_capture_layout(&self, captures: &[String]) -> Vec<(Option<TypeKind>, usize, u16)> {
        let mut offset = CLOSURE_CAPTURE_OFFSET;
        captures
            .iter()
            .map(|name| {
                let ty = self.local_types.get(name).cloned();
                // A variadic parameter is its data pointer plus `__len_<name>`.
                if self.regs.contains_key(&format!("__len_{name}")) {
                    let entry = (ty, 2, offset);
                    offset += 16;
                    return entry;
                }
                let slots = ty
                    .as_ref()
                    .map(|ty| self.resolve_type(ty))
                    .and_then(|ty| crate::runtime_layout::runtime_value_layout(&ty).slot_count())
                    .unwrap_or(1)
                    .max(1);
                let entry = (ty, slots, offset);
                offset += (slots * 8) as u16;
                entry
            })
            .collect()
    }

    fn reserve_reg_block(&mut self, count: usize) -> u8 {
        if count == 0 {
            return self.next_reg_slot();
        }
        let base = self.next_reg_slot();
        for _ in 0..count {
            let _ = self.alloc_reg();
        }
        // D-030: with a fat `str` every multi-slot value keeps its block
        // through register allocation (serialized with the QZI format bump).
        if count > 1 && self.str_slots() > 1 {
            self.chunk.reserved_blocks.push((base, count.min(u8::MAX as usize) as u8));
        }
        base
    }

    fn emit_block_copy(&mut self, dst_base: u8, src_base: u8, slots: usize) {
        if usize::from(dst_base)
            .checked_add(slots)
            .is_none_or(|end| end > usize::from(self.next_reg))
            || usize::from(src_base)
                .checked_add(slots)
                .is_none_or(|end| end > usize::from(self.next_reg))
        {
            let function = self.chunk.name.clone();
            self.codegen_error.get_or_insert_with(|| {
                format!("value copy exceeds its allocated QZI register block (in `{function}`)")
            });
            return;
        }
        for offset in 0..slots {
            self.chunk.emit(rrr(
                Opcode::Mov,
                dst_base + offset as u8,
                src_base + offset as u8,
                0,
            ));
        }
    }

    /// Freeze reads of addressable bindings before evaluating another operand.
    /// Produced temporaries already have independent storage. A bit snapshot is
    /// not another owner: existing pending-owner slots retain responsibility.
    fn snapshot_slots(&mut self, source: u8, slots: usize) -> u8 {
        if usize::from(source)
            .checked_add(slots)
            .is_none_or(|end| end > usize::from(self.next_reg))
        {
            let function = self.chunk.name.clone();
            self.codegen_error.get_or_insert_with(|| {
                format!("value snapshot exceeds its allocated QZI register block (in `{function}`)")
            });
            return source;
        }
        if slots == 0 {
            return source;
        }
        let aliases_binding = self.regs.iter().any(|(name, &base)| {
            let count = self
                .local_types
                .get(name)
                .map(|ty| self.resolve_type(ty))
                .and_then(|ty| crate::runtime_layout::runtime_value_layout(&ty).slot_count())
                .unwrap_or(1);
            usize::from(source) < usize::from(base).saturating_add(count)
                && usize::from(base) < usize::from(source).saturating_add(slots)
        });
        if !aliases_binding {
            return source;
        }
        let snapshot = self.reserve_reg_block(slots);
        self.emit_block_copy(snapshot, source, slots);
        for temp in &mut self.expression_temporaries {
            if temp.produced && temp.value_reg == Some(source) {
                temp.value_reg = Some(snapshot);
            }
        }
        snapshot
    }

    /// Physical shape of a checked expression, including the explicitly
    /// structural constructor paths which do not yet publish a result type.
    fn known_value_slot_count(&self, expr: &Expr) -> Option<usize> {
        if let Some(ty) = self.type_of_expr(expr) {
            // C flexible-array projections lower to tail addresses.
            if matches!(ty, TypeKind::FlexibleArray { .. }) {
                return Some(1);
            }
            if let Some(slots) = crate::runtime_layout::runtime_value_layout(&ty).slot_count() {
                return Some(slots);
            }
        }
        match &expr.node {
            ExprKind::Ident(name) => self
                .regs
                .get(name)
                .and_then(|reg| self.binding_slots.get(reg))
                .copied(),
            ExprKind::Literal(_) => Some(1),
            ExprKind::Group(inner) | ExprKind::Cast { expr: inner, .. } => {
                self.known_value_slot_count(inner)
            }
            ExprKind::MethodCall { object, method, .. }
            | ExprKind::Field {
                object,
                name: method,
            } if matches!(&object.node, ExprKind::Ident(name) if !self.regs.contains_key(name) && self.enum_defs.get(name).is_some_and(|variants| variants.contains_key(method))) => {
                Some(1)
            }
            ExprKind::Call { callee, .. } if matches!(&callee.node, ExprKind::Ident(name) if !self.regs.contains_key(name) && self.enum_defs.values().any(|variants| variants.contains_key(name))) => {
                Some(1)
            }
            // An array literal's elements side by side; `[]` has no slots
            // (its element type may be unresolved: plan C32).
            ExprKind::ArrayLit(elements) => elements
                .iter()
                .map(|element| self.known_value_slot_count(element))
                .try_fold(0usize, |total, slots| total.checked_add(slots?)),
            // Every currently supported index read emits one load or calls a
            // single-slot getter. Analysis rejects multi-slot element storage.
            ExprKind::Index { .. } => Some(1),
            // A match of assignment arms yields nothing (plan C20bi).
            ExprKind::Match { arms, .. } if arms.iter().any(|arm| crate::parser::ast::is_assignment_arm(&arm.expr)) => Some(0),
            ExprKind::Match { arms, .. } => {
                let mut widths = arms
                    .iter()
                    .map(|arm| self.known_value_slot_count(&arm.expr));
                let first = widths.next()??;
                widths.all(|width| width == Some(first)).then_some(first)
            }
            ExprKind::Assign { value, .. } => self.known_value_slot_count(value),
            _ => None,
        }
    }

    fn value_slot_count(&mut self, expr: &Expr) -> usize {
        if let Some(slots) = self.known_value_slot_count(expr) {
            return slots;
        }
        self.codegen_error.get_or_insert_with(|| {
            format!(
                "cannot resolve the value layout at {}:{}",
                expr.span.line, expr.span.col
            )
        });
        0
    }

    /// Evaluate a value, preserving its effective post-autoderef slot layout.
    /// Place evaluation and explicit address-of must continue to use storage.
    fn compile_value(&mut self, expr: &Expr) -> u8 {
        let value = self.compile_expr(expr);
        let slots = self.value_slot_count(expr);
        self.snapshot_slots(value, slots)
    }

    fn result_slot_count(&self) -> usize {
        self.fn_value_layouts
            .get(&self.chunk.name)
            .and_then(|layout| layout.result.layout.slot_count())
            .unwrap_or(1)
    }

    fn result_base_reg(&self) -> u8 {
        if self.result_slot_count() > 1 { 1 } else { 0 }
    }

    fn alloc_result_block(&mut self, callee_name: &str) -> u8 {
        let slots = self
            .fn_value_layouts
            .get(callee_name)
            .and_then(|layout| layout.result.layout.slot_count())
            // A zero-sized element load still writes its result register.
            .or_else(|| self.generic_storage_intrinsic_slots(callee_name).map(|slots| slots.max(1)))
            .unwrap_or(1);
        self.reserve_reg_block(slots)
    }

    /// Generic storage wrappers are source-level declarations for the two
    /// array opcodes. Their generic body has no concrete element layout, so a
    /// multi-slot call from an enclosing specialization must be lowered here.
    /// Scalar calls still use the shared wrapper chunks.
    fn generic_storage_intrinsic_slots(&self, name: &str) -> Option<usize> {
        if !matches!(
            name,
            "array.__ptr_load" | "array.__ptr_read" | "array.__ptr_store" | "box.__box_read" | "box.__box_write"
        ) {
            return None;
        }
        let ty = self
            .type_subst
            .get("T")
            .or_else(|| self.type_subst.values().next())?;
        let resolved = self.resolve_type(ty);
        let slots = crate::runtime_layout::runtime_value_layout(&resolved).slot_count()?;
        // A zero-sized element (`Array[void]`, plan C20ea) is specialized
        // too: the shared single-slot chunk would store and load a word in
        // storage that has none.
        (slots != 1).then_some(slots)
    }

    fn emit_specialized_storage_intrinsic(
        &mut self,
        name: &str,
        arg_bases: &[u8],
        dst: u8,
    ) -> bool {
        let Some(slots) = self.generic_storage_intrinsic_slots(name) else {
            return false;
        };
        let opcode = match name {
            "array.__ptr_store" | "box.__box_write" => Opcode::ArrayStore,
            "array.__ptr_load" | "array.__ptr_read" | "box.__box_read" => Opcode::ArrayLoad,
            _ => return false,
        };
        match opcode {
            // A zero-sized element has no storage to write or read.
            Opcode::ArrayStore if arg_bases.len() == 3 && slots == 0 => true,
            Opcode::ArrayLoad if arg_bases.len() == 2 && slots == 0 => {
                self.chunk.emit(ri16(Opcode::MovI, dst, 0));
                true
            }
            Opcode::ArrayStore if arg_bases.len() == 3 => {
                let mut store = rrr(Opcode::ArrayStore, arg_bases[2], arg_bases[0], arg_bases[1]);
                store.flags = slots as u8;
                self.chunk.emit(store);
                true
            }
            Opcode::ArrayLoad if arg_bases.len() == 2 => {
                let ptr = self.alloc_reg();
                self.chunk.emit(mem_lea_block(dst, ptr, 0, slots as u8));
                let mut load = rrr(Opcode::ArrayLoad, ptr, arg_bases[0], arg_bases[1]);
                load.flags = slots as u8;
                self.chunk.emit(load);
                true
            }
            _ => false,
        }
    }

    /// An explicit borrowed receiver has the same slot-reference ABI as an
    /// ordinary safe-reference parameter. Existing references pass through;
    /// owned values are borrowed from their address-stable register block.
    /// Shared str is the established representation-identical view exception.
    fn prepare_method_receiver(
        &mut self,
        receiver: u8,
        receiver_ty: Option<TypeKind>,
        declared_target: &str,
    ) -> u8 {
        self.prepare_method_receiver_at(receiver, receiver_ty, declared_target, None)
    }

    fn prepare_method_receiver_at(
        &mut self,
        receiver: u8,
        receiver_ty: Option<TypeKind>,
        declared_target: &str,
        place: Option<u8>,
    ) -> u8 {
        // A `str` receiver (also `&str`, which shares its representation) is
        // a whole `str` value, unless a `&self!` method takes the address of
        // its variable; other by-value receivers copy their slots.
        let exclusive = self
            .explicit_exclusive_receiver_methods
            .contains(declared_target.split('<').next().unwrap_or(declared_target));
        let slots = match receiver_ty.as_ref().map(|ty| self.resolve_type(ty)) {
            Some(ty) if is_string_view_type(&ty) && !exclusive => self.str_slots(),
            Some(ty @ (TypeKind::Array { .. } | TypeKind::Slice { .. })) => {
                crate::runtime_layout::runtime_value_layout(&ty).slot_count().unwrap_or(1).max(1)
            }
            _ => 1,
        };
        let prepared =
            self.prepare_method_receiver_storage(receiver, receiver_ty, declared_target, place);
        self.snapshot_slots(prepared, slots)
    }

    fn prepare_method_receiver_storage(
        &mut self,
        receiver: u8,
        receiver_ty: Option<TypeKind>,
        declared_target: &str,
        place: Option<u8>,
    ) -> u8 {
        let declared_target = declared_target.split('<').next().unwrap_or(declared_target);
        let shared = self
            .explicit_shared_receiver_methods
            .contains(declared_target);
        let exclusive = self
            .explicit_exclusive_receiver_methods
            .contains(declared_target);
        if !shared && !exclusive {
            return self.load_reference_value(receiver, receiver_ty);
        }
        // Every shared level of a `str` chain is the view itself, so a `&self`
        // method takes the chain's view (`x.n()` of `x: &&str`, plan C20gw).
        if shared
            && let Some(ty) = &receiver_ty
            && is_string_view_type(&self.resolve_type(ty))
        {
            return self.load_string_view_chain(receiver, ty);
        }
        // A specialization with `T = &W` borrows a `&T` receiver as `&&W`:
        // the levels beyond the method's own are loaded (plan C20es: `x.up()`
        // of `x: &T!` changed the pointer, `c[2]` of `c: &C` read it as `G`).
        let mut receiver = receiver;
        let mut receiver_ty = receiver_ty.map(|ty| self.resolve_type(&ty));
        while let Some(TypeKind::Ref { inner } | TypeKind::MutRef { inner }) = &receiver_ty {
            let referent = self.resolve_type(&inner.node);
            if !matches!(referent, TypeKind::Ref { .. } | TypeKind::MutRef { .. }) || is_string_view_type(&referent) {
                break;
            }
            let loaded = self.alloc_reg();
            self.chunk.emit(mem_load(receiver, loaded, 0));
            receiver = loaded;
            receiver_ty = Some(referent);
        }
        if matches!(
            receiver_ty,
            Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. })
        ) {
            return receiver;
        }
        if let Some(place) = place {
            return place;
        }
        let slots = receiver_ty
            .as_ref()
            .and_then(|ty| crate::runtime_layout::runtime_value_layout(ty).slot_count())
            .unwrap_or(1);
        let slots = self.qzi_u8(slots, "borrowed receiver slot count");
        let reference = self.alloc_reg();
        self.chunk
            .emit(mem_lea_block(receiver, reference, 0, slots));
        reference
    }

    /// Evaluate a projected receiver once, retaining its real slot address.
    /// C narrow fields and bitfields are values rather than VM reference slots;
    /// shared observations can borrow a temporary, while exclusive calls are
    /// rejected by analysis.
    fn compile_receiver_object(&mut self, object: &Expr) -> (u8, Option<u8>) {
        if let ExprKind::Group(inner) = &object.node {
            return self.compile_receiver_object(inner);
        }
        // A consuming receiver (`o.inner.eat()` with `eat(self: Inner)`)
        // moves the field out: `compile_expr` records that place-level move
        // in the owner's drop guard, so the owner no longer destroys it. The
        // slot address of the projected path is only for borrowing receivers.
        let consumed = self
            .pending_consumption
            .contains(&(object.span.start, object.span.end));
        if !consumed
            && self.exclusive_view_lend((object.span.start, object.span.end)).is_none()
            && let ExprKind::Field { object: base, name } = &object.node
            && let Some(TypeKind::Named {
                name: aggregate, ..
            }) = self.aggregate_type_of_span((base.span.start, base.span.end))
            && self
                .struct_defs
                .get(&aggregate)
                .is_some_and(|fields| fields.iter().any(|(field, _)| field == name))
        {
            let (width, _, float32) = self.ffi_field_access(base, name);
            if width == MemWidth::Qword
                && !float32
                && self.bit_field_layout(base, name).is_none()
                && !matches!(
                    self.type_of_expr(object),
                    Some(TypeKind::FlexibleArray { .. })
                )
            {
                let handle = self.compile_aggregate_object(base);
                let offset = self.field_offset(base, name);
                // A multi-slot field (a fat `str`) loads every word; its
                // place is a tagged ascending reference
                // (`fixed_array_reference_layout`).
                let slots = self.value_slot_count(object).max(1);
                let value = self.emit_inline_load(handle, offset, slots);
                let address = if offset == 0 && slots == 1 {
                    handle
                } else {
                    let offset = self.emit_u64_constant(offset as u64);
                    let address = self.alloc_reg();
                    self.chunk.emit(rrr(Opcode::Add, address, handle, offset));
                    if slots > 1 {
                        let tag = self.emit_u64_constant(1);
                        self.chunk.emit(rrr(Opcode::Or, address, address, tag));
                    }
                    address
                };
                return (value, Some(address));
            }
        }
        (self.compile_expr(object), None)
    }

    fn compile_method_receiver(&mut self, object: &Expr, target: &str) -> u8 {
        let (value, place) = self.compile_receiver_object(object);
        self.prepare_method_receiver_at(value, self.type_of_expr(object), target, place)
    }

    /// Slot count of the value a safe reference type (`&T`, `&T!`) points
    /// at when it must be loaded or stored through the reference: 1 for
    /// one-slot values and for shared `&str`, which is the view itself.
    fn reference_pointee_slots(&self, reference_ty: Option<&TypeKind>) -> usize {
        let inner = match reference_ty.map(|ty| self.resolve_type(ty)) {
            Some(TypeKind::MutRef { inner }) => inner,
            Some(TypeKind::Ref { inner }) if !is_string_view_type(&self.resolve_type(&inner.node)) => inner,
            _ => return 1,
        };
        crate::runtime_layout::runtime_value_layout(&self.resolve_type(&inner.node))
            .slot_count()
            .unwrap_or(1)
            .max(1)
    }

    /// Load the `slots` words of the multi-slot value `reference` addresses.
    fn emit_reference_block_load(&mut self, reference: u8, slots: usize) -> u8 {
        let (address, stride) = self.fixed_array_reference_layout(reference);
        let value = self.reserve_reg_block(slots);
        for index in 0..slots {
            self.chunk.emit(mem_load(address, value + index as u8, 0));
            if index + 1 < slots {
                self.chunk.emit(rrr(Opcode::Add, address, address, stride));
            }
        }
        value
    }

    /// The address of a place: `&local`, `&place.field` (a slot in its
    /// struct's storage) or `&a[i]` of a fixed array (plan item 53).
    fn compile_place_address(&mut self, op: &UnaryOpKind, inner: &Expr) -> u8 {
        if let ExprKind::Index { object, indices } = &inner.node
            && let [index] = indices.as_slice()
            && let Some(address) = self.fixed_array_element_address(op, object, index)
        {
            return address;
        }
        if matches!(&inner.node, ExprKind::Field { .. })
            && (matches!(op, UnaryOpKind::RefMut)
                || !self.type_of_expr(inner).as_ref().is_some_and(is_string_view_type))
        {
            // `&place.field`: the address of the field's slot in
            // its struct's storage.
            let ExprKind::Field { object, name } = &inner.node else {
                unreachable!("matched a field place");
            };
            let slots = self.value_slot_count(inner);
            let repr_c = matches!(
                self.aggregate_type_of_span((object.span.start, object.span.end)),
                Some(TypeKind::Named { name: struct_name, .. }) if self.repr_c_structs.contains(&struct_name)
            );
            if self.bit_field_layout(object, name).is_some()
                || self.ffi_field_access(object, name).0 != MemWidth::Qword
                || (slots != 1 && repr_c)
            {
                self.codegen_error.get_or_insert_with(|| {
                    format!("cannot take the address of field `{name}`: only whole-word fields of ordinary structs are addressable")
                });
                return 0;
            }
            let object_reg = self.compile_aggregate_object(object);
            let offset = self.field_offset(object, name);
            let distance = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, distance, offset));
            let address = self.alloc_reg();
            self.chunk.emit(rrr(Opcode::Add, address, object_reg, distance));
            if slots > 1 {
                // A multi-slot field (a fat `str`, an inline fixed
                // array) lies in ascending words: tag the reference
                // (`fixed_array_reference_layout`).
                let tag = self.emit_u64_constant(1);
                self.chunk.emit(rrr(Opcode::Or, address, address, tag));
            }
            return address;
        }
        let src = self.compile_expr(inner);
        // A shared `&str` is the view itself (D-030 `{ptr, len}`).
        let inner_ty = self.type_of_expr(inner).or_else(|| match &inner.node {
            ExprKind::Ident(name) => self.local_types.get(name).cloned(),
            _ => None,
        });
        if matches!(op, UnaryOpKind::Ref)
            && inner_ty.as_ref().is_some_and(is_string_view_type)
        {
            return src;
        }
        let dst = self.alloc_reg();
        let slots = self.value_slot_count(inner);
        let block_length = self.qzi_u8(slots, "reference value slot count");
        self.chunk.emit(mem_lea_block(src, dst, 0, block_length));
        dst
    }

    /// `&a[i]`: the reference to a fixed array's element, from the array's
    /// own reference (a register block descends, heap storage ascends with
    /// the low tag bit, `fixed_array_reference_layout`); bounds-checked.
    fn fixed_array_element_address(&mut self, op: &UnaryOpKind, object: &Expr, index: &Expr) -> Option<u8> {
        let object_ty = self.type_of_expr(object).map(|ty| self.resolve_type(&ty))?;
        let (array_ty, through_reference) = match object_ty {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => (self.resolve_type(&inner.node), true),
            other => (other, false),
        };
        let TypeKind::Array { elem_ty, len } = array_ty else {
            return None;
        };
        // A shared `&str` is the view itself (D-030): load the element.
        if matches!(op, UnaryOpKind::Ref) && is_string_view_type(&self.resolve_type(&elem_ty.node)) {
            return None;
        }
        let reference = if through_reference {
            self.compile_value(object)
        } else {
            self.compile_place_address(op, object)
        };
        let element_slots = crate::runtime_layout::runtime_value_layout(&self.resolve_type(&elem_ty.node))
            .slot_count()
            .unwrap_or(1)
            .max(1);
        let idx = self.compile_value(index);
        let length = self.emit_length_constant(len);
        self.emit_bounds_guard(idx, length, index.span);
        let (base, stride) = self.fixed_array_reference_layout(reference);
        let element = self.emit_u64_constant(element_slots as u64);
        let offset = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mul, offset, idx, stride));
        self.chunk.emit(rrr(Opcode::Mul, offset, offset, element));
        // A multi-slot element keeps the array's layout tag (the offset is a
        // multiple of 8); a single-slot reference is an untagged address.
        let start = if element_slots > 1 { reference } else { base };
        let address = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Add, address, start, offset));
        Some(address)
    }

    /// References to multi-slot values (fixed arrays, fat `str`) address
    /// slot zero. An aligned pointer has descending stack slots (a register
    /// block). A set low bit marks ascending heap slots (struct fields,
    /// collection elements).
    fn fixed_array_reference_layout(&mut self, reference: u8) -> (u8, u8) {
        let one = self.emit_u64_constant(1);
        let tag = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::And, tag, reference, one));
        let base = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Sub, base, reference, tag));
        let sixteen = self.emit_u64_constant(16);
        let eight = self.emit_u64_constant(8);
        let stride = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mul, stride, tag, sixteen));
        self.chunk.emit(rrr(Opcode::Sub, stride, stride, eight));
        (base, stride)
    }

    /// `r[i]`, `r[i][j]` or `(*r)[i][j]` where `r` references a (nested)
    /// fixed array: the element's place in the referent, bounds checked at
    /// every level. A multi-word element (`str`, a row) is a block that
    /// follows the reference's stride. The `(*r)` form and nested levels used
    /// a register copy of the array, and multi-word elements were read and
    /// written one word at the wrong slots (plan C29).
    fn referenced_fixed_array_element(&mut self, target: &Expr) -> Option<LvalueAddr> {
        let element = self.type_of_expr(target)?;
        let slots = crate::runtime_layout::runtime_value_layout(&self.resolve_type(&element)).slot_count()?;
        // Decide on the whole chain before emitting anything, so a fallback
        // never evaluates the root twice (review 2026-12-14).
        let (reference, levels) = self.referenced_index_chain(target)?;
        let ptr = self.compile_value(reference);
        let mut flat = self.emit_u64_constant(0);
        // Source order: the outermost array's index first.
        for (index, len, element_slots) in levels.into_iter().rev() {
            let idx = self.compile_value(index);
            let length = self.emit_length_constant(len);
            self.emit_bounds_guard(idx, length, index.span);
            let step = self.emit_u64_constant(element_slots as u64);
            let scaled = self.alloc_reg();
            self.chunk.emit(rrr(Opcode::Mul, scaled, idx, step));
            let sum = self.alloc_reg();
            self.chunk.emit(rrr(Opcode::Add, sum, flat, scaled));
            flat = sum;
        }
        // Freeze the checked address before an assignment RHS can change an
        // index variable.
        let (base, stride) = self.fixed_array_reference_layout(ptr);
        let offset = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mul, offset, flat, stride));
        let address = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Add, address, base, offset));
        if slots > 1 {
            // Keep the stride tag of the original reference.
            let one = self.emit_u64_constant(1);
            let tag = self.alloc_reg();
            self.chunk.emit(rrr(Opcode::And, tag, ptr, one));
            let reference = self.alloc_reg();
            self.chunk.emit(rrr(Opcode::Add, reference, address, tag));
            return Some(LvalueAddr::ReferenceBlock { reference, slots });
        }
        Some(LvalueAddr::Deref {
            ptr: address,
            width: MemWidth::Qword,
            signed: false,
            float32: false,
        })
    }

    /// The index chain of `target` down to the nearest expression `r` of
    /// type `&[T; N]` (or `*r` of one): `r` and, innermost level first, each
    /// level's index, array length and element slot count. `None` unless
    /// every level indexes a fixed array inline in the referent. The walk
    /// stops at the first reference: an element that is itself a reference
    /// (`r[1][0]` of `&[&[i32; 2]; 2]`) is a new base, not inline words.
    fn referenced_index_chain<'e>(&self, target: &'e Expr) -> Option<(&'e Expr, Vec<(&'e Expr, u64, usize)>)> {
        let mut levels = Vec::new();
        let mut node = target;
        loop {
            while let ExprKind::Group(inner) = &node.node {
                node = inner;
            }
            let ExprKind::Index { object, indices } = &node.node else {
                return None;
            };
            let index = indices.first()?;
            let mut object: &Expr = object;
            while let ExprKind::Group(inner) = &object.node {
                object = inner;
            }
            let (array, reference) = if let Some(array) = self.referenced_fixed_array(object) {
                (array, Some(object))
            } else if let ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner } = &object.node
                && let Some(array) = self.referenced_fixed_array(inner)
            {
                (array, Some(&**inner))
            } else {
                (self.resolve_type(&self.type_of_expr(object)?), None)
            };
            let TypeKind::Array { len, elem_ty } = array else {
                return None;
            };
            let element_slots = crate::runtime_layout::runtime_value_layout(&self.resolve_type(&elem_ty.node))
                .slot_count()?
                .max(1);
            levels.push((index, len, element_slots));
            if let Some(reference) = reference {
                return Some((reference, levels));
            }
            node = object;
        }
    }

    /// The fixed array type an expression of reference type points to.
    fn referenced_fixed_array(&self, expr: &Expr) -> Option<TypeKind> {
        let (TypeKind::Ref { inner } | TypeKind::MutRef { inner }) = self.type_of_expr(expr)? else {
            return None;
        };
        let array = self.resolve_type(&inner.node);
        matches!(array, TypeKind::Array { .. }).then_some(array)
    }

    /// Read a referenced value into ordinary ABI value slots. Shared string
    /// views already have value representation; exclusive string references
    /// still address a replaceable slot.
    /// The `str` view a value of a `str` chain (`str`, `&str`, `&str!`,
    /// `&&str!`) holds: shared levels share their referent's representation,
    /// each exclusive level is loaded through.
    fn load_string_view_chain(&mut self, reg: u8, ty: &TypeKind) -> u8 {
        let mut reg = reg;
        let mut ty = self.resolve_type(ty);
        loop {
            match ty {
                TypeKind::Ref { inner } => ty = self.resolve_type(&inner.node),
                TypeKind::MutRef { inner } => {
                    let referent = self.resolve_type(&inner.node);
                    let slots = crate::runtime_layout::runtime_value_layout(&referent)
                        .slot_count()
                        .unwrap_or(1)
                        .max(1);
                    reg = if slots > 1 {
                        self.emit_reference_block_load(reg, slots)
                    } else {
                        let value = self.alloc_reg();
                        self.chunk.emit(mem_load(reg, value, 0));
                        value
                    };
                    ty = referent;
                }
                _ => return reg,
            }
        }
    }

    fn load_reference_value(&mut self, reference: u8, ty: Option<TypeKind>) -> u8 {
        let inner = match ty {
            Some(TypeKind::Ref { inner })
                if !is_string_view_type(&self.resolve_type(&inner.node)) =>
            {
                inner
            }
            Some(TypeKind::MutRef { inner }) => inner,
            _ => return reference,
        };
        let referred = self.resolve_type(&inner.node);
        let slots = crate::runtime_layout::runtime_value_layout(&referred)
            .slot_count()
            .unwrap_or(1);
        let slots = self.qzi_u8(slots, "referenced receiver slot count") as usize;
        if slots > 1 {
            return self.emit_reference_block_load(reference, slots);
        }
        let value = self.reserve_reg_block(slots);
        for index in 0..slots {
            self.chunk.emit(mem_load(
                reference,
                value + index as u8,
                -(index as i16 * 8),
            ));
        }
        value
    }

    /// Field operations address the aggregate allocation, whereas a safe
    /// reference addresses the slot holding that allocation's handle.
    fn compile_aggregate_object(&mut self, object: &Expr) -> u8 {
        self.note_lent_arms(object, &[]);
        let value = self.compile_expr(object);
        self.aggregate_handle(value, self.type_of_expr(object))
    }

    fn aggregate_handle(&mut self, value: u8, ty: Option<TypeKind>) -> u8 {
        // Every reference level is loaded: a field through a reference to a
        // reference (`r.x` of `r: &RW`, `type RW = &W`) read the `RW` slot
        // (plan C20eq).
        let mut value = value;
        let mut ty = ty.map(|ty| self.resolve_type(&ty));
        while let Some(TypeKind::Ref { inner } | TypeKind::MutRef { inner }) = &ty {
            let referent = self.resolve_type(&inner.node);
            if !matches!(referent, TypeKind::Named { .. } | TypeKind::Ref { .. } | TypeKind::MutRef { .. }) {
                break;
            }
            let handle = self.alloc_reg();
            self.chunk.emit(mem_load(value, handle, 0));
            value = handle;
            ty = Some(referent);
        }
        value
    }

    fn receiver_value_type(&self, object: &Expr) -> Option<TypeKind> {
        self.type_of_expr(object).map(|ty| match ty {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type(&inner.node),
            other => other,
        })
    }

    /// A method receiver's type below every reference level: `x.show()` of
    /// `x: &X` with `X = &Q[i32]` names `Q.show<i32>`, and the receiver levels
    /// are loaded (plan C20es).
    fn receiver_referent_type(&self, object: &Expr) -> Option<TypeKind> {
        let mut receiver_ty = self.receiver_value_type(object)?;
        while let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = &receiver_ty {
            receiver_ty = self.resolve_type(&inner.node);
        }
        Some(receiver_ty)
    }

    /// The impl method a receiver's substituted concrete type provides, used
    /// when semantic analysis could only resolve the call through a generic
    /// bound and therefore recorded no span target.
    fn substituted_receiver_method(&self, object: &Expr, method: &str) -> Option<String> {
        let receiver_ty = self.receiver_referent_type(object)?;
        let base = format!("{}.{}", type_kind_base_name(&receiver_ty), method);
        let target = match &receiver_ty {
            TypeKind::Named { type_args, .. } if !type_args.is_empty() => {
                let kinds: Vec<TypeKind> = type_args.iter().map(|t| t.node.clone()).collect();
                crate::semantic::typecheck::mangle_monomorphized(&base, &kinds)
            }
            _ => base,
        };
        self.fn_index.contains_key(&target).then_some(target)
    }

    /// Dyn stores its concrete owned value in word zero. That word is the
    /// addressable receiver slot for a borrowed trait receiver; legacy/value
    /// receiver declarations still receive the stored handle itself.
    fn dynamic_receiver(&self, fat: u8, value: u8, trait_name: &str, method: &str) -> u8 {
        if self
            .trait_method_signatures
            .get(trait_name)
            .and_then(|methods| methods.get(method))
            .is_some_and(|signature| {
                signature.has_explicit_receiver
                    && signature.params.first().is_some_and(|ty| {
                        matches!(
                            self.resolve_type(ty),
                            TypeKind::Ref { .. } | TypeKind::MutRef { .. }
                        )
                    })
            })
        {
            fat
        } else {
            value
        }
    }

    /// A declaration-derived consuming receiver transfers ownership of `self`.
    /// This avoids inferring ownership from API names such as `free` or `close`.
    fn has_consuming_receiver(&self, declared_target: &str) -> bool {
        let declared_target = declared_target.split('<').next().unwrap_or(declared_target);
        self.consuming_receiver_methods.contains(declared_target)
    }

    /// The enum type a `match` consumes: an owned local, parameter or
    /// temporary whose enum type owns payloads. Places (fields, elements)
    /// and borrowed scrutinees are inspected without consuming them.
    fn consuming_match_type(&self, scrutinee: &Expr) -> Option<TypeKind> {
        self.consuming_match_type_in(scrutinee, &[])
    }

    /// `consuming_match_type` of a `match` inside the arms of others whose
    /// bindings (`arms`, innermost last) are not compiled yet.
    fn consuming_match_type_in(&self, scrutinee: &Expr, arms: &[ArmBinding]) -> Option<TypeKind> {
        if !self.owned_scrutinee(scrutinee, arms) {
            return None;
        }
        let ty = self.type_of_expr(scrutinee)?;
        // Every owned value is consumed like an enum: the semantic pass
        // treats the scrutinee as moved and the bindings as its owners
        // (`match s { t: take(t) }` and `P { a }: take(a)` freed the value
        // twice, once more with the scrutinee). A hooked struct that is
        // destructured stays whole until the arm ends (`consume_pattern`).
        let consumed = match self.drop_action_for_type(&ty) {
            Some(DropAction::EnumPayloads(_)) => true,
            Some(
                DropAction::Structural(_)
                | DropAction::ReleaseStorage
                | DropAction::Call(_)
                | DropAction::ContiguousElements { .. }
                | DropAction::FreeClosureEnv
                | DropAction::DynObject
                | DropAction::RecursiveDrop { .. }
                | DropAction::FixedArray { .. },
            ) => !self.is_copy_aggregate(&ty),
            _ => false,
        };
        consumed.then_some(ty)
    }

    /// Whether a `match` scrutinee yields a value the match may own: an
    /// owned local or a field of one, or a fresh value (a call, a literal,
    /// an `if`, a cast of an owned value). Places reached through an index
    /// or a dereference stay with their owner. Leaving a fresh value
    /// unconsumed freed it twice (`match (s as String) { t: take(t) }`,
    /// `match (P { .. }) { P { a, b }: take(a) }`) or leaked it (`match
    /// [x, y] { a: .. }`).
    fn owned_scrutinee(&self, scrutinee: &Expr, arms: &[ArmBinding]) -> bool {
        match &scrutinee.node {
            ExprKind::Group(inner) | ExprKind::Cast { expr: inner, .. } => self.owned_scrutinee(inner, arms),
            ExprKind::Ident(name) => self.owner_action(name, arms).is_some(),
            // A field of an owned local struct (`match h.e`): the match moves
            // the field out (the semantic pass treats it as moved), so the
            // local's cleanup must skip it while the arm owns the payload.
            ExprKind::Field { .. } => self.field_of_owned_local(scrutinee, arms),
            // A literal-index element of a local fixed array moves out
            // (D-048): its moved bit makes the array skip it.
            ExprKind::Index { .. } => {
                self.element_of_owned_local(scrutinee, arms) || self.is_index_call_result(scrutinee)
            }
            ExprKind::Unary { .. } => self.takes_raw_storage(scrutinee),
            _ => true,
        }
    }

    /// The cleanup of the owned local `name`: a binding of the enclosing
    /// `arms` hides a local of the same name, whether it owns its part or not.
    fn owner_action<'b>(&'b self, name: &str, arms: &'b [ArmBinding]) -> Option<&'b DropAction> {
        match arms.iter().rev().find(|binding| binding.name == name) {
            Some(binding) => binding.action.as_ref(),
            None => self.drop_local(name).map(|local| &local.action),
        }
    }

    /// Whether `expr` is a literal-index element of an owned fixed array,
    /// which can move out of it.
    fn element_of_owned_local(&self, expr: &Expr, arms: &[ArmBinding]) -> bool {
        self.constant_element_of_local(expr).is_some_and(|(root, index)| {
            matches!(self.owner_action(&root, arms),
                Some(DropAction::FixedArray { len, .. }) if index < u64::from(*len) && index + 1 < 63)
        })
    }

    /// Whether `expr` is a field chain `root.a.b` of a local whose cleanup is
    /// structural (so a moved field can be skipped through its drop mask).
    fn field_of_owned_local(&self, expr: &Expr, arms: &[ArmBinding]) -> bool {
        let mut root = expr;
        while let ExprKind::Field { object, .. } | ExprKind::Group(object) = &root.node {
            root = object;
        }
        let ExprKind::Ident(name) = &root.node else {
            return false;
        };
        matches!(self.owner_action(name, arms), Some(DropAction::Structural(_)))
    }

    /// The bindings in scope in `arm` of a `match` over `scrutinee`: those of
    /// the `enclosing` arms, then its own. `consumed`: the type the match
    /// consumes (`consuming_match_type_in`).
    fn bindings_in_arm(
        &self,
        scrutinee: &Expr,
        arm: &MatchArm,
        consumed: Option<&TypeKind>,
        enclosing: &[ArmBinding],
    ) -> Vec<ArmBinding> {
        let mut bindings = self.arm_bindings(&arm.pattern, consumed);
        let borrows = self.borrows_dying_place(scrutinee, enclosing);
        if consumed.is_none() && (borrows || self.is_dying_place(scrutinee, enclosing)) {
            // A copied binding lives as long as the expression.
            let copied = self.arm_binding_copy_names(scrutinee, arm);
            for binding in &mut bindings {
                binding.dies = !copied.contains(&binding.name);
            }
        }
        for binding in &mut bindings {
            binding.borrows = borrows;
        }
        let mut in_scope = enclosing.to_vec();
        in_scope.extend(bindings);
        in_scope
    }

    /// The bindings of an arm matching `pattern`, each with the cleanup it
    /// gets when the match consumes a value of type `consumed`, as
    /// `consume_pattern` registers them.
    fn arm_bindings(&self, pattern: &Pattern, consumed: Option<&TypeKind>) -> Vec<ArmBinding> {
        let mut bindings: Vec<ArmBinding> =
            crate::parser::ast::collect_pattern_bindings(std::slice::from_ref(pattern))
                .into_iter()
                .map(|name| ArmBinding { name, action: None, dies: consumed.is_some(), borrows: false })
                .collect();
        if let Some(ty) = consumed {
            self.own_arm_bindings(pattern, ty, &mut bindings);
        }
        bindings
    }

    fn own_arm_bindings(&self, pattern: &Pattern, ty: &TypeKind, bindings: &mut [ArmBinding]) {
        let Some(action) = self.drop_action_for_type(ty) else {
            return;
        };
        match &pattern.node {
            PatternKind::Bind(name) => {
                if let Some(binding) = bindings.iter_mut().find(|binding| binding.name == *name) {
                    binding.action = Some(action);
                }
            }
            // A value with its own `free` hook is destroyed whole.
            PatternKind::Variant { .. } if matches!(action, DropAction::Call(_)) => {}
            PatternKind::Variant { sub_patterns, .. } => {
                let payloads = self
                    .match_pattern_tags
                    .get(&(pattern.span.start, pattern.span.end))
                    .and_then(|tag| self.enum_variant_payload_types(ty, *tag))
                    .unwrap_or_default();
                for (sub, payload) in sub_patterns.iter().zip(&payloads) {
                    self.own_arm_bindings(sub, payload, bindings);
                }
            }
            PatternKind::Struct { fields, .. } if matches!(action, DropAction::Structural(_)) => {
                let Some((types, _)) = self.struct_field_layout(ty) else {
                    return;
                };
                for (field, sub) in fields {
                    if let Some(field_ty) = types.get(field) {
                        self.own_arm_bindings(sub, field_ty, bindings);
                    }
                }
            }
            PatternKind::Struct { .. }
            | PatternKind::RefBind(_)
            | PatternKind::Wildcard
            | PatternKind::Literal(_) => {}
        }
    }

    /// Byte offset and register slots of each payload of variant `tag` of
    /// `enum_ty`: payloads are stored inline after the discriminant, a
    /// multi-slot payload (a fixed array) taking consecutive words. Unknown
    /// types (template chunks) keep one slot per payload.
    fn enum_payload_layout(&self, enum_ty: Option<&TypeKind>, tag: usize, count: usize) -> Vec<(u16, usize)> {
        let types = enum_ty.and_then(|ty| self.enum_variant_payload_types(ty, tag));
        let mut offset = ENUM_PAYLOAD_OFFSET;
        (0..count)
            .map(|index| {
                let slots = types
                    .as_ref()
                    .and_then(|types| types.get(index))
                    .and_then(|ty| crate::runtime_layout::runtime_value_layout(ty).slot_count())
                    .unwrap_or(1)
                    .max(1);
                let at = offset;
                offset = offset.saturating_add((slots * 8) as u16);
                (at, slots)
            })
            .collect()
    }

    /// Register slots of the value a raw pointer of type `pointer_ty` points
    /// to (1 for scalars, handles and unknown types).
    /// A raw pointer to a zero-sized value (`*void`, a generic `*T` with
    /// `T = void`): reading or writing it moves no word (plan C20ea).
    fn raw_pointee_is_zero_sized(&self, pointer_ty: Option<&TypeKind>) -> bool {
        match pointer_ty.map(|ty| self.resolve_type(ty)) {
            Some(TypeKind::RawPtr { inner, .. }) => {
                crate::runtime_layout::runtime_value_layout(&self.resolve_type(&inner.node)).slot_count() == Some(0)
            }
            _ => false,
        }
    }

    fn raw_pointee_slots(&self, pointer_ty: Option<&TypeKind>) -> usize {
        match pointer_ty.map(|ty| self.resolve_type(ty)) {
            Some(TypeKind::RawPtr { inner, .. }) => {
                crate::runtime_layout::runtime_value_layout(&self.resolve_type(&inner.node))
                    .slot_count()
                    .unwrap_or(1)
                    .max(1)
            }
            _ => 1,
        }
    }

    /// Load `slots` words at `offset` of the object in `object` into a fresh
    /// register block.
    /// Registers a value of `ty` occupies (a fixed array: all its words).
    fn type_slot_count(&self, ty: &TypeKind) -> usize {
        crate::runtime_layout::runtime_value_layout(&self.resolve_type(ty))
            .slot_count()
            .unwrap_or(1)
            .max(1)
    }

    fn emit_inline_load(&mut self, object: u8, offset: u16, slots: usize) -> u8 {
        let dst = self.reserve_reg_block(slots.max(1));
        for slot in 0..slots.max(1) {
            self.chunk.emit(field_load(dst + slot as u8, object, offset + 8 * slot as u16));
        }
        dst
    }

    /// The payload types of the variant with discriminant `tag` of `enum_ty`.
    fn enum_variant_payload_types(&self, enum_ty: &TypeKind, tag: usize) -> Option<Vec<TypeKind>> {
        let TypeKind::Named { name, type_args } = self.resolve_type(enum_ty) else {
            return None;
        };
        let (generic_params, payloads) = self.enum_payloads.get(&name)?;
        let substitution: HashMap<String, TypeKind> = generic_params
            .iter()
            .cloned()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        Some(
            payloads
                .get(tag)?
                .iter()
                .map(|ty| {
                    self.resolve_type(&crate::semantic::typecheck::substitute_type_kind(
                        ty,
                        &substitution,
                    ))
                })
                .collect(),
        )
    }

    /// Take ownership of a matched value of type `ty` through `pattern`:
    /// bindings become owned locals of the current drop scope, unbound parts
    /// are destroyed now, and destructured enum storage is released.
    fn consume_pattern(&mut self, pattern: &Pattern, value: u8, ty: &TypeKind) {
        let Some(action) = self.drop_action_for_type(ty) else {
            return;
        };
        match &pattern.node {
            PatternKind::Wildcard => self.emit_drop_action(value, action),
            // Only a borrowed scrutinee has `ref` bindings (S14 otherwise),
            // and a borrowed scrutinee is never consumed.
            PatternKind::RefBind(_) => {}
            PatternKind::Bind(name) => {
                let reg = self.reg_of(name);
                self.register_drop_action(name, reg, action, true);
                // The binding owns its part like a local: a closure that
                // captures it moves it into its environment (it was freed
                // by the arm while an escaping closure still used it).
                self.local_types.insert(name.clone(), ty.clone());
            }
            // The arm owns the matched value and binds nothing of it.
            PatternKind::Literal(_) => self.emit_drop_action(value, action),
            // An enum with its own `free` hook is destroyed whole, like a
            // hooked struct (`consume_pattern` of `Struct`): its payloads
            // cannot move out (plan C20ai: the hook ran on a moved payload).
            PatternKind::Variant { .. } if matches!(action, DropAction::Call(_)) => {
                if pattern_binds_names(pattern) {
                    self.register_drop_action("__match_whole", value, action, true);
                } else {
                    self.emit_drop_action(value, action);
                }
            }
            PatternKind::Variant { sub_patterns, .. } => {
                let Some(&tag) = self.match_pattern_tags.get(&(pattern.span.start, pattern.span.end))
                else {
                    return;
                };
                let Some(payload_types) = self.enum_variant_payload_types(ty, tag) else {
                    self.codegen_error.get_or_insert_with(|| {
                        format!("consuming match cannot resolve the payloads of `{ty}`")
                    });
                    return;
                };
                let layout = self.enum_payload_layout(Some(ty), tag, sub_patterns.len());
                for (index, (sub, payload_ty)) in sub_patterns.iter().zip(&payload_types).enumerate()
                {
                    let payload = match &sub.node {
                        PatternKind::Bind(name) => self.reg_of(name),
                        _ => {
                            let (offset, slots) = layout[index];
                            self.emit_inline_load(value, offset, slots)
                        }
                    };
                    self.consume_pattern(sub, payload, payload_ty);
                }
                self.emit_drop_action(value, DropAction::ReleaseStorage);
            }
            PatternKind::Struct { fields, .. } => {
                let DropAction::Structural(drops) = action else {
                    // A type with its own `free` hook is destroyed whole; its
                    // fields cannot move out of it (the semantic pass keeps
                    // the bindings in place): the arm destroys it when it
                    // ends, after the bindings' last use.
                    if pattern_binds_names(pattern) {
                        self.register_drop_action("__match_whole", value, action, true);
                    } else {
                        self.emit_drop_action(value, action);
                    }
                    return;
                };
                let Some((field_types, offsets)) = self.struct_field_layout(ty) else {
                    self.codegen_error.get_or_insert_with(|| {
                        format!("consuming match cannot resolve the fields of `{ty}`")
                    });
                    return;
                };
                let mut moved = Vec::new();
                for (field, sub) in fields {
                    if matches!(sub.node, PatternKind::Wildcard) {
                        continue;
                    }
                    let (Some(field_ty), Some(&offset)) = (field_types.get(field), offsets.get(field))
                    else {
                        continue;
                    };
                    // A fixed array field is stored inline: all its slots.
                    let field_reg = match &sub.node {
                        PatternKind::Bind(name) => self.reg_of(name),
                        _ => {
                            let slots = self.type_slot_count(field_ty);
                            self.emit_inline_load(value, offset, slots)
                        }
                    };
                    self.consume_pattern(sub, field_reg, &field_ty.clone());
                    moved.push(offset);
                }
                for drop in drops {
                    if moved.contains(&drop.offset) {
                        continue;
                    }
                    let field_reg = self.emit_inline_load(value, drop.offset, drop.action.inline_slots());
                    self.emit_drop_action(field_reg, *drop.action);
                }
                self.emit_drop_action(value, DropAction::ReleaseStorage);
            }
        }
    }

    /// Field types (generic arguments substituted) and offsets of a struct.
    fn struct_field_layout(
        &self,
        ty: &TypeKind,
    ) -> Option<(HashMap<String, TypeKind>, HashMap<String, u16>)> {
        let TypeKind::Named { name, type_args } = self.resolve_type(ty) else {
            return None;
        };
        let substitution: HashMap<String, TypeKind> = self
            .struct_generic_params
            .get(&name)
            .into_iter()
            .flatten()
            .cloned()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        let types = self
            .struct_defs
            .get(&name)?
            .iter()
            .map(|(field, field_ty)| {
                (
                    field.clone(),
                    self.resolve_type(&crate::semantic::typecheck::substitute_type_kind(
                        field_ty,
                        &substitution,
                    )),
                )
            })
            .collect();
        let offsets = self
            .struct_offsets_for(&name, &type_args)
            .into_iter()
            .filter_map(|(field, offset)| Some((field, u16::try_from(offset).ok()?)))
            .collect();
        Some((types, offsets))
    }

    fn match_scrutinee_needs_load(&self, scrutinee: &Expr) -> bool {
        match self.type_of_expr(scrutinee) {
            Some(TypeKind::Ref { inner }) => {
                !matches!(self.resolve_type(&inner.node), TypeKind::Str)
            }
            Some(TypeKind::MutRef { .. }) => true,
            _ => false,
        }
    }

    /// Recursively compile a pattern match against `value_reg`.
    /// Jumps that skip to the next arm on mismatch are pushed into `skip_patches`.
    /// Successful bindings (PatternKind::Bind) are added to the current scope.
    fn compile_pattern_match(
        &mut self,
        pattern: &Pattern,
        value_reg: u8,
        value_ty: Option<&TypeKind>,
        skip_patches: &mut Vec<usize>,
    ) {
        match &pattern.node.clone() {
            PatternKind::Wildcard => { /* no check, no bind */ }
            // A whole-scrutinee `ref` binding is the scrutinee reference
            // itself (bound by the `match`); parts take their addresses in
            // the variant and struct arms below.
            PatternKind::RefBind(_) => {}
            PatternKind::Bind(name) => {
                let slots = value_ty
                    .and_then(|ty| crate::runtime_layout::runtime_value_layout(&self.resolve_type(ty)).slot_count())
                    .unwrap_or(1);
                if slots > 1 {
                    let bound = self.reserve_reg_block(slots);
                    self.regs.insert(name.clone(), bound);
                    for slot in 0..slots {
                        self.chunk
                            .emit(rrr(Opcode::Mov, bound + slot as u8, value_reg + slot as u8, 0));
                    }
                } else {
                    let bound = self.bind(name.clone());
                    self.chunk.emit(rrr(Opcode::Mov, bound, value_reg, 0));
                }
                // A closure capturing the binding copies its whole value
                // (a fat `str` payload is two slots; plan C20ae). Only a
                // value that owns nothing: through a borrowed scrutinee
                // (`match &s { t: .. }`) `value_ty` is the referent's type,
                // and recording an owning type made a capture own (and free)
                // what it borrows. Owned bindings of a consuming match are
                // typed by `consume_pattern`.
                // A `Copy` aggregate binding is recorded too: a capture then
                // copies its storage shell like a local's, where it shared the
                // scrutinee's shell, which the match freed while an escaping
                // closure still read it (`match mk() { a: || wi(a) }` with
                // `Option[i64]`, or a temporary `@derive(Copy)` struct; found
                // while reviewing plan C20h).
                if let Some(ty) = value_ty
                    && (self.drop_action_for_type(ty).is_none() || self.is_copy_aggregate(ty))
                {
                    self.local_types.insert(name.clone(), ty.clone());
                }
            }
            PatternKind::Literal(lit) => {
                match lit {
                    LiteralValue::Int(n) => {
                        let tag_reg = self.alloc_reg();
                        if *n <= u16::MAX as u64 {
                            self.chunk.emit(ri16(Opcode::MovI, tag_reg, *n as u16));
                        } else {
                            let idx = self.chunk.add_constant(ConstPoolEntry::Int(*n as i64));
                            self.chunk.emit(ri16(Opcode::MovConst, tag_reg, idx));
                        }
                        self.chunk.emit(rrr(Opcode::Cmp, 0, value_reg, tag_reg));
                        skip_patches.push(self.chunk.emit(ri16(Opcode::Jne, 0, 0)));
                    }
                    LiteralValue::Float(f) => {
                        let tag_reg = self.alloc_reg();
                        let idx = self.chunk.add_constant(ConstPoolEntry::Float(*f));
                        self.chunk.emit(ri16(Opcode::MovConst, tag_reg, idx));
                        self.chunk.emit(rrr_f(Opcode::Cmp, 0, value_reg, tag_reg));
                        let mut mismatch = ri16(Opcode::Jne, 0, 0);
                        mismatch.flags |= FLOAT_FLAG;
                        skip_patches.push(self.chunk.emit(mismatch));
                    }
                    LiteralValue::Bool(b) => {
                        let tag_reg = self.alloc_reg();
                        // Boolean literal patterns test truth, like conditions:
                        // compatible integer operands need not be canonical 0/1.
                        self.chunk.emit(ri16(Opcode::MovI, tag_reg, 0));
                        self.chunk.emit(rrr(Opcode::Cmp, 0, value_reg, tag_reg));
                        skip_patches.push(self.chunk.emit(ri16(
                            if *b { Opcode::Je } else { Opcode::Jne },
                            0,
                            0,
                        )));
                    }
                    LiteralValue::Str(s) => {
                        // Load the literal constant.
                        let lit_reg = self.emit_str_constant(s.clone());
                        // Compare lengths first — fast-path for mismatches.
                        let len_a = self.emit_str_len(value_reg);
                        let len_b = self.emit_str_len(lit_reg);
                        self.chunk.emit(rrr(Opcode::Cmp, 0, len_a, len_b));
                        skip_patches.push(self.chunk.emit(ri16(Opcode::Jne, 0, 0)));
                        // Byte-by-byte comparison loop.
                        let idx = self.alloc_reg();
                        self.chunk.emit(ri16(Opcode::MovI, idx, 0));
                        let loop_start = self.chunk.len() as u16;
                        // if idx == len_a → all bytes matched, fall through
                        self.chunk.emit(rrr(Opcode::Cmp, 0, idx, len_a));
                        let done_equal = self.chunk.emit(ri16(Opcode::Je, 0, 0));
                        // byte_a = quazi.str.byte_at(value_reg, idx): args must be in r, r+1
                        let r_a = self.alloc_reg();
                        let r_a_idx = self.alloc_reg(); // must be r_a + 1
                        self.chunk.emit(rrr(Opcode::Mov, r_a, value_reg, 0));
                        self.chunk.emit(rrr(Opcode::Mov, r_a_idx, idx, 0));
                        let mut intr_a = ri16(Opcode::Intrinsic, r_a, 23);
                        intr_a.flags = 2;
                        self.chunk.emit(intr_a);
                        // byte_b = quazi.str.byte_at(lit_reg, idx)
                        let r_b = self.alloc_reg();
                        let r_b_idx = self.alloc_reg(); // must be r_b + 1
                        self.chunk.emit(rrr(Opcode::Mov, r_b, lit_reg, 0));
                        self.chunk.emit(rrr(Opcode::Mov, r_b_idx, idx, 0));
                        let mut intr_b = ri16(Opcode::Intrinsic, r_b, 23);
                        intr_b.flags = 2;
                        self.chunk.emit(intr_b);
                        // Compare bytes; jump to next arm if different.
                        self.chunk.emit(rrr(Opcode::Cmp, 0, r_a, r_b));
                        skip_patches.push(self.chunk.emit(ri16(Opcode::Jne, 0, 0)));
                        // idx++
                        let one = self.alloc_reg();
                        self.chunk.emit(ri16(Opcode::MovI, one, 1));
                        self.chunk.emit(rrr(Opcode::Add, idx, idx, one));
                        // Backward jump to loop start.
                        self.chunk.emit(ri16(Opcode::Jmp, 0, loop_start));
                        // Patch done_equal to here (strings are equal).
                        self.chunk.patch_jump(done_equal, self.chunk.len() as u16);
                    }
                }
            }
            PatternKind::Variant {
                variant,
                sub_patterns,
                ..
            } => {
                let Some(&tag) = self
                    .match_pattern_tags
                    .get(&(pattern.span.start, pattern.span.end))
                else {
                    self.codegen_error.get_or_insert_with(|| {
                        format!("enum pattern `{variant}` has no checked discriminant")
                    });
                    return;
                };
                let disc = self.alloc_reg();
                self.chunk
                    .emit(rrr(Opcode::FieldLoad, disc, value_reg, ENUM_DISCRIM_OFFSET));
                let tag_reg = self.alloc_reg();
                let encoded_tag = self.qzi_u16(tag, "enum variant tag");
                self.chunk.emit(ri16(Opcode::MovI, tag_reg, encoded_tag));
                self.chunk.emit(rrr(Opcode::Cmp, 0, disc, tag_reg));
                skip_patches.push(self.chunk.emit(ri16(Opcode::Jne, 0, 0)));
                let layout = self.enum_payload_layout(value_ty, tag, sub_patterns.len());
                let payload_types = value_ty.and_then(|ty| self.enum_variant_payload_types(ty, tag));
                for (i, sub) in sub_patterns.iter().enumerate() {
                    let (offset, slots) = layout[i];
                    let payload_ty = payload_types.as_ref().and_then(|types| types.get(i)).cloned();
                    if let PatternKind::RefBind(name) = &sub.node {
                        self.bind_part_reference(name, value_reg, offset, slots, payload_ty.as_ref());
                        continue;
                    }
                    let payload_reg = self.emit_inline_load(value_reg, offset, slots);
                    self.compile_pattern_match(sub, payload_reg, payload_ty.as_ref(), skip_patches);
                }
            }
            PatternKind::Struct { name, fields, .. } => {
                // Analysis annotates the pattern span with the checked struct type.
                let struct_ty = self
                    .annotated_exprs
                    .iter()
                    .rev()
                    .find(|annotation| annotation.span == pattern.span)
                    .and_then(|annotation| annotation.ty.clone());
                let Some(TypeKind::Named { name: struct_name, .. }) = struct_ty.clone() else {
                    self.codegen_error.get_or_insert_with(|| {
                        format!("struct pattern `{name}` has no checked struct type")
                    });
                    return;
                };
                // The instance layout: a generic struct's fields sit at the
                // offsets of its substituted widths (`G[str]` holds two-slot
                // fields), as `consume_pattern` destroys them.
                let layout = struct_ty.as_ref().and_then(|ty| self.struct_field_layout(ty));
                let (field_types, field_offsets) = match layout {
                    Some((types, offsets)) => (Some(types), Some(offsets)),
                    None => (None, None),
                };
                for (field, sub) in fields {
                    if matches!(sub.node, PatternKind::Wildcard) {
                        continue;
                    }
                    let offset = field_offsets
                        .as_ref()
                        .and_then(|offsets| offsets.get(field).copied())
                        .unwrap_or_else(|| self.field_offset_by_name(&struct_name, field));
                    // A fixed array field is stored inline: its binding is
                    // all its slots (one word read a wrong array).
                    let field_ty = field_types.as_ref().and_then(|types| types.get(field)).cloned();
                    let slots = field_ty.as_ref().map_or(1, |ty| self.type_slot_count(ty));
                    if let PatternKind::RefBind(name) = &sub.node {
                        self.bind_part_reference(name, value_reg, offset, slots, field_ty.as_ref());
                        continue;
                    }
                    let field_reg = self.emit_inline_load(value_reg, offset, slots);
                    self.compile_pattern_match(sub, field_reg, field_ty.as_ref(), skip_patches);
                }
            }
        }
    }

    /// The item type `T` of `for x : it` over an iterator of type `iterator`
    /// (`has_next(self) bool`, `next(self) Option[T]`).
    fn iterator_item_type(&self, iterator: &TypeKind) -> Option<TypeKind> {
        let (owner, type_args) = match self.resolve_type(iterator) {
            TypeKind::Named { name, type_args } => (name, type_args),
            // A trait object's item comes from its trait's `next` (the
            // items were not destroyed: plan item `for x : it` of `dyn`).
            TypeKind::Dyn { trait_name } => {
                let next = self.trait_method_signatures.get(trait_name.as_str())?.get("next")?;
                let TypeKind::Named { name, type_args: item } = &next.return_ty else {
                    return None;
                };
                return (name == "Option" && item.len() == 1).then(|| self.resolve_type(&item[0].node));
            }
            _ => return None,
        };
        let method = format!("{owner}.next");
        let entry = self
            .symbol_table
            .entries
            .iter()
            .find(|entry| entry.scope_depth == 0 && entry.name == method)?;
        let TypeKind::Named { name, type_args: item } = entry.symbol.ty.as_ref()? else {
            return None;
        };
        if name != "Option" || item.len() != 1 {
            return None;
        }
        let mut parameters = self.impl_generic_params.get(&method).cloned().unwrap_or_default();
        parameters.extend(entry.symbol.generic_params.iter().cloned());
        let substitution: HashMap<String, TypeKind> = parameters
            .into_iter()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        Some(self.resolve_type(&crate::semantic::typecheck::substitute_type_kind(
            &item[0].node,
            &substitution,
        )))
    }

    /// `ref name` (D-047): bind a reference to the part at `offset` of the
    /// storage at `base`, as `&place.field` takes one (a shared `&str` is
    /// the view itself; a multi-slot part's address carries the
    /// ascending-words tag).
    fn bind_part_reference(&mut self, name: &str, base: u8, offset: u16, slots: usize, part_ty: Option<&TypeKind>) {
        if !self.exclusive_ref_bindings && part_ty.is_some_and(is_string_view_type) {
            let view = self.emit_inline_load(base, offset, 2);
            let bound = self.reserve_reg_block(2);
            self.regs.insert(name.to_string(), bound);
            self.chunk.emit(rrr(Opcode::Mov, bound, view, 0));
            self.chunk.emit(rrr(Opcode::Mov, bound + 1, view + 1, 0));
            return;
        }
        let distance = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, distance, offset));
        let bound = self.bind(name.to_string());
        self.chunk.emit(rrr(Opcode::Add, bound, base, distance));
        if slots > 1 {
            let tag = self.emit_u64_constant(1);
            self.chunk.emit(rrr(Opcode::Or, bound, bound, tag));
        }
    }

    fn bind(&mut self, name: String) -> u8 {
        let r = self.alloc_reg();
        self.regs.insert(name, r);
        r
    }

    /// Reserve the registers of a single-register binding and its drop guard
    /// before the initializer is compiled. They then sit below the
    /// initializer's temporaries, which the end of the statement releases;
    /// allocated after them, they would keep them all reserved.
    fn reserve_scalar_binding(
        &mut self,
        declared: Option<&TypeKind>,
        value: &Expr,
    ) -> Option<(u8, u8)> {
        let ty = declared
            .cloned()
            .or_else(|| self.type_of_span((value.span.start, value.span.end)));
        if matches!(ty, Some(TypeKind::Array { .. } | TypeKind::Slice { .. })) {
            return None;
        }
        let binding = self.alloc_reg();
        Some((binding, self.alloc_reg()))
    }

    fn bind_reserved(&mut self, name: String, reserved: Option<(u8, u8)>) -> u8 {
        match reserved {
            Some((register, _)) => {
                self.regs.insert(name, register);
                register
            }
            None => self.bind(name),
        }
    }

    fn register_reserved_drop_local(
        &mut self,
        name: &str,
        reg: u8,
        ty: Option<TypeKind>,
        reserved: Option<(u8, u8)>,
    ) {
        self.reserved_drop_guard = reserved.map(|(_, guard)| guard);
        self.register_drop_local(name, reg, ty);
        self.reserved_drop_guard = None;
    }

    fn reg_of(&mut self, name: &str) -> u8 {
        match self.regs.get(name).copied() {
            Some(register) => register,
            None => {
                if self.codegen_error.is_none() {
                    self.codegen_error = Some(format!(
                        "internal codegen error: no register is bound for `{name}`"
                    ));
                }
                0
            }
        }
    }

    fn drop_action_for_type(&self, ty: &TypeKind) -> Option<DropAction> {
        let resolved = self.resolve_type(ty);
        self.drop_action_for_resolved_type(&resolved)
    }

    fn drop_action_for_resolved_type(&self, resolved: &TypeKind) -> Option<DropAction> {
        if matches!(resolved, TypeKind::Fn { .. }) {
            return Some(DropAction::FreeClosureEnv);
        }
        if matches!(resolved, TypeKind::Dyn { .. }) {
            return Some(DropAction::DynObject);
        }
        if let TypeKind::Array { elem_ty, len } = resolved {
            let element_ty = self.resolve_type(&elem_ty.node);
            let element = self.drop_action_for_resolved_type(&element_ty)?;
            let element_slots = crate::runtime_layout::runtime_value_layout(&element_ty)
                .slot_count()
                .and_then(|slots| u8::try_from(slots).ok())?;
            return Some(DropAction::FixedArray {
                len: u8::try_from(*len).ok()?,
                element_slots,
                element: Box::new(element),
            });
        }
        let TypeKind::Named { name, type_args } = resolved else {
            return None;
        };
        if let Some(action) = self.contiguous_element_drop_action(name, type_args) {
            return Some(action);
        }
        if let Some(hook) = self.consuming_drop_hook(name, type_args) {
            return Some(DropAction::Call(hook));
        }
        // An enum value owns its storage shell and its active payload; a
        // consuming `match` moves payloads out before releasing the shell.
        if self.enum_defs.contains_key(name.as_str()) {
            return Some(
                self.enum_drop_action(name, type_args, &mut HashSet::new())
                    .unwrap_or(DropAction::ReleaseStorage),
            );
        }
        self.structural_drop_action_for_named(&name, &type_args, &mut HashSet::new())
    }

    fn consuming_drop_hook(&self, name: &str, type_args: &[Type]) -> Option<String> {
        let base = format!("{}.free", name);
        if !type_args.is_empty() {
            let type_kinds: Vec<TypeKind> = type_args.iter().map(|t| t.node.clone()).collect();
            let mangled = crate::semantic::typecheck::mangle_monomorphized(&base, &type_kinds);
            if self.has_consuming_drop_hook(&base, &mangled) && self.fn_index.contains_key(&mangled)
            {
                return Some(mangled);
            }
            if self.has_consuming_drop_hook(&base, &mangled) && self.fn_index.contains_key(&base) {
                return Some(base);
            }
        }
        if type_args.is_empty() && self.consuming_receiver_methods.contains(&base) {
            if self.fn_index.contains_key(&base) {
                return Some(base);
            }
            // Destructor roots follow live types (`live_type_names`); a miss
            // must not silently skip the hook.
            self.resolution_errors.borrow_mut().push(format!(
                "internal codegen error: destructor `{base}` is needed but was not compiled"
            ));
        }
        None
    }

    fn contiguous_element_drop_action(&self, name: &str, type_args: &[Type]) -> Option<DropAction> {
        let metadata = self.contiguous_element_containers.get(name)?;
        let element_ty = type_args.get(metadata.element_param_index)?;
        let concrete_element = self.resolve_type(&element_ty.node);
        let element_slots = crate::runtime_layout::runtime_value_layout(&concrete_element)
            .slot_count()
            .and_then(|slots| u8::try_from(slots).ok())?;
        let base_release = format!("{name}.free");
        if !self.consuming_receiver_methods.contains(&base_release) {
            return None;
        }
        let has_unresolved_type_arg = type_args
            .iter()
            .any(|argument| self.mentions_unresolved_param(&argument.node));
        let release = if type_args.is_empty() || has_unresolved_type_arg {
            base_release
        } else {
            let args = type_args
                .iter()
                .map(|arg| arg.node.clone())
                .collect::<Vec<_>>();
            let specialized =
                crate::semantic::typecheck::mangle_monomorphized(&base_release, &args);
            if self.fn_index.contains_key(&specialized) {
                specialized
            } else {
                return Some(DropAction::UnsupportedContiguousRelease {
                    container: name.to_string(),
                    release: specialized,
                });
            }
        };
        let element_action = self.drop_action_for_type(&concrete_element);
        // Generic template chunks are emitted before a concrete element is
        // known and are never a valid fallback for a concrete cleanup call.
        // Their specialized copies resolve `T` and revisit this action.
        if element_action.is_none()
            && !self.mentions_unresolved_param(&concrete_element)
            && self.type_requires_structural_drop(&concrete_element)
        {
            return Some(DropAction::UnsupportedContiguousElement {
                container: name.to_string(),
                element: concrete_element,
            });
        }
        Some(DropAction::ContiguousElements {
            pointer_offset: metadata.pointer_offset,
            length_offset: metadata.length_offset,
            element_slots,
            element_action: element_action.map(Box::new),
            release,
        })
    }

    fn mentions_unresolved_param(&self, ty: &TypeKind) -> bool {
        let declared = |name: &str| {
            self.struct_defs.contains_key(name)
                || self.enum_defs.contains_key(name)
                || self.type_aliases.contains_key(name)
        };
        type_kind_mentions_unresolved_param_with(ty, &declared)
    }

    fn has_consuming_drop_hook(&self, base: &str, resolved_name: &str) -> bool {
        self.consuming_receiver_methods.contains(resolved_name)
            || self.consuming_receiver_methods.contains(base)
            || self
                .consuming_receiver_methods
                .iter()
                .any(|registered| registered.starts_with(&format!("{base}<")))
    }

    fn structural_drop_action_for_named(
        &self,
        name: &str,
        type_args: &[Type],
        visiting: &mut HashSet<String>,
    ) -> Option<DropAction> {
        // Generic containers, C-layout values, and recursive aggregates need
        // dedicated layout/ownership machinery. This first slice is only for
        // ordinary acyclic source structs whose fields can already be dropped
        // through a terminal consuming hook or the same structural rule.
        // Concrete generic structs substitute their arguments into the field
        // types; templates with unresolved parameters stay out.
        if type_args
            .iter()
            .any(|argument| self.mentions_unresolved_param(&argument.node))
            || self.repr_c_structs.contains(name)
        {
            return None;
        }
        if !visiting.insert(name.to_string()) {
            return Some(recursive_drop(name, type_args));
        }
        let substitution: HashMap<String, TypeKind> = self
            .struct_generic_params
            .get(name)
            .into_iter()
            .flatten()
            .cloned()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        if substitution.len() != type_args.len() {
            visiting.remove(name);
            return None;
        }
        let Some(fields) = self.struct_defs.get(name) else {
            visiting.remove(name);
            return None;
        };
        let offsets = self.struct_offsets_for(name, type_args);
        if offsets.is_empty() && !fields.is_empty() {
            visiting.remove(name);
            return None;
        }

        let mut drops = Vec::new();
        for (field_name, field_ty) in fields.iter().rev() {
            let resolved = self.resolve_type(&crate::semantic::typecheck::substitute_type_kind(
                field_ty,
                &substitution,
            ));
            match self.structural_field_drop_action(&resolved, visiting) {
                Some(action) => {
                    let offset = offsets
                        .iter()
                        .find_map(|(candidate, offset)| {
                            (candidate == field_name).then_some(*offset)
                        })
                        .and_then(|offset| u16::try_from(offset).ok())?;
                    drops.push(StructuralFieldDrop {
                        offset,
                        action: Box::new(action),
                    });
                }
                None if self.type_requires_structural_drop(&resolved) => {
                    visiting.remove(name);
                    return None;
                }
                None => {}
            }
        }
        visiting.remove(name);
        // Even a struct without droppable fields owns its storage shell.
        Some(DropAction::Structural(drops))
    }

    /// Drop glue for an enum: the active variant's owned payload slots, then
    /// the storage shell. `None` when a payload needs destruction this slice
    /// cannot express (unresolved generics, recursion); the caller then keeps
    /// the shell-only release.
    fn enum_drop_action(
        &self,
        name: &str,
        type_args: &[Type],
        visiting: &mut HashSet<String>,
    ) -> Option<DropAction> {
        // Recursion is detected per instantiation: `Option[Option[Res]]`
        // nests two different types.
        let key = TypeKind::Named {
            name: name.to_string(),
            type_args: type_args.to_vec(),
        }
        .to_string();
        if type_args
            .iter()
            .any(|argument| self.mentions_unresolved_param(&argument.node))
        {
            return None;
        }
        if !visiting.insert(key.clone()) {
            // A nested occurrence of an enum being described recurses
            // through a generated drop function.
            return Some(recursive_drop(name, type_args));
        }
        let result = self.enum_variant_drops(name, type_args, visiting);
        visiting.remove(&key);
        let variants = result?;
        Some(if variants.is_empty() {
            DropAction::ReleaseStorage
        } else {
            DropAction::EnumPayloads(variants)
        })
    }

    fn enum_variant_drops(
        &self,
        name: &str,
        type_args: &[Type],
        visiting: &mut HashSet<String>,
    ) -> Option<Vec<EnumVariantDrop>> {
        let (generic_params, payloads) = self.enum_payloads.get(name)?;
        if generic_params.len() != type_args.len() {
            return None;
        }
        let substitution: HashMap<String, TypeKind> = generic_params
            .iter()
            .cloned()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        let mut variants = Vec::new();
        for (tag, fields) in payloads.iter().enumerate() {
            let mut drops = Vec::new();
            let mut offset = ENUM_PAYLOAD_OFFSET;
            for field_ty in fields {
                let resolved = self.resolve_type(&crate::semantic::typecheck::substitute_type_kind(
                    field_ty,
                    &substitution,
                ));
                let at = offset;
                let slots = crate::runtime_layout::runtime_value_layout(&resolved)
                    .slot_count()
                    .unwrap_or(1)
                    .max(1);
                offset = offset.checked_add(u16::try_from(slots * 8).ok()?)?;
                match self.structural_field_drop_action(&resolved, visiting) {
                    Some(action) => drops.push(StructuralFieldDrop {
                        offset: at,
                        action: Box::new(action),
                    }),
                    None if self.type_requires_structural_drop(&resolved) => return None,
                    None => {}
                }
            }
            if !drops.is_empty() {
                variants.push(EnumVariantDrop {
                    tag: u16::try_from(tag).ok()?,
                    payloads: drops,
                });
            }
        }
        Some(variants)
    }

    fn structural_field_drop_action(
        &self,
        ty: &TypeKind,
        visiting: &mut HashSet<String>,
    ) -> Option<DropAction> {
        let resolved = self.resolve_type(ty);
        // A closure field or payload owns its environment (plan item 39).
        if matches!(resolved, TypeKind::Fn { .. }) {
            return Some(DropAction::FreeClosureEnv);
        }
        if matches!(resolved, TypeKind::Dyn { .. }) {
            return Some(DropAction::DynObject);
        }
        // A fixed array of owning elements stored inline in the aggregate:
        // destroy each element in place (plan C1).
        if let TypeKind::Array { elem_ty, len } = &resolved {
            let element_ty = self.resolve_type(&elem_ty.node);
            let element = self.structural_field_drop_action(&element_ty, visiting)?;
            let element_slots = crate::runtime_layout::runtime_value_layout(&element_ty)
                .slot_count()
                .and_then(|slots| u8::try_from(slots).ok())?;
            return Some(DropAction::FixedArray {
                len: u8::try_from(*len).ok()?,
                element_slots,
                element: Box::new(element),
            });
        }
        let TypeKind::Named { name, type_args } = resolved else {
            return None;
        };
        if self.repr_c_structs.contains(&name) {
            return None;
        }
        if let Some(action) = self.contiguous_element_drop_action(&name, &type_args) {
            return Some(action);
        }
        if let Some(hook) = self.consuming_drop_hook(&name, &type_args) {
            return Some(DropAction::Call(hook));
        }
        if self.enum_defs.contains_key(name.as_str()) {
            return self.enum_drop_action(&name, &type_args, visiting);
        }
        self.structural_drop_action_for_named(&name, &type_args, visiting)
    }

    fn type_requires_structural_drop(&self, ty: &TypeKind) -> bool {
        match self.resolve_type(ty) {
            // A fixed array of Plain elements is itself Plain: releasing an
            // owning contiguous container needs to free its backing storage,
            // but must not demand destructor glue for every integer slot.
            // Arrays containing owned elements still fail closed until
            // recursive element drop is supported by codegen.
            TypeKind::Array { elem_ty, .. } => self.type_requires_structural_drop(&elem_ty.node),
            // A `[T]` slice is a read-only view (address and length): it
            // owns nothing (D-046).
            TypeKind::Named { .. }
            | TypeKind::Fn { .. }
            | TypeKind::Dyn { .. }
            | TypeKind::FlexibleArray { .. } => true,
            _ => false,
        }
    }

    fn register_drop_action(&mut self, name: &str, reg: u8, action: DropAction, initialized: bool) {
        let guard = self
            .reserved_drop_guard
            .take()
            .unwrap_or_else(|| self.alloc_reg());
        self.chunk
            .emit(ri16(Opcode::MovI, guard, u16::from(initialized)));
        if let Some(scope) = self.drop_scopes.last_mut() {
            scope.push(DropLocal {
                name: name.to_string(),
                reg,
                action,
                initialized: guard,
            });
        }
        self.refresh_pad();
    }

    fn register_drop_local(&mut self, name: &str, reg: u8, ty: Option<TypeKind>) {
        if let Some(action) = ty.as_ref().and_then(|ty| self.drop_action_for_type(ty)) {
            self.register_drop_action(name, reg, action, true);
        }
    }

    fn register_uninitialized_drop_local(&mut self, name: &str, reg: u8, ty: Option<TypeKind>) {
        if let Some(action) = ty.as_ref().and_then(|ty| self.drop_action_for_type(ty)) {
            self.register_drop_action(name, reg, action, false);
        }
    }

    fn drop_local(&self, name: &str) -> Option<&DropLocal> {
        let reg = self.regs.get(name)?;
        self.drop_scopes
            .iter()
            .rev()
            .flat_map(|scope| scope.iter().rev())
            .find(|local| local.name == name && local.reg == *reg)
    }

    fn deactivate_drop_local(&mut self, name: &str) {
        if let Some(local) = self.drop_local(name) {
            let guard = local.initialized;
            self.chunk.emit(ri16(Opcode::MovI, guard, 0));
        }
    }

    fn reactivate_drop_local(&mut self, name: &str) {
        if let Some(local) = self.drop_local(name) {
            let guard = local.initialized;
            self.chunk.emit(ri16(Opcode::MovI, guard, 1));
        }
    }

    fn drop_local_now(&mut self, name: &str) {
        if let Some(local) = self.drop_local(name).cloned() {
            let action = local.action.clone();
            self.emit_guarded_local_drop(&local, action);
        }
    }

    fn emit_guarded_local_drop(&mut self, local: &DropLocal, action: DropAction) {
        self.emit_guarded_local_drop_with(local, action, true);
    }

    /// `run_hook` is false when the caller has just moved a field out of the
    /// local itself (a returned receiver field), so its `free` hook must not
    /// run whatever the mask says.
    fn emit_guarded_local_drop_with(&mut self, local: &DropLocal, action: DropAction, run_hook: bool) {
        let empty = self.chunk.emit(ri16(Opcode::Jz, local.initialized, 0));
        let hook = self.hook_unless_moved.get(&local.initialized).cloned();
        match (&local.action, action, hook) {
            (DropAction::Structural(_), _, Some(hook))
                if run_hook && !self.field_moved_guards.contains(&local.initialized) =>
            {
                // Nothing has moved out of the receiver on any path so far.
                self.chunk.emit(ri16(Opcode::MovI, local.initialized, 0));
                self.emit_drop_action(local.reg, DropAction::Call(hook));
            }
            (DropAction::Structural(declared), DropAction::Structural(fields), Some(hook))
                if run_hook =>
            {
                // Mask 1 (live, nothing moved) runs the hook; any moved bit
                // destroys the remaining fields instead.
                let mask = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Mov, mask, local.initialized, 0));
                self.chunk.emit(ri16(Opcode::MovI, local.initialized, 0));
                let one = self.alloc_reg();
                self.chunk.emit(ri16(Opcode::MovI, one, 1));
                self.chunk.emit(rrr(Opcode::Cmp, 0, mask, one));
                let moved = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
                self.emit_drop_action(local.reg, DropAction::Call(hook));
                let done = self.chunk.emit(ri16(Opcode::Jmp, 0, 0));
                self.chunk.patch_jump(moved, self.chunk.len() as u16);
                let bits = structural_bit_paths(declared);
                self.emit_masked_structural_drop(local.reg, &fields, &[], &bits, mask);
                self.chunk.patch_jump(done, self.chunk.len() as u16);
            }
            // Skip each element whose moved bit is set (D-048).
            (DropAction::FixedArray { .. }, DropAction::FixedArray { len, element_slots, element }, _)
                if self.field_moved_guards.contains(&local.initialized) =>
            {
                let mask = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Mov, mask, local.initialized, 0));
                self.chunk.emit(ri16(Opcode::MovI, local.initialized, 0));
                let bit = self.alloc_reg();
                let shift = self.alloc_reg();
                for index in 0..len {
                    let Some(slot) = (index as usize)
                        .checked_mul(element_slots as usize)
                        .and_then(|offset| u8::try_from(local.reg as usize + offset).ok())
                    else {
                        self.codegen_error.get_or_insert_with(|| {
                            "fixed array exceeds the 255-register QZI block limit".to_string()
                        });
                        break;
                    };
                    self.chunk.emit(ri16(Opcode::MovI, bit, 1));
                    self.chunk.emit(ri16(Opcode::MovI, shift, (index as u16) + 1));
                    self.chunk.emit(rrr(Opcode::Shl, bit, bit, shift));
                    self.chunk.emit(rrr(Opcode::And, bit, bit, mask));
                    let moved = self.chunk.emit(ri16(Opcode::Jnz, bit, 0));
                    self.emit_drop_action(slot, (*element).clone());
                    self.chunk.patch_jump(moved, self.chunk.len() as u16);
                }
            }
            (DropAction::Structural(declared), DropAction::Structural(fields), _)
                if self.field_moved_guards.contains(&local.initialized) =>
            {
                // Skip each field whose moved bit (see
                // `move_field_out_of_local`) is set.
                let mask = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Mov, mask, local.initialized, 0));
                self.chunk.emit(ri16(Opcode::MovI, local.initialized, 0));
                let bits = structural_bit_paths(declared);
                self.emit_masked_structural_drop(local.reg, &fields, &[], &bits, mask);
            }
            (_, action, _) => {
                self.chunk.emit(ri16(Opcode::MovI, local.initialized, 0));
                self.emit_drop_action(local.reg, action);
            }
        }
        self.chunk.patch_jump(empty, self.chunk.len() as u16);
    }

    /// Destroy `fields` of the struct in `reg` (at nested `prefix`), skipping
    /// those whose bit in `mask` marks them moved, then release its storage.
    fn emit_masked_structural_drop(
        &mut self,
        reg: u8,
        fields: &[StructuralFieldDrop],
        prefix: &[u16],
        bits: &[Vec<u16>],
        mask: u8,
    ) {
        for field in fields {
            let mut path = prefix.to_vec();
            path.push(field.offset);
            let Some(index) = bits.iter().position(|bit_path| *bit_path == path) else {
                continue;
            };
            let bit = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, bit, 1));
            let shift = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, shift, (index + 1) as u16));
            self.chunk.emit(rrr(Opcode::Shl, bit, bit, shift));
            self.chunk.emit(rrr(Opcode::And, bit, bit, mask));
            let moved = self.chunk.emit(ri16(Opcode::Jnz, bit, 0));
            let field_reg = self.emit_inline_load(reg, field.offset, field.action.inline_slots());
            match field.action.as_ref() {
                DropAction::Structural(nested) => {
                    let nested = nested.clone();
                    self.emit_masked_structural_drop(field_reg, &nested, &path, bits, mask);
                }
                action => self.emit_drop_action(field_reg, action.clone()),
            }
            self.chunk.patch_jump(moved, self.chunk.len() as u16);
        }
        self.emit_drop_action(reg, DropAction::ReleaseStorage);
    }

    /// Emit (once) the drop function of a recursive enum: `fn(value)` that
    /// destroys the active payload, calling itself for nested values.
    /// How a trait object of concrete type `ty` destroys its value. Values
    /// that own only their storage use a sentinel instead of generated glue,
    /// which keeps their callers' codegen units cacheable.
    fn dyn_destroy(&mut self, ty: &TypeKind) -> DynDestroy {
        let Some(action) = self.drop_action_for_type(ty) else {
            return DynDestroy::Nothing;
        };
        if matches!(&action, DropAction::ReleaseStorage)
            || matches!(&action, DropAction::Structural(fields) if fields.is_empty())
        {
            return DynDestroy::Storage;
        }
        // Escape every other character so distinct types never share glue
        // (`m.Res` and `m_Res`, `A[B_C]` and `A[B][C]`).
        let suffix: String = ty
            .to_string()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_string()
                } else {
                    format!("_{:x}_", c as u32)
                }
            })
            .collect();
        let glue = format!("__quazi_drop_dyn_{suffix}");
        if self.generating_drop_glue.contains(&glue)
            || self.output_chunks.iter().any(|chunk| chunk.name == glue)
        {
            return DynDestroy::Glue(glue);
        }
        self.generating_drop_glue.insert(glue.clone());
        let saved_chunk = std::mem::replace(&mut self.chunk, Chunk::with_params(&glue, 1));
        let saved_next = self.next_reg;
        let saved_high = self.reg_high_water;
        // Glue is a separate function: the caller's per-expression owner
        // slots must not leak into it.
        let saved_expression = self.take_expression_state();
        self.next_reg = 0;
        self.reg_high_water = 0;
        let value = self.alloc_reg();
        self.emit_drop_action(value, action);
        self.chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        self.chunk.reg_count = self.next_reg.max(self.reg_high_water).min(u8::MAX as u16) as u8;
        let glue_chunk = std::mem::replace(&mut self.chunk, saved_chunk);
        self.next_reg = saved_next;
        self.reg_high_water = saved_high;
        self.restore_expression_state(saved_expression);
        self.output_chunks.push(glue_chunk);
        DynDestroy::Glue(glue)
    }

    fn ensure_recursive_drop_glue(&mut self, glue: &str, ty: &TypeKind) {
        if self.generating_drop_glue.contains(glue)
            || self.output_chunks.iter().any(|chunk| chunk.name == glue)
        {
            return;
        }
        let TypeKind::Named { name, type_args } = ty else {
            return;
        };
        self.generating_drop_glue.insert(glue.to_string());
        // Emit the body into a fresh chunk with its own registers.
        let saved_chunk = std::mem::replace(&mut self.chunk, Chunk::with_params(glue, 1));
        let saved_next = self.next_reg;
        let saved_high = self.reg_high_water;
        // Glue is a separate function: the caller's per-expression owner
        // slots must not leak into it.
        let saved_expression = self.take_expression_state();
        self.next_reg = 0;
        self.reg_high_water = 0;
        let value = self.alloc_reg();
        let mut visiting = HashSet::new();
        let action = if self.enum_defs.contains_key(name.as_str()) {
            self.enum_drop_action(name, type_args, &mut visiting)
        } else {
            self.structural_drop_action_for_named(name, type_args, &mut visiting)
        };
        match action {
            Some(action) => self.emit_drop_action(value, action),
            None => self.emit_drop_action(value, DropAction::ReleaseStorage),
        }
        self.chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        self.chunk.reg_count = self.next_reg.max(self.reg_high_water).min(u8::MAX as u16) as u8;
        let glue_chunk = std::mem::replace(&mut self.chunk, saved_chunk);
        self.next_reg = saved_next;
        self.reg_high_water = saved_high;
        self.restore_expression_state(saved_expression);
        self.output_chunks.push(glue_chunk);
    }

    fn take_expression_state(&mut self) -> (usize, HashSet<(usize, usize)>, Vec<ExpressionTemporary>) {
        (
            std::mem::take(&mut self.expression_depth),
            std::mem::take(&mut self.pending_consumption),
            std::mem::take(&mut self.expression_temporaries),
        )
    }

    /// Point the calls emitted from now on at the cleanup pad for the drop
    /// locals and expression temporaries live now (D-041).
    fn refresh_pad(&mut self) {
        if self.chunk.pad_tracking.is_none() {
            return;
        }
        let entries: Vec<PadEntry> = self
            .drop_scopes
            .iter()
            .flatten()
            .cloned()
            .map(PadEntry::Local)
            .chain(self.expression_temporaries.iter().cloned().map(PadEntry::Temporary))
            .collect();
        let mut node = None;
        for entry in entries {
            let key = match &entry {
                PadEntry::Local(local) => (true, local.reg, local.initialized, format!("{:?}", local.action)),
                PadEntry::Temporary(temp) => (false, temp.slot, 0, format!("{:?}", temp.action)),
            };
            node = Some(*self.pad_node_keys.entry((node, key)).or_insert_with(|| {
                self.pad_nodes.push((node, entry));
                self.pad_nodes.len() - 1
            }));
        }
        if let Some(tracking) = self.chunk.pad_tracking.as_mut() {
            tracking.current = node;
        }
    }

    /// Emit the cleanup pads after the body and patch the `SetPad`
    /// placeholders. Each node is `PadBegin`, the destruction of its owner
    /// (an initialized local or a produced temporary), then a jump to its
    /// parent's destruction, or `PadEnd` at a root. Pads run during an
    /// isolated panic, after the body is over, with this frame's registers.
    fn emit_cleanup_pads(&mut self) {
        let Some(tracking) = self.chunk.pad_tracking.take() else {
            return;
        };
        if tracking.sites.iter().all(|(_, state)| state.is_none()) {
            for (at, _) in tracking.sites {
                self.chunk.code[at] = crate::bytecode::Instruction::nop();
            }
            return;
        }
        let nodes = std::mem::take(&mut self.pad_nodes);
        // Scratch registers may reuse every number except the frame
        // registers the pads read; a trial emission counts them.
        // A multi-slot owner (a fixed array) occupies every register of its
        // block: scratch code must not overwrite a later element before it
        // is destroyed (it crashed with `[Tok; 2]`).
        let slots = |action: &DropAction, first: u8| {
            (0..action.inline_slots()).filter_map(move |offset| u8::try_from(first as usize + offset).ok())
        };
        let inputs: HashSet<u8> = nodes
            .iter()
            .flat_map(|(_, entry)| match entry {
                PadEntry::Local(local) => slots(&local.action, local.reg)
                    .chain(std::iter::once(local.initialized))
                    .chain(local.action.extra_inputs())
                    .collect::<Vec<_>>(),
                PadEntry::Temporary(temp) => slots(&temp.action, temp.slot).chain(temp.action.extra_inputs()).collect(),
            })
            .collect();
        let high_water = self.next_reg.max(self.reg_high_water);
        let code_mark = self.chunk.code.len();
        let blocks_mark = self.chunk.reserved_blocks.len();
        let water = std::mem::take(&mut self.reg_high_water);
        let targeted: HashSet<usize> = tracking.sites.iter().filter_map(|(_, state)| *state).collect();
        self.emit_pad_nodes(&nodes, &targeted, 0);
        let used = self.reg_high_water.max(self.next_reg);
        self.chunk.code.truncate(code_mark);
        self.chunk.reserved_blocks.truncate(blocks_mark);
        let base = (0..=u8::MAX as u16)
            .find(|base| {
                base + used <= u8::MAX as u16
                    && (*base..base + used).all(|register| !inputs.contains(&(register as u8)))
            })
            .unwrap_or(high_water);
        self.reg_high_water = water;
        let starts = self.emit_pad_nodes(&nodes, &targeted, base);
        self.reg_high_water = self.reg_high_water.max(self.next_reg).max(high_water);
        self.next_reg = high_water;
        for (at, state) in tracking.sites {
            let target = state.map_or(crate::bytecode::chunk::NO_PAD, |state| starts[state] as u16);
            self.chunk.code[at] = ri16(Opcode::SetPad, 0, target);
        }
    }

    /// Shared out-of-line destruction for a pad node's owner (D-041): one
    /// glue function per distinct single-slot action in the program, so a
    /// node is a guarded call. `None` keeps the action inline (a hook call
    /// or a storage release is already one instruction sequence).
    fn pad_drop_glue(&mut self, action: &DropAction) -> Option<String> {
        // A variadic tail also reads its frame's length and consumed index:
        // it stays inline.
        if action.inline_slots() != 1
            || matches!(action, DropAction::Call(_) | DropAction::ReleaseStorage | DropAction::VariadicTail { .. })
        {
            return None;
        }
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{action:?}").hash(&mut hasher);
        let glue = format!("__quazi_pad_drop_{:016x}", hasher.finish());
        debug_assert!(is_pad_drop_glue(&glue));
        if self.generating_drop_glue.contains(&glue) || self.output_chunks.iter().any(|chunk| chunk.name == glue) {
            return Some(glue);
        }
        self.generating_drop_glue.insert(glue.clone());
        let saved_chunk = std::mem::replace(&mut self.chunk, Chunk::with_params(&glue, 1));
        let saved_next = self.next_reg;
        let saved_high = self.reg_high_water;
        let saved_expression = self.take_expression_state();
        self.next_reg = 0;
        self.reg_high_water = 0;
        let value = self.alloc_reg();
        self.emit_drop_action(value, action.clone());
        self.chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        self.chunk.reg_count = self.next_reg.max(self.reg_high_water).min(u8::MAX as u16) as u8;
        let glue_chunk = std::mem::replace(&mut self.chunk, saved_chunk);
        self.next_reg = saved_next;
        self.reg_high_water = saved_high;
        self.restore_expression_state(saved_expression);
        self.output_chunks.push(glue_chunk);
        Some(glue)
    }

    fn emit_glue_call(&mut self, glue: &str, value: u8) {
        let address = self.alloc_reg();
        let constant = self.chunk.add_constant(ConstPoolEntry::FnAddr(glue.to_string()));
        self.chunk.emit(ri16(Opcode::MovConst, address, constant));
        let ignored = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::CallArg, value, 0, 0));
        self.chunk.emit(rrr(Opcode::CallReg, ignored, address, 0));
    }

    /// Emit pad nodes (parents first) with scratch registers from `base`;
    /// returns each node's `PadBegin` index.
    fn emit_pad_nodes(&mut self, nodes: &[(Option<usize>, PadEntry)], targeted: &HashSet<usize>, base: u16) -> Vec<usize> {
        let mut starts = Vec::with_capacity(nodes.len());
        let mut bodies: Vec<u16> = Vec::with_capacity(nodes.len());
        for (index, (parent, entry)) in nodes.iter().enumerate() {
            self.next_reg = base;
            starts.push(self.chunk.len());
            // Only an entry the unwinder calls needs the marker; the first
            // one also marks where the pad area starts.
            if index == 0 || targeted.contains(&index) {
                self.chunk.emit(rrr(Opcode::PadBegin, 0, 0, 0));
            }
            bodies.push(self.chunk.len() as u16);
            match entry {
                // Masked structural drops (hooks, moved fields) read their
                // guard's bits and stay inline; others share drop glue.
                // A pad runs once for an abandoned frame: guards and slots
                // need no clearing.
                PadEntry::Local(local)
                    if !self.hook_unless_moved.contains_key(&local.initialized)
                        && !self.field_moved_guards.contains(&local.initialized) =>
                {
                    let empty = self.chunk.emit(ri16(Opcode::Jz, local.initialized, 0));
                    match self.pad_drop_glue(&local.action) {
                        Some(glue) => self.emit_glue_call(&glue, local.reg),
                        None => self.emit_drop_action(local.reg, local.action.clone()),
                    }
                    self.chunk.patch_jump(empty, self.chunk.len() as u16);
                }
                PadEntry::Local(local) => self.emit_guarded_local_drop(local, local.action.clone()),
                PadEntry::Temporary(temp) => {
                    let empty = self.chunk.emit(ri16(Opcode::Jz, temp.slot, 0));
                    match self.pad_drop_glue(&temp.action) {
                        Some(glue) => self.emit_glue_call(&glue, temp.slot),
                        None => self.emit_drop_action(temp.slot, temp.action.clone()),
                    }
                    self.chunk.patch_jump(empty, self.chunk.len() as u16);
                }
            }
            self.reg_high_water = self.reg_high_water.max(self.next_reg);
            match parent {
                Some(parent) => {
                    self.chunk.emit(ri16(Opcode::Jmp, 0, bodies[*parent]));
                }
                None => {
                    self.chunk.emit(rrr(Opcode::PadEnd, 0, 0, 0));
                }
            }
        }
        starts
    }

    fn restore_expression_state(
        &mut self,
        (depth, pending, temporaries): (usize, HashSet<(usize, usize)>, Vec<ExpressionTemporary>),
    ) {
        self.expression_depth = depth;
        self.pending_consumption = pending;
        self.expression_temporaries = temporaries;
        self.refresh_pad();
    }

    fn emit_drop_action(&mut self, reg: u8, action: DropAction) {
        // Destruction runs on a path of its own: a pending temporary that
        // took the value of a destroyed local keeps it (plan C20ia:
        // `(match o { Some(s): s, .. }).len()` lost the string).
        let destroying = std::mem::replace(&mut self.destroying, true);
        self.emit_drop_steps(reg, action);
        self.destroying = destroying;
    }

    fn emit_drop_steps(&mut self, reg: u8, action: DropAction) {
        match action {
            DropAction::VariadicTail {
                length,
                consumed,
                element_slots,
                element,
            } => {
                let index = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Mov, index, consumed, 0));
                let top = self.chunk.len() as u16;
                self.chunk.emit(rrr(Opcode::Cmp, 0, index, length));
                let exit = self.chunk.emit(ri16(Opcode::Jge, 0, 0));
                let value = self.reserve_reg_block(usize::from(element_slots.max(1)));
                self.emit_block_element_load(reg, index, usize::from(element_slots.max(1)), value);
                self.emit_drop_action(value, *element);
                self.chunk.emit(rrr(Opcode::Inc, index, index, 0));
                self.chunk.emit(ri16(Opcode::Jmp, 0, top));
                let end = self.chunk.len() as u16;
                self.chunk.patch_jump(exit, end);
            }
            DropAction::FixedArray {
                len,
                element_slots,
                element,
            } => {
                for index in 0..len {
                    let Some(slot) = (index as usize)
                        .checked_mul(element_slots as usize)
                        .and_then(|offset| u8::try_from(reg as usize + offset).ok())
                    else {
                        self.codegen_error.get_or_insert_with(|| {
                            "fixed array exceeds the 255-register QZI block limit".to_string()
                        });
                        return;
                    };
                    self.emit_drop_action(slot, (*element).clone());
                }
            }
            DropAction::ReleaseStorage => {
                let argument = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Mov, argument, reg, 0));
                let mut release = ri16(Opcode::Intrinsic, argument, 4);
                release.flags = 1;
                self.chunk.emit(release);
            }
            DropAction::Call(drop_fn) => {
                let dst = self.alloc_reg();
                self.emit_call_by_name(&drop_fn, &[reg], dst);
            }
            DropAction::Structural(fields) => {
                for field in fields {
                    let field_reg = self.emit_inline_load(reg, field.offset, field.action.inline_slots());
                    self.emit_drop_action(field_reg, *field.action);
                }
                self.emit_drop_action(reg, DropAction::ReleaseStorage);
            }
            DropAction::UnsupportedContiguousElement { container, element } => {
                self.codegen_error.get_or_insert_with(|| {
                    format!(
                        "cannot destroy `{container}[{element}]`: its element type has no supported recursive destruction action"
                    )
                });
            }
            DropAction::UnsupportedContiguousRelease { container, release } => {
                self.codegen_error.get_or_insert_with(|| {
                    format!(
                        "cannot destroy `{container}`: required specialized storage-release hook `{release}` is unavailable"
                    )
                });
            }
            DropAction::ContiguousElements {
                pointer_offset,
                length_offset,
                element_slots,
                element_action,
                release,
            } => {
                let pointer = self.alloc_reg();
                self.chunk.emit(field_load(pointer, reg, pointer_offset));
                // A zero-sized element (`[String; 0]`) owns nothing and has no
                // storage to read: `flags = 0` would load a word (plan C20ea).
                if let Some(element_action) = element_action.filter(|_| element_slots > 0) {
                    let length = self.alloc_reg();
                    self.chunk.emit(field_load(length, reg, length_offset));
                    let index = self.alloc_reg();
                    self.chunk.emit(rrr(Opcode::Mov, index, length, 0));
                    let zero = self.alloc_reg();
                    self.chunk.emit(ri16(Opcode::MovI, zero, 0));
                    let loop_top = self.chunk.len() as u16;
                    self.chunk.emit(rrr(Opcode::Cmp, 0, index, zero));
                    let loop_exit = self.chunk.emit(ri16(Opcode::Jle, 0, 0));
                    self.chunk.emit(rrr(Opcode::Dec, index, index, 0));
                    let element = self.reserve_reg_block(element_slots as usize);
                    let load_destination = if element_slots > 1 {
                        let element_ptr = self.alloc_reg();
                        self.chunk
                            .emit(mem_lea_block(element, element_ptr, 0, element_slots));
                        element_ptr
                    } else {
                        element
                    };
                    let mut load = rrr(Opcode::ArrayLoad, load_destination, pointer, index);
                    load.flags = element_slots;
                    self.chunk.emit(load);
                    self.emit_drop_action(element, *element_action);
                    self.chunk.emit(ri16(Opcode::Jmp, 0, loop_top));
                    let exit = self.chunk.len() as u16;
                    self.chunk.patch_jump(loop_exit, exit);
                }
                let dst = self.alloc_reg();
                self.emit_call_by_name(&release, &[reg], dst);
            }
            DropAction::FreeClosureEnv => {
                // Destroy owned captures through the environment's drop
                // function, when it has one, then the environment itself.
                let glue = self.alloc_reg();
                self.chunk.emit(field_load(glue, reg, CLOSURE_DROP_OFFSET));
                let zero = self.alloc_reg();
                self.chunk.emit(ri16(Opcode::MovI, zero, 0));
                self.chunk.emit(rrr(Opcode::Cmp, 0, glue, zero));
                let skip = self.chunk.emit(ri16(Opcode::Je, 0, 0));
                let ignored = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::CallArg, reg, 0, 0));
                self.chunk.emit(rrr(Opcode::CallReg, ignored, glue, 0));
                self.chunk.patch_jump(skip, self.chunk.len() as u16);
                let mut instruction = ri16(Opcode::Intrinsic, reg, 4);
                instruction.flags = 1;
                self.chunk.emit(instruction);
            }
            DropAction::DynObject => {
                // destroy word: 0 nothing, DYN_DESTROY_STORAGE release the
                // value's storage, otherwise the address of its drop glue.
                let destroy = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::FieldLoad, destroy, reg, 16));
                let zero = self.alloc_reg();
                self.chunk.emit(ri16(Opcode::MovI, zero, 0));
                self.chunk.emit(rrr(Opcode::Cmp, 0, destroy, zero));
                let skip_nothing = self.chunk.emit(ri16(Opcode::Je, 0, 0));
                let value = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::FieldLoad, value, reg, 0));
                let storage = self.alloc_reg();
                self.chunk.emit(ri16(Opcode::MovI, storage, DYN_DESTROY_STORAGE));
                self.chunk.emit(rrr(Opcode::Cmp, 0, destroy, storage));
                let glue = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
                self.emit_drop_action(value, DropAction::ReleaseStorage);
                let skip_glue = self.chunk.emit(ri16(Opcode::Jmp, 0, 0));
                self.chunk.patch_jump(glue, self.chunk.len() as u16);
                let ignored = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::CallArg, value, 0, 0));
                self.chunk.emit(rrr(Opcode::CallReg, ignored, destroy, 0));
                self.chunk.patch_jump(skip_glue, self.chunk.len() as u16);
                self.chunk.patch_jump(skip_nothing, self.chunk.len() as u16);
                self.emit_drop_action(reg, DropAction::ReleaseStorage);
            }
            DropAction::RecursiveDrop { glue, ty } => {
                self.ensure_recursive_drop_glue(&glue, &ty);
                let address = self.alloc_reg();
                let constant = self.chunk.add_constant(ConstPoolEntry::FnAddr(glue));
                self.chunk.emit(ri16(Opcode::MovConst, address, constant));
                let ignored = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::CallArg, reg, 0, 0));
                self.chunk.emit(rrr(Opcode::CallReg, ignored, address, 0));
            }
            DropAction::EnumPayloads(variants) => {
                let disc = self.alloc_reg();
                self.chunk
                    .emit(rrr(Opcode::FieldLoad, disc, reg, ENUM_DISCRIM_OFFSET));
                let mut done = Vec::new();
                for variant in variants {
                    let tag = self.alloc_reg();
                    let encoded = self.qzi_u16(usize::from(variant.tag), "enum variant tag");
                    self.chunk.emit(ri16(Opcode::MovI, tag, encoded));
                    self.chunk.emit(rrr(Opcode::Cmp, 0, disc, tag));
                    let other = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
                    for payload in variant.payloads {
                        // An inline fixed array payload spans several words
                        // (only its first element was loaded and freed:
                        // review 2026-12-14), as for struct fields.
                        let payload_reg = self.emit_inline_load(reg, payload.offset, payload.action.inline_slots());
                        self.emit_drop_action(payload_reg, *payload.action);
                    }
                    done.push(self.chunk.emit(ri16(Opcode::Jmp, 0, 0)));
                    self.chunk.patch_jump(other, self.chunk.len() as u16);
                }
                let end = self.chunk.len() as u16;
                for jump in done {
                    self.chunk.patch_jump(jump, end);
                }
                self.emit_drop_action(reg, DropAction::ReleaseStorage);
            }
        }
    }

    /// D-015: a shared reference to one initialized element. After the
    /// bounds check, the checked dense-element address of slot `index` is the
    /// result; the caller keeps the container borrowed while it is used.
    fn emit_contiguous_element_borrow(&mut self, params: &[crate::parser::ast::Param]) {
        let Some([receiver, index]) = params.get(..2) else {
            self.codegen_error
                .get_or_insert_with(|| "invalid contiguous borrow signature".to_string());
            return;
        };
        let receiver_ty = self
            .local_types
            .get(&receiver.name)
            .map(|ty| self.resolve_type(ty));
        let Some(TypeKind::Ref { inner }) = receiver_ty else {
            self.codegen_error.get_or_insert_with(|| {
                "contiguous borrow requires a shared container receiver".to_string()
            });
            return;
        };
        let TypeKind::Named { name, type_args } = self.resolve_type(&inner.node) else {
            self.codegen_error
                .get_or_insert_with(|| "contiguous borrow receiver is not a container".to_string());
            return;
        };
        let Some(metadata) = self.contiguous_element_containers.get(&name) else {
            self.codegen_error.get_or_insert_with(|| {
                format!("`{name}` has no contiguous-element borrow contract")
            });
            return;
        };
        let Some(element_ty) = type_args.get(metadata.element_param_index) else {
            self.codegen_error.get_or_insert_with(|| {
                format!("`{name}` is missing its contiguous element type argument")
            });
            return;
        };
        let element_ty = self.resolve_type(&element_ty.node);
        let Some(element_slots) = crate::runtime_layout::runtime_value_layout(&element_ty)
            .slot_count()
            .and_then(|slots| u8::try_from(slots).ok())
            .filter(|slots| *slots > 0)
        else {
            self.codegen_error.get_or_insert_with(|| {
                format!("`{element_ty}` has no runtime layout for a contiguous borrow")
            });
            return;
        };
        let receiver_slot = self.reg_of(&receiver.name);
        let receiver_reg =
            self.aggregate_handle(receiver_slot, self.local_types.get(&receiver.name).cloned());
        let index_reg = self.reg_of(&index.name);
        let pointer = self.alloc_reg();
        let length = self.alloc_reg();
        self.chunk
            .emit(field_load(pointer, receiver_reg, metadata.pointer_offset));
        self.chunk
            .emit(field_load(length, receiver_reg, metadata.length_offset));
        self.emit_bounds_guard(index_reg, length, index.ty.span);
        let address = self.alloc_reg();
        self.chunk.emit(crate::bytecode::Instruction::new(
            Opcode::ContiguousElementAddr,
            [address, pointer, index_reg, length],
            element_slots,
        ));
        if is_string_view_type(&element_ty) {
            // A shared `&str` is the view itself (D-030): return the
            // element's words, not their address.
            let slots = element_slots as usize;
            let view = self.emit_inline_load(address, 0, slots);
            self.emit_block_copy(self.result_base_reg(), view, slots);
            let mut ret = rrr(Opcode::Ret, 0, 0, 0);
            ret.flags = element_slots;
            self.chunk.emit(ret);
            return;
        }
        if element_slots > 1 {
            // Multi-slot elements lie in ascending heap words.
            let tag = self.emit_u64_constant(1);
            self.chunk.emit(rrr(Opcode::Or, address, address, tag));
        }
        self.chunk.emit(rrr(Opcode::Mov, 0, address, 0));
        self.chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
    }

    /// Lower a compiler-validated contiguous replacement method. The contract
    /// selects its container and element through `@contiguous_elements`; no
    /// collection or method name participates in the lowering decision.
    fn emit_contiguous_element_replacement(&mut self, params: &[crate::parser::ast::Param]) {
        let Some([receiver, index, value]) = params.get(..3) else {
            self.codegen_error
                .get_or_insert_with(|| "invalid contiguous replacement signature".to_string());
            return;
        };
        let receiver_ty = self
            .local_types
            .get(&receiver.name)
            .map(|ty| self.resolve_type(ty));
        let Some(TypeKind::MutRef { inner }) = receiver_ty else {
            self.codegen_error.get_or_insert_with(|| {
                "contiguous replacement requires an exclusive container receiver".to_string()
            });
            return;
        };
        let Some(TypeKind::Named { name, type_args }) = Some(self.resolve_type(&inner.node)) else {
            self.codegen_error.get_or_insert_with(|| {
                "contiguous replacement receiver is not a container".to_string()
            });
            return;
        };
        let Some(metadata) = self.contiguous_element_containers.get(&name) else {
            self.codegen_error.get_or_insert_with(|| {
                format!("`{name}` has no contiguous-element replacement contract")
            });
            return;
        };
        let Some(element_ty) = type_args.get(metadata.element_param_index) else {
            self.codegen_error.get_or_insert_with(|| {
                format!("`{name}` is missing its contiguous element type argument")
            });
            return;
        };
        let element_ty = self.resolve_type(&element_ty.node);
        let Some(element_slots) = crate::runtime_layout::runtime_value_layout(&element_ty)
            .slot_count()
            .and_then(|slots| u8::try_from(slots).ok())
        else {
            self.codegen_error.get_or_insert_with(|| {
                format!("`{element_ty}` has no runtime layout for contiguous replacement")
            });
            return;
        };
        let receiver_slot = self.reg_of(&receiver.name);
        let receiver_reg =
            self.aggregate_handle(receiver_slot, self.local_types.get(&receiver.name).cloned());
        let index_reg = self.reg_of(&index.name);
        let value_reg = self.reg_of(&value.name);
        let pointer = self.alloc_reg();
        let length = self.alloc_reg();
        self.chunk
            .emit(field_load(pointer, receiver_reg, metadata.pointer_offset));
        self.chunk
            .emit(field_load(length, receiver_reg, metadata.length_offset));
        self.emit_bounds_guard(index_reg, length, index.ty.span);
        // A zero-sized element (`Array[void]`, plan C20ea) has no storage:
        // `flags = 0` would move one word.
        if element_slots == 0 {
            self.deactivate_drop_local(&value.name);
            self.chunk.emit(ri16(Opcode::MovI, 0, 0));
            self.chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
            return;
        }
        if let Some(action) = self.drop_action_for_type(&element_ty) {
            let old = self.reserve_reg_block(element_slots as usize);
            let destination = if element_slots > 1 {
                let old_ptr = self.alloc_reg();
                self.chunk
                    .emit(mem_lea_block(old, old_ptr, 0, element_slots));
                old_ptr
            } else {
                old
            };
            let mut load = rrr(Opcode::ArrayLoad, destination, pointer, index_reg);
            load.flags = element_slots;
            self.chunk.emit(load);
            self.emit_drop_action(old, action);
        }
        let mut store = rrr(Opcode::ArrayStore, value_reg, pointer, index_reg);
        store.flags = element_slots;
        self.chunk.emit(store);
        // The new element owner now lives in the initialized container slot;
        // its incoming parameter must not be cleaned up again on return.
        self.deactivate_drop_local(&value.name);
        self.chunk.emit(ri16(Opcode::MovI, 0, 0));
        self.chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
    }

    /// Remove one initialized contiguous element by transferring its owner to
    /// the result, shifting the remaining raw slots left, and shortening the
    /// live range. The shifted tail is deliberately not dropped: its old final
    /// physical slot is outside the new `[0, len)` ownership range.
    fn emit_contiguous_element_removal(&mut self, params: &[crate::parser::ast::Param]) {
        if params.len() != 2 {
            self.codegen_error
                .get_or_insert_with(|| "invalid contiguous removal signature".to_string());
            return;
        }
        let Some([receiver, index]) = params.get(..2) else {
            self.codegen_error
                .get_or_insert_with(|| "invalid contiguous removal signature".to_string());
            return;
        };
        let receiver_ty = self
            .local_types
            .get(&receiver.name)
            .map(|ty| self.resolve_type(ty));
        let Some(TypeKind::MutRef { inner }) = receiver_ty else {
            self.codegen_error.get_or_insert_with(|| {
                "contiguous removal requires an exclusive container receiver".to_string()
            });
            return;
        };
        let Some(TypeKind::Named { name, type_args }) = Some(self.resolve_type(&inner.node)) else {
            self.codegen_error.get_or_insert_with(|| {
                "contiguous removal receiver is not a container".to_string()
            });
            return;
        };
        let Some(metadata) = self.contiguous_element_containers.get(&name) else {
            self.codegen_error.get_or_insert_with(|| {
                format!("`{name}` has no contiguous-element removal contract")
            });
            return;
        };
        let Some(element_ty) = type_args.get(metadata.element_param_index) else {
            self.codegen_error.get_or_insert_with(|| {
                format!("`{name}` is missing its contiguous element type argument")
            });
            return;
        };
        let element_ty = self.resolve_type(&element_ty.node);
        let Some(element_slots) = crate::runtime_layout::runtime_value_layout(&element_ty)
            .slot_count()
            .and_then(|slots| u8::try_from(slots).ok())
        else {
            self.codegen_error.get_or_insert_with(|| {
                format!("`{element_ty}` has no runtime layout for contiguous removal")
            });
            return;
        };
        let receiver_slot = self.reg_of(&receiver.name);
        let receiver_reg =
            self.aggregate_handle(receiver_slot, self.local_types.get(&receiver.name).cloned());
        let index_reg = self.reg_of(&index.name);
        let pointer = self.alloc_reg();
        let length = self.alloc_reg();
        self.chunk
            .emit(field_load(pointer, receiver_reg, metadata.pointer_offset));
        self.chunk
            .emit(field_load(length, receiver_reg, metadata.length_offset));
        self.emit_bounds_guard(index_reg, length, index.ty.span);

        let result_slots = self.result_slot_count();
        if result_slots != element_slots as usize {
            self.codegen_error.get_or_insert_with(|| {
                format!("contiguous removal result layout for `{element_ty}` is inconsistent")
            });
            return;
        }
        // A zero-sized element has no storage to read or shift (plan C20ea).
        if element_slots == 0 {
            let one = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, one, 1));
            let new_length = self.alloc_reg();
            self.chunk.emit(rrr(Opcode::Sub, new_length, length, one));
            self.chunk.emit(field_store(new_length, receiver_reg, metadata.length_offset));
            self.chunk.emit(ri16(Opcode::MovI, 0, 0));
            self.chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
            return;
        }
        // Keep the removed owner out of ABI registers until after mutation:
        // r0/r1 still hold the hidden result pointer or receiver respectively.
        let removed = self.reserve_reg_block(element_slots as usize);
        let removed_destination = if element_slots > 1 {
            let removed_ptr = self.alloc_reg();
            self.chunk
                .emit(mem_lea_block(removed, removed_ptr, 0, element_slots));
            removed_ptr
        } else {
            removed
        };
        let mut load = rrr(Opcode::ArrayLoad, removed_destination, pointer, index_reg);
        load.flags = element_slots;
        self.chunk.emit(load);

        let one = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, one, 1));
        let new_length = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Sub, new_length, length, one));
        let cursor = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mov, cursor, index_reg, 0));
        let loop_top = self.chunk.len() as u16;
        self.chunk.emit(rrr(Opcode::Cmp, 0, cursor, new_length));
        let body_jump = self.chunk.emit(ri16(Opcode::Jb, 0, 0));
        let exit_jump = self.chunk.emit(ri16(Opcode::Jmp, 0, 0));
        let body = self.chunk.len() as u16;
        self.chunk.patch_jump(body_jump, body);
        let source_index = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Add, source_index, cursor, one));
        let shifted = self.reserve_reg_block(element_slots as usize);
        let destination = if element_slots > 1 {
            let shifted_ptr = self.alloc_reg();
            self.chunk
                .emit(mem_lea_block(shifted, shifted_ptr, 0, element_slots));
            shifted_ptr
        } else {
            shifted
        };
        let mut load = rrr(Opcode::ArrayLoad, destination, pointer, source_index);
        load.flags = element_slots;
        self.chunk.emit(load);
        let mut store = rrr(Opcode::ArrayStore, shifted, pointer, cursor);
        store.flags = element_slots;
        self.chunk.emit(store);
        self.chunk.emit(rrr(Opcode::Inc, cursor, cursor, 0));
        self.chunk.emit(ri16(Opcode::Jmp, 0, loop_top));
        let exit = self.chunk.len() as u16;
        self.chunk.patch_jump(exit_jump, exit);
        self.chunk.emit(field_store(
            new_length,
            receiver_reg,
            metadata.length_offset,
        ));
        self.emit_block_copy(self.result_base_reg(), removed, element_slots as usize);
        let mut ret = rrr(Opcode::Ret, 0, 0, 0);
        ret.flags = element_slots;
        self.chunk.emit(ret);
    }

    fn expr_has_retained_storage(&self, expr: &Expr) -> bool {
        match &expr.node {
            ExprKind::Ident(name) => self.regs.contains_key(name),
            ExprKind::Group(inner)
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Try { expr: inner } => self.expr_has_retained_storage(inner),
            // A field belongs to its object: a place (`(c.f)()`, `c.name;`),
            // a referent (`(get(&c).f)()`) or a temporary struct, which is
            // destroyed as a whole (`mkc().f;`). An owned field moved out of
            // a struct temporary (`mk2().b;`) is no longer part of it: the
            // discard destroys it (plan C20i).
            ExprKind::Field { .. } if self.struct_temporary_field_drop(expr).is_some() => false,
            ExprKind::Index { .. }
                if self.is_index_call_result(expr) || self.fixed_array_temporary_element_drop(expr).is_some() =>
            {
                false
            }
            ExprKind::Field { object, .. } => {
                // An element of a temporary (`mkarr()[1].a;`) is destroyed
                // whole after the full expression (batch 9 review 2).
                let element = strip_codegen_groups(object);
                !matches!(element.node, ExprKind::Index { .. })
                    || self.expr_has_retained_storage(element)
                    || self.is_index_call_result(element)
                    || self.fixed_array_temporary_element_drop(element).is_some()
            }
            // An element of a place or referent likewise. A fixed-array
            // temporary (`mkarr()[0]`) is not destroyed as a whole: its
            // selected element is (the others leak, an open defect).
            ExprKind::Index { object, .. } => {
                self.expr_has_retained_storage(object)
                    || matches!(object.node, ExprKind::Field { .. } | ExprKind::Index { .. } | ExprKind::Unary { .. })
                    || self.type_of_expr(object).is_some_and(|ty| {
                        matches!(self.resolve_type(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                    })
            }
            // A value read through a reference or pointer (`(*r)()`) belongs
            // to the referent.
            ExprKind::Unary { op: UnaryOpKind::Deref, .. } => true,
            // The assignment result aliases the destination after transfer,
            // including indexed and field storage. Discarding the expression
            // must not destroy the owner just deposited in that destination.
            ExprKind::Assign { .. } => true,
            _ => false,
        }
    }

    fn cleanup_discarded_owned_value(&mut self, expr: &Expr, reg: u8) {
        if !self.expr_has_retained_storage(expr)
            && let Some(action) = self
                .type_of_span((expr.span.start, expr.span.end))
                .and_then(|ty| self.drop_action_for_type(&ty))
        {
            self.emit_drop_action(reg, action);
        }
    }

    fn cleanup_temporary_fn_callee(&mut self, expr: &Expr, reg: u8) {
        if !self.expr_has_retained_storage(expr) {
            self.emit_drop_action(reg, DropAction::FreeClosureEnv);
        }
    }

    /// A fixed array owned by the full expression rather than by a place:
    /// returned by value from a call (`mkt()`, `mkr()?`) or selected from
    /// such a temporary (`mkn()[i]` of a `[[T; 2]; 2]`). A call returning a
    /// reference to an array (`pick(&arr)`) is not one.
    fn is_fixed_array_temporary(&self, expr: &Expr) -> bool {
        if !matches!(self.type_of_expr(expr), Some(TypeKind::Array { .. })) {
            return false;
        }
        let mut temporary = expr;
        while let ExprKind::Group(inner) = &temporary.node {
            temporary = inner;
        }
        match &temporary.node {
            // An array literal indexed in place (`[mk(1), mk(2)][i]`, audit
            // 2026-12-08: its elements leaked) is a temporary too.
            ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::Try { .. } | ExprKind::ArrayLit(_) => true,
            ExprKind::Index { .. } if self.is_index_call_result(temporary) => true,
            ExprKind::Index { object, indices } => {
                indices.len() == 1 && self.is_fixed_array_temporary(object)
            }
            _ => false,
        }
    }

    /// The destruction owed by the single-slot owning element selected from
    /// a fixed-array temporary (`mkt()[i]`); the indexing itself destroys
    /// the other elements.
    fn fixed_array_temporary_element_drop(&self, expr: &Expr) -> Option<DropAction> {
        let ExprKind::Index { object, indices } = &expr.node else {
            return None;
        };
        if indices.len() != 1 || !self.is_fixed_array_temporary(object) {
            return None;
        }
        let Some(TypeKind::Array { elem_ty, .. }) = self.type_of_expr(object) else {
            return None;
        };
        let element = self.resolve_type(&elem_ty.node);
        let slots = crate::runtime_layout::runtime_value_layout(&element)
            .slot_count()
            .unwrap_or(1);
        if slots != 1 {
            return None;
        }
        self.drop_action_for_type(&element)
    }

    /// A single-slot owning field selected from a struct temporary
    /// (`mk().a`, `P { .. }.b`, `mk().inner.a`): it is a temporary itself,
    /// and the projection destroys the struct's other fields and its
    /// storage (plan C20i). Analysis admits only structs destructible field
    /// by field (no `free` hook, not a C struct).
    fn struct_temporary_field_drop(&self, expr: &Expr) -> Option<DropAction> {
        let ExprKind::Field { object, .. } = &strip_codegen_groups(expr).node else {
            return None;
        };
        if !self.is_struct_temporary(object) {
            return None;
        }
        let field = self.type_of_expr(expr)?;
        if !matches!(field, TypeKind::Named { .. })
            || crate::runtime_layout::runtime_value_layout(&field).slot_count().unwrap_or(1) != 1
        {
            return None;
        }
        self.drop_action_for_type(&field)
    }

    /// A struct value the full expression owns, destructible field by field:
    /// a call, `?` or struct literal result, or an owning struct field of one.
    fn is_struct_temporary(&self, object: &Expr) -> bool {
        let object = strip_codegen_groups(object);
        let structural = self
            .type_of_expr(object)
            .and_then(|ty| self.drop_action_for_type(&ty))
            .is_some_and(|action| matches!(action, DropAction::Structural(_)));
        structural
            && match &object.node {
                ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::Try { .. } | ExprKind::StructInit { .. } => true,
                ExprKind::Field { .. } => self.struct_temporary_field_drop(object).is_some(),
                ExprKind::Index { .. } => self.is_index_call_result(object),
                _ => false,
            }
    }

    /// The value under groups and casts to its own type (`(q.p as Pc)`), which
    /// yield the same storage.
    fn strip_value_wrappers<'e>(&self, expr: &'e Expr) -> &'e Expr {
        match &expr.node {
            ExprKind::Group(inner) => self.strip_value_wrappers(inner),
            ExprKind::Cast { expr: inner, ty }
                if matches!(self.resolve_type(&ty.node), TypeKind::Named { .. } | TypeKind::Array { .. })
                    && self.type_of_expr(inner).is_some_and(|own| {
                        self.resolve_type(&own).to_string() == self.resolve_type(&ty.node).to_string()
                    }) =>
            {
                self.strip_value_wrappers(inner)
            }
            _ => expr,
        }
    }

    /// Whether `expr` is the value of a `match`, wrapped or not.
    fn is_match_value(&self, expr: &Expr) -> bool {
        matches!(self.strip_value_wrappers(expr).node, ExprKind::Match { .. })
    }

    /// The owner sites of a lent method receiver the full expression owns: a
    /// trait object, or what an arm of a `match` receiver takes out of a
    /// pattern. An arm naming a local, or a binding of the arms `enclosing`
    /// the receiver, lends it: it keeps its value (plans C20hx, C20ia).
    fn lent_receiver_sites(&self, object: &Expr, enclosing: &[ArmBinding], sites: &mut Vec<OwnerSite>) {
        self.lent_arm_sites(object, enclosing, enclosing.len(), sites);
    }

    /// `lent_receiver_sites` of an arm of the receiver: the bindings of its
    /// own patterns are those of `bound` from `own` on.
    fn lent_arm_sites(&self, object: &Expr, bound: &[ArmBinding], own: usize, sites: &mut Vec<OwnerSite>) {
        // A conversion may be recorded for the group around the value.
        let mut object = object;
        while let ExprKind::Group(inner) = &object.node
            && !self.converts_to_dyn(object)
        {
            object = inner;
        }
        if !self.converts_to_dyn(object) {
            object = self.strip_value_wrappers(object);
        }
        let site = |action| ((object.span.start, object.span.end), action, true, false, false, false);
        if let ExprKind::Match { scrutinee, arms } = &object.node {
            // The bindings of a match that consumes its scrutinee own their
            // parts, `Copy` ones included (plan C20ii). None of these matches
            // is compiled yet: a scrutinee naming an enclosing binding is not
            // the local of that name.
            let consumed = self.consuming_match_type_in(scrutinee, bound);
            for arm in arms {
                let bound = self.bindings_in_arm(scrutinee, arm, consumed.as_ref(), bound);
                // An array an arm builds (`(match c { true: [a(), b()], .. })[1]`)
                // has no owner; one used directly (`[a(), b()].len()`) is
                // destroyed by its use.
                let built = self.strip_value_wrappers(&arm.expr);
                if self.is_fixed_array_temporary(built) {
                    if let Some(action) = self.type_of_expr(built).and_then(|ty| self.drop_action_for_type(&ty)) {
                        sites.push(((built.span.start, built.span.end), action, true, false, false, false));
                    }
                    continue;
                }
                self.lent_arm_sites(&arm.expr, &bound, own, sites);
            }
        } else if self.converts_to_dyn(object) {
            // Its value moves into the trait object `compile_expr` builds.
            sites.push(site(DropAction::DynObject));
        } else if self.is_dyn_temporary(object) {
            sites.push(site(DropAction::DynObject));
        } else if self.is_part_of_binding(object, bound, own)
            && let Some(ty @ (TypeKind::Dyn { .. } | TypeKind::Named { .. } | TypeKind::Array { .. })) =
                self.type_of_expr(object)
            && let Some(action) = self.drop_action_for_type(&ty)
        {
            sites.push(site(action));
        } else {
            self.unit_variant_site(object, sites);
        }
    }

    /// Whether `expr` is one of the pattern bindings `bound`, from position
    /// `own` on, that own their part, or a field that moves out of one (a
    /// struct without a `free` hook).
    fn is_part_of_binding(&self, expr: &Expr, bound: &[ArmBinding], own: usize) -> bool {
        let expr = self.strip_value_wrappers(expr);
        match &expr.node {
            ExprKind::Ident(name) => bound
                .iter()
                .rposition(|binding| binding.name == *name)
                .is_some_and(|position| position >= own && bound[position].action.is_some()),
            ExprKind::Field { object, .. } => {
                self.is_part_of_binding(object, bound, own)
                    && self.type_of_expr(object).is_some_and(|ty| {
                        matches!(ty, TypeKind::Named { .. })
                            && !self.is_copy_aggregate(&ty)
                            && matches!(self.drop_action_for_type(&ty), Some(DropAction::Structural(_)))
                    })
            }
            _ => false,
        }
    }

    /// Whether analysis converts the owned value of `expr` to `dyn` in place.
    fn converts_to_dyn(&self, expr: &Expr) -> bool {
        let key = (expr.span.start, expr.span.end);
        self.annotation_at(key).is_some_and(|annotation| annotation.dyn_coercion.is_some())
            && matches!(self.type_of_span(key), Some(TypeKind::Named { .. }))
    }

    /// Record that the arms of the `match` receiver `object` naming locals
    /// (not bindings of its patterns) lend them.
    fn note_lent_arms(&mut self, object: &Expr, bound: &[String]) {
        let object = self.strip_value_wrappers(object);
        if let ExprKind::Match { arms, .. } = &object.node {
            for arm in arms {
                let mut bound = bound.to_vec();
                bound.extend(crate::parser::ast::collect_pattern_bindings(std::slice::from_ref(&arm.pattern)));
                self.note_lent_arms(&arm.expr, &bound);
            }
        } else if let ExprKind::Ident(name) = &object.node
            && !bound.contains(name)
        {
            self.lent_arms.insert((object.span.start, object.span.end));
        }
    }

    /// A trait object only the full expression owns, as a method receiver.
    fn is_dyn_temporary(&self, object: &Expr) -> bool {
        let object = strip_codegen_groups(object);
        matches!(self.type_of_expr(object), Some(TypeKind::Dyn { .. }))
            && (is_owned_temporary_expr(object)
                || self.is_index_call_result(object)
                || self.fixed_array_temporary_element_drop(object).is_some())
    }

    /// Whether `expr` is `a[i]` calling a user `Index` implementation that
    /// returns a value: a fresh owner like any call result (plans C20go and
    /// C20he). `Array.index` loads a place, and a returned reference names
    /// one.
    fn is_index_call_result(&self, expr: &Expr) -> bool {
        let ExprKind::Index { object, .. } = &expr.node else {
            return false;
        };
        let Some(TypeKind::Named { name, .. }) = self.receiver_value_type(object) else {
            return false;
        };
        if name == "Array" || !self.trait_impls.get(name.as_str()).is_some_and(|traits| traits.contains("Index")) {
            return false;
        }
        let method = format!("{name}.index");
        self.symbol_table
            .entries
            .iter()
            .find(|entry| entry.scope_depth == 0 && entry.name == method)
            .and_then(|entry| entry.symbol.ty.as_ref())
            .is_some_and(|ty| !matches!(self.resolve_type(ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. }))
    }

    fn expression_owner_sites(
        &self,
        expr: &Expr,
        root: bool,
        transfer: bool,
        enclosing: &[ArmBinding],
        sites: &mut Vec<OwnerSite>,
    ) {
        // `enclosing`: the bindings of the arms around `expr`, which are not
        // compiled yet, so that their names are not taken for locals.
        // The element selected from a fixed-array temporary (`mkt()[i].id`,
        // `"{mks()[0]}"`) is itself a temporary: the indexing destroys the
        // other elements (plan item 43).
        // An interpolated literal in an owned context is a `fmt.format` call
        // producing a `String` (`"{n} ..".as_str()` and `t += "{n} .."`
        // leaked it: plan C20bs).
        // A closure literal owns its environment (moved captures) like a
        // call result owns its value (`wf(|| t.id, boom(1))`: plan C37).
        let producer = matches!(
            expr.node,
            ExprKind::Call { .. }
                | ExprKind::MethodCall { .. }
                | ExprKind::StructInit { .. }
                | ExprKind::Try { .. }
                | ExprKind::Closure { .. }
        ) || self.is_index_call_result(expr)
            || self.fixed_array_temporary_element_drop(expr).is_some()
            || self.struct_temporary_field_drop(expr).is_some()
            || (matches!(expr.node, ExprKind::Literal(Literal::String(_)))
                && self
                    .annotated_exprs
                    .iter()
                    .rev()
                    .find(|annotation| annotation.span == expr.span)
                    .is_some_and(|annotation| matches!(annotation.ty, Some(TypeKind::Named { .. }))));
        match &expr.node {
            ExprKind::Group(inner)
            | ExprKind::Spread(inner)
            | ExprKind::Unary { expr: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Try { expr: inner }
            | ExprKind::IncDec { expr: inner, .. } => {
                // `?` reads its operand on the spot: only its result waits
                // for the consumer. As a pending argument, the `None` of
                // `take(None?)` lost its owner slot and leaked.
                let transfer = transfer && !matches!(expr.node, ExprKind::Try { .. });
                self.expression_owner_sites(inner, false, transfer, enclosing, sites);
                // `?` reads a `Copy` operand in place.
                if matches!(expr.node, ExprKind::Try { .. })
                    && self.is_match_value(inner)
                    && self.consuming_match_type_in(inner, enclosing).is_none()
                {
                    self.lent_receiver_sites(inner, enclosing, sites);
                }
                // `None?` allocates the `None` it reads.
                if matches!(expr.node, ExprKind::Try { .. }) {
                    self.unit_variant_site(inner, sites);
                }
            }
            ExprKind::Binary { left, right, .. } => {
                self.expression_owner_sites(left, false, false, enclosing, sites);
                self.expression_owner_sites(right, false, false, enclosing, sites);
            }
            ExprKind::Assign { target, value } | ExprKind::CompoundAssign { target, value, .. } => {
                self.expression_owner_sites(target, false, false, enclosing, sites);
                self.expression_owner_sites(value, false, true, enclosing, sites);
            }
            ExprKind::Call {
                callee,
                args,
                named_args,
                ..
            } => {
                self.expression_owner_sites(callee, false, false, enclosing, sites);
                let target = self
                    .resolved_fn_for_span(expr.span)
                    .or_else(|| match &callee.node {
                        ExprKind::Ident(name) => Some(name.clone()),
                        _ => None,
                    });
                let display = target.as_deref().filter(|name| self.is_display_variadic(name));
                for (index, child) in self.declared_order_actuals(expr.span, args, named_args).into_iter().enumerate() {
                    let consuming = display.is_none_or(|name| self.display_call_consumes(name, 0, index));
                    self.expression_owner_sites(child, false, consuming, enclosing, sites);
                    if consuming {
                        self.pending_array_argument_site(child, sites);
                    }
                }
            }
            ExprKind::MethodCall {
                object,
                method,
                args,
                named_args,
                ..
            } => {
                let qualified = self.qualified_call_target(expr, object, method, enclosing);
                let offset = usize::from(qualified.is_none());
                let target = qualified.or_else(|| self.resolved_fn_for_span(expr.span));
                let consuming_receiver = offset == 1
                    && target
                        .as_ref()
                        .is_some_and(|name| self.has_consuming_receiver(name));
                let display = target.as_deref().filter(|name| self.is_display_variadic(name));
                self.expression_owner_sites(object, false, consuming_receiver, enclosing, sites);
                // `one().nx()`: the result may borrow from the trait object,
                // so it lives to the end of the full expression (plan C20hv).
                if !consuming_receiver {
                    self.lent_receiver_sites(object, enclosing, sites);
                }
                for (index, child) in self.declared_order_actuals(expr.span, args, named_args).into_iter().enumerate() {
                    let consuming = display.is_none_or(|name| self.display_call_consumes(name, offset, index));
                    self.expression_owner_sites(child, false, consuming, enclosing, sites);
                    if consuming {
                        self.pending_array_argument_site(child, sites);
                    }
                }
            }
            ExprKind::Field { object, .. } => {
                self.expression_owner_sites(object, false, false, enclosing, sites);
                // A field is read out of the arms' value in place.
                if self.is_match_value(object) {
                    self.lent_receiver_sites(object, enclosing, sites);
                }
            }
            ExprKind::StructInit { fields, .. } => {
                for (_, child) in fields {
                    self.expression_owner_sites(child, false, true, enclosing, sites);
                    self.pending_array_argument_site(child, sites);
                }
            }
            ExprKind::ArrayLit(values) => {
                for child in values {
                    self.expression_owner_sites(child, false, true, enclosing, sites);
                    self.pending_array_argument_site(child, sites);
                }
            }
            ExprKind::Index { object, indices } => {
                self.expression_owner_sites(object, false, false, enclosing, sites);
                if self.is_match_value(object) {
                    self.lent_receiver_sites(object, enclosing, sites);
                }
                for child in indices {
                    self.expression_owner_sites(child, false, false, enclosing, sites);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.expression_owner_sites(scrutinee, false, false, enclosing, sites);
                let consumed = self.consuming_match_type_in(scrutinee, enclosing);
                if consumed.is_none() && self.is_match_value(scrutinee) {
                    self.lent_receiver_sites(scrutinee, enclosing, sites);
                }
                // A unit variant (`None`) is allocated where it is evaluated,
                // like a call result. A `Copy` enum (`Option[i64]`) is not
                // consumed: its bindings and captures copy it, so the value
                // itself is left to a temporary's slot, as a call result is
                // (`qo wn(None, k())` binds it before the spawn, plan C20h).
                // An owning enum a match consumes moves on through the
                // binding instead; `match F.Y` reads it (plan C20ii).
                // So is a `Copy` value taken out of raw storage (plan C20gl).
                if (self.is_unit_variant_value(scrutinee) || self.takes_raw_storage(scrutinee))
                    && let Some(ty) = self.type_of_expr(scrutinee)
                    && consumed.is_none()
                    && let Some(action) = self.drop_action_for_type(&ty)
                {
                    sites.push(((scrutinee.span.start, scrutinee.span.end), action, true, false, false, false));
                }
                for arm in arms {
                    let enclosing = self.bindings_in_arm(scrutinee, arm, consumed.as_ref(), enclosing);
                    if let Some(guard) = &arm.guard {
                        self.expression_owner_sites(guard, false, false, &enclosing, sites);
                    }
                    self.expression_owner_sites(&arm.expr, false, transfer, &enclosing, sites);
                }
            }
            // Placeholders of a string literal are read like format-call
            // arguments; temporaries they produce (`{get()?}`) need owners.
            ExprKind::Literal(Literal::String(_)) => {
                if let Some(expanded) =
                    crate::parser::format::expand_format_call_args(std::slice::from_ref(expr))
                {
                    for argument in &expanded.args {
                        self.expression_owner_sites(argument, false, false, enclosing, sites);
                        self.display_text_site(argument, enclosing, sites);
                    }
                }
            }
            // Fn environments retain their separate existing ownership path.
            ExprKind::Closure { .. } | ExprKind::Ident(_) | ExprKind::Literal(_) => {}
        }
        let format_target = match &expr.node {
            ExprKind::Call { callee, .. } => {
                self.resolved_fn_for_span(expr.span)
                    .or_else(|| match &callee.node {
                        ExprKind::Ident(name) => Some(name.clone()),
                        _ => None,
                    })
            }
            ExprKind::MethodCall { object, method, .. } => self
                .qualified_call_target(expr, object, method, enclosing)
                .or_else(|| self.resolved_fn_for_span(expr.span))
                .or_else(|| {
                    self.type_of_expr(object)
                        .map(|ty| format!("{}.{}", type_kind_base_name(&ty), method))
                }),
            _ => None,
        };
        if format_target
            .as_ref()
            .is_some_and(|name| self.is_display_variadic(name))
            && let Some(ty) = &self.format_result_type
            && let Some(action) = self.drop_action_for_resolved_type(ty)
        {
            sites.push(((expr.span.start, expr.span.end), action, true, true, false, false));
            let target = format_target.as_deref().unwrap_or_default();
            if let ExprKind::Call { args, named_args, .. } | ExprKind::MethodCall { args, named_args, .. } = &expr.node {
                let offset = usize::from(matches!(&expr.node, ExprKind::MethodCall { object, method, .. }
                    if self.qualified_call_target(expr, object, method, enclosing).is_none()));
                for (index, argument) in self.declared_order_actuals(expr.span, args, named_args).into_iter().enumerate() {
                    if !self.display_call_fixed(target, offset, index) {
                        self.display_text_site(argument, enclosing, sites);
                    }
                }
            }
        }
        // A field moved out of a local (`two(p.a, chk(f)?)`, `self.a`) is a
        // pending owner too: its bit is already set in the local's drop
        // guard (plan C20ak).
        let local_field = || {
            let mut place = expr;
            while let ExprKind::Field { object, .. } = &place.node {
                place = object;
            }
            !std::ptr::eq(place, expr)
                && matches!(&place.node, ExprKind::Ident(root)
                    if self.regs.contains_key(root) || enclosing.iter().any(|binding| binding.name == *root))
        };
        if !root
            && (producer
                || (transfer
                    && (matches!(expr.node, ExprKind::Ident(_) | ExprKind::Assign { .. }) || local_field())))
            // A moved `fn` or trait-object binding pending as a call operand
            // needs a slot too: a later operand's panic leaked it
            // (`wf(f, boom(1))`, plan C23). Produced `fn` values keep their
            // own ownership path; a fixed array is a register block a
            // one-word slot cannot hold (both plan C35).
            && let Some(ty) = self.type_of_expr(expr)
            && (matches!(ty, TypeKind::Named { .. })
                || ((!producer || transfer) && matches!(ty, TypeKind::Fn { .. } | TypeKind::Dyn { .. })))
            && let Some(action) = self.drop_action_for_type(&ty)
        {
            sites.push(((expr.span.start, expr.span.end), action, producer, false, false, false));
        }
        // The trait object around a consumed value owns it from the conversion
        // until its consumer takes it: a later operand that leaves with `?`
        // or panics destroys it (`g(k("a"), op()?)` for `x: dyn Val`, plan
        // C20iz).
        if !root && transfer && self.converts_to_dyn(expr) {
            sites.push(((expr.span.start, expr.span.end), DropAction::DynObject, true, false, false, false));
        }
        if self.is_borrowed_dyn_coercion(expr) {
            sites.push((
                (expr.span.start, expr.span.end),
                DropAction::ReleaseStorage,
                true,
                false,
                true,
                false,
            ));
        }
    }

    /// A fixed array passed directly as a call argument (a binding, an
    /// array literal or a call result) is a pending owner until the call:
    /// its slot is a register block of the array's width (plan C35). Only
    /// direct arguments: an assignment or struct field keeps its own path.
    fn pending_array_argument_site(
        &self,
        expr: &Expr,
        sites: &mut Vec<OwnerSite>,
    ) {
        let producer = matches!(expr.node, ExprKind::Call { .. } | ExprKind::MethodCall { .. });
        // A fixed-array field moved out of a local (`twoa(q.arr, chk(f)?)`,
        // `Q2 { arr: q.arr, y: chk(f)? }`): its moved bit is already set in
        // the local's drop guard (plan C20ay).
        let local_field = {
            let mut place = expr;
            while let ExprKind::Field { object, .. } = &place.node {
                place = object;
            }
            !std::ptr::eq(place, expr) && matches!(&place.node, ExprKind::Ident(root) if self.regs.contains_key(root))
        };
        // An assignment (`wa((x = mk()), ..)`) moves the assigned array on;
        // a `match` yields one of its arms' arrays (plan C37).
        if (producer
            || local_field
            || matches!(
                strip_codegen_groups(expr).node,
                ExprKind::Ident(_) | ExprKind::ArrayLit(_) | ExprKind::Assign { .. } | ExprKind::Match { .. }
            ))
            && let Some(ty @ TypeKind::Array { .. }) = self.type_of_expr(expr).or_else(|| match &strip_codegen_groups(expr).node {
                ExprKind::Assign { value, .. } => self.type_of_expr(value),
                _ => None,
            })
            && let Some(action) = self.drop_action_for_type(&ty)
        {
            sites.push(((expr.span.start, expr.span.end), action, producer, false, false, false));
        }
    }

    /// A unit variant only read where it is written (`F.Y.to_string()`,
    /// `println("{}", F.Y)`) is a temporary like a call result (plan C20el).
    fn unit_variant_site(&self, expr: &Expr, sites: &mut Vec<OwnerSite>) {
        let expr = strip_codegen_groups(expr);
        if self.is_unit_variant_value(expr)
            && let Some(ty) = self.type_of_expr(expr)
            && let Some(action) = self.drop_action_for_type(&ty)
        {
            sites.push(((expr.span.start, expr.span.end), action, true, false, false, false));
        }
    }

    /// Whether `expr` is a unit enum variant used as a value (`None`), which
    /// allocates a fresh value (not a local of that name).
    fn is_unit_variant_value(&self, expr: &Expr) -> bool {
        let expr = strip_codegen_groups(expr);
        let variant = match &expr.node {
            ExprKind::Ident(name) => {
                let resolved = self.resolved_fn_for_span(expr.span).unwrap_or_else(|| name.clone());
                if self.regs.contains_key(resolved.as_str()) || self.regs.contains_key(name.as_str()) {
                    return false;
                }
                resolved
            }
            // `E.A`, with `E` the enum rather than a local.
            ExprKind::Field { object, name } => match &object.node {
                ExprKind::Ident(owner) if !self.regs.contains_key(owner.as_str()) => name.clone(),
                _ => return false,
            },
            _ => return false,
        };
        // A variant with a payload used as a value is a constructor `fn`,
        // not of the enum's type.
        matches!(self.type_of_expr(expr), Some(TypeKind::Named { name: target, .. })
            if self.enum_defs.get(&target).is_some_and(|variants| variants.contains_key(&variant)))
    }

    /// The owner of the `to_string` text of a format value shown through
    /// `Display` (`compile_format_arguments`): the text exists before the
    /// later values run, and a `?` or an isolated panic (D-041) in one of
    /// them releases it.
    fn display_text_site(&self, argument: &Expr, enclosing: &[ArmBinding], sites: &mut Vec<OwnerSite>) {
        self.lent_receiver_sites(argument, enclosing, sites);
        if self.shows_through_to_string(argument)
            && let Some(ty) = &self.format_result_type
            && let Some(action) = self.drop_action_for_resolved_type(ty)
        {
            sites.push(((argument.span.start, argument.span.end), action, true, false, false, true));
        }
    }

    /// Whether a format value's text comes from its type's
    /// `Display.to_string` (not a number, `bool`, `str` or `String`).
    fn shows_through_to_string(&self, argument: &Expr) -> bool {
        let Some(ty) = self.type_of_span((argument.span.start, argument.span.end)) else {
            return false;
        };
        let ty = match ty {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type(&inner.node),
            other => self.resolve_type(&other),
        };
        if is_dynamic_display(&ty) {
            return true;
        }
        let TypeKind::Named { name, .. } = &ty else {
            return false;
        };
        self.owned_string_data_offset(&ty).is_none()
            && !is_string_view_type(&ty)
            && self
                .trait_impls
                .get(name.as_str())
                .is_some_and(|traits| traits.contains("Display"))
    }

    fn begin_expression_temporaries(&mut self, expr: &Expr) {
        let mut sites = Vec::new();
        self.expression_owner_sites(expr, true, false, &[], &mut sites);
        let mut seen = HashSet::new();
        for (span, action, producer, synthetic_format, borrowed_dyn, display_text) in sites {
            // A value converted to `dyn` in place and the trait object
            // around it are two owners at one span (plan C20ib).
            let converted = matches!(action, DropAction::DynObject)
                && matches!(self.type_of_span(span), Some(TypeKind::Named { .. }));
            if !seen.insert((span, synthetic_format, borrowed_dyn, display_text, converted)) {
                continue;
            }
            // A fixed array owner is a register block: its slot holds the
            // whole block (plan C35).
            let width = action.inline_slots().max(1);
            let slot = if width > 1 { self.reserve_reg_block(width) } else { self.alloc_reg() };
            for offset in 0..width {
                self.chunk.emit(ri16(Opcode::MovI, slot + offset as u8, 0));
            }
            self.expression_temporaries.push(ExpressionTemporary {
                span,
                slot,
                action,
                producer,
                consumed: false,
                produced: false,
                value_reg: None,
                synthetic_format,
                borrowed_dyn,
                display_text,
                converted,
                binding: None,
            });
        }
        let mut copies = Vec::new();
        self.arm_binding_copies(expr, &[], &mut copies);
        for (span, binding, action) in copies {
            let width = action.inline_slots().max(1);
            let slot = if width > 1 { self.reserve_reg_block(width) } else { self.alloc_reg() };
            for offset in 0..width {
                self.chunk.emit(ri16(Opcode::MovI, slot + offset as u8, 0));
            }
            self.expression_temporaries.push(ExpressionTemporary {
                span,
                slot,
                action,
                producer: false,
                consumed: false,
                produced: false,
                value_reg: None,
                synthetic_format: false,
                borrowed_dyn: false,
                display_text: false,
                converted: false,
                binding: Some(binding),
            });
        }
        self.refresh_pad();
    }

    /// The `match` arm bindings of a full expression that need their own copy
    /// of a `Copy` aggregate: a binding of a place, or of a part of one,
    /// shares the place's storage shell, which the arm may replace and free
    /// (`match h.v { e: seth(&h!) + e.x }`, plan C20ei; `V { a, .. }` and
    /// `Some(e)`, plan C20gi). The copy lives as long as the full expression,
    /// so a part of it the arm yields stays valid.
    fn arm_binding_copies(
        &self,
        expr: &Expr,
        enclosing: &[ArmBinding],
        copies: &mut Vec<((usize, usize), BindingCopy, DropAction)>,
    ) {
        match &expr.node {
            ExprKind::Group(inner)
            | ExprKind::Spread(inner)
            | ExprKind::Unary { expr: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Try { expr: inner }
            | ExprKind::IncDec { expr: inner, .. }
            | ExprKind::Field { object: inner, .. } => self.arm_binding_copies(inner, enclosing, copies),
            ExprKind::Binary { left, right, .. } => {
                self.arm_binding_copies(left, enclosing, copies);
                self.arm_binding_copies(right, enclosing, copies);
            }
            ExprKind::Assign { target, value } | ExprKind::CompoundAssign { target, value, .. } => {
                self.arm_binding_copies(target, enclosing, copies);
                self.arm_binding_copies(value, enclosing, copies);
            }
            ExprKind::Call { callee: head, args, named_args, .. }
            | ExprKind::MethodCall { object: head, args, named_args, .. } => {
                self.arm_binding_copies(head, enclosing, copies);
                for argument in args.iter().chain(named_args.iter().map(|(_, argument)| argument)) {
                    self.arm_binding_copies(argument, enclosing, copies);
                }
            }
            ExprKind::StructInit { fields, .. } => {
                for (_, value) in fields {
                    self.arm_binding_copies(value, enclosing, copies);
                }
            }
            ExprKind::ArrayLit(values) => {
                for value in values {
                    self.arm_binding_copies(value, enclosing, copies);
                }
            }
            ExprKind::Index { object, indices } => {
                self.arm_binding_copies(object, enclosing, copies);
                for index in indices {
                    self.arm_binding_copies(index, enclosing, copies);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.match_binding_copies(scrutinee, arms, copies);
                self.arm_binding_copies(scrutinee, enclosing, copies);
                let consumed = self.consuming_match_type_in(scrutinee, enclosing);
                for arm in arms {
                    let enclosing = self.bindings_in_arm(scrutinee, arm, consumed.as_ref(), enclosing);
                    if let Some(guard) = &arm.guard {
                        self.arm_binding_copies(guard, &enclosing, copies);
                    }
                    if let Some(ty) = self.dying_arm_value(&arm.expr, &enclosing)
                        && let Some(action) = self.drop_action_for_type(&ty)
                    {
                        let ty = self.resolve_type(&ty).to_string();
                        let span = (arm.expr.span.start, arm.expr.span.end);
                        copies.push((span, BindingCopy { ordinal: ARM_VALUE_COPY, ty }, action));
                    }
                    self.arm_binding_copies(&arm.expr, &enclosing, copies);
                }
            }
            ExprKind::Literal(Literal::String(_)) => {
                if let Some(expanded) = crate::parser::format::expand_format_call_args(std::slice::from_ref(expr)) {
                    for argument in &expanded.args {
                        self.arm_binding_copies(argument, enclosing, copies);
                    }
                }
            }
            // A closure body is a function of its own.
            ExprKind::Closure { .. } | ExprKind::Ident(_) | ExprKind::Literal(_) => {}
        }
    }

    /// The bindings of `arm` that get their own copy (`copy_arm_bindings`).
    fn arm_binding_copy_names(&self, scrutinee: &Expr, arm: &MatchArm) -> Vec<String> {
        if self.is_fresh_scrutinee(scrutinee) || !self.arm_may_replace_storage(arm) {
            return Vec::new();
        }
        let scrutinee_ty = self.referent_type_of(scrutinee);
        self.copied_bindings(&arm.pattern, scrutinee_ty.as_ref())
            .into_iter()
            .map(|(name, _, _)| name)
            .collect()
    }

    /// Whether `expr` names storage inside an arm binding that is destroyed
    /// at the end of its arm. A place behind a reference the binding holds is
    /// not inside it.
    fn is_dying_place(&self, expr: &Expr, arms: &[ArmBinding]) -> bool {
        let expr = self.strip_value_wrappers(expr);
        match &expr.node {
            ExprKind::Ident(name) => {
                !self.is_reference_value(expr)
                    && arms.iter().rev().find(|binding| binding.name == *name).is_some_and(|binding| binding.dies)
            }
            ExprKind::Field { object, .. } | ExprKind::Index { object, .. } if !self.is_index_call_result(expr) => {
                if self.is_reference_value(object) {
                    self.borrows_dying_place(object, arms)
                } else {
                    self.is_dying_place(object, arms)
                }
            }
            ExprKind::Unary { op: UnaryOpKind::Deref, expr: reference } => self.borrows_dying_place(reference, arms),
            ExprKind::Match { scrutinee, arms: inner } => {
                let consumed = self.consuming_match_type_in(scrutinee, arms);
                inner.iter().any(|arm| {
                    self.is_dying_place(&arm.expr, &self.bindings_in_arm(scrutinee, arm, consumed.as_ref(), arms))
                })
            }
            _ => false,
        }
    }

    /// Whether a reference in the value of `expr` may point into storage that
    /// `is_dying_place`: a call may return a reference into any of its
    /// arguments, while a reference stored in a value points outside it.
    fn borrows_dying_place(&self, expr: &Expr, arms: &[ArmBinding]) -> bool {
        let expr = strip_codegen_groups(expr);
        let reaches = |inner: &Expr| self.is_dying_place(inner, arms) || self.borrows_dying_place(inner, arms);
        match &expr.node {
            ExprKind::Ident(name) => {
                arms.iter().rev().find(|binding| binding.name == *name).is_some_and(|binding| binding.borrows)
            }
            ExprKind::Unary { op: UnaryOpKind::Deref, expr: inner }
            | ExprKind::Field { object: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Try { expr: inner } => self.borrows_dying_place(inner, arms),
            ExprKind::Unary { expr: inner, .. } => reaches(inner),
            ExprKind::Call { callee: head, args, named_args, .. }
            | ExprKind::MethodCall { object: head, args, named_args, .. } => {
                reaches(head) || args.iter().chain(named_args.iter().map(|(_, argument)| argument)).any(reaches)
            }
            ExprKind::Index { object, indices } => {
                if self.is_index_call_result(expr) {
                    reaches(object) || indices.iter().any(reaches)
                } else {
                    self.borrows_dying_place(object, arms)
                }
            }
            ExprKind::StructInit { fields, .. } => fields.iter().any(|(_, value)| self.borrows_dying_place(value, arms)),
            ExprKind::ArrayLit(values) => values.iter().any(|value| self.borrows_dying_place(value, arms)),
            ExprKind::Match { scrutinee, arms: inner } => {
                let consumed = self.consuming_match_type_in(scrutinee, arms);
                inner.iter().any(|arm| {
                    self.borrows_dying_place(&arm.expr, &self.bindings_in_arm(scrutinee, arm, consumed.as_ref(), arms))
                })
            }
            _ => false,
        }
    }

    /// Whether `expr` has a reference, raw pointer or slice for its value.
    fn is_reference_value(&self, expr: &Expr) -> bool {
        self.type_of_expr(expr).is_some_and(|ty| {
            matches!(
                self.resolve_type(&ty),
                TypeKind::Ref { .. } | TypeKind::MutRef { .. } | TypeKind::RawPtr { .. } | TypeKind::Slice { .. }
            )
        })
    }

    /// The type of the `Copy` aggregate an arm yields out of storage its end
    /// destroys, when the value does not move out of a binding: the arm
    /// yields a copy that lives as long as the full expression (`(match
    /// mk() { Hooked { p, s }: p }).a` read the freed part, plan C20in).
    fn dying_arm_value(&self, expr: &Expr, arms: &[ArmBinding]) -> Option<TypeKind> {
        // Each arm of a `match` yields its own value.
        if arms.is_empty() || self.is_match_value(expr) {
            return None;
        }
        let ty = self.type_of_expr(expr)?;
        (self.is_copy_aggregate(&ty) && !self.is_part_of_binding(expr, arms, 0) && self.is_dying_place(expr, arms))
            .then_some(ty)
    }

    /// Give an arm its own copy of a value its end destroys
    /// (`dying_arm_value`), unless its consumer already has one.
    fn copy_dying_arm_value(&mut self, expr: &Expr, value: u8) -> u8 {
        let span = (expr.span.start, expr.span.end);
        let Some(position) = self.expression_temporaries.iter().position(|temp| {
            temp.span == span && temp.binding.as_ref().is_some_and(|binding| binding.ordinal == ARM_VALUE_COPY)
        }) else {
            return value;
        };
        let place = self.strip_value_wrappers(expr);
        if self.copied_values.contains(&span) || self.copied_values.contains(&(place.span.start, place.span.end)) {
            return value;
        }
        let Some(ty) = self.type_of_expr(expr) else {
            return value;
        };
        let copy = self.emit_struct_copy(value, &ty);
        let temp = &mut self.expression_temporaries[position];
        temp.produced = true;
        let (slot, width) = (temp.slot, temp.action.inline_slots().max(1));
        self.emit_block_copy(slot, copy, width);
        // The place keeps its own value.
        self.copied_values.insert(span);
        slot
    }

    /// The copies the arms of one `match` need (`arm_binding_copies`).
    fn match_binding_copies(
        &self,
        scrutinee: &Expr,
        arms: &[MatchArm],
        copies: &mut Vec<((usize, usize), BindingCopy, DropAction)>,
    ) {
        if self.is_fresh_scrutinee(scrutinee) {
            return;
        }
        let span = (scrutinee.span.start, scrutinee.span.end);
        let scrutinee_ty = self.referent_type_of(scrutinee);
        for arm in arms {
            if !self.arm_may_replace_storage(arm) {
                continue;
            }
            for (_, binding, ty) in self.copied_bindings(&arm.pattern, scrutinee_ty.as_ref()) {
                if copies.iter().any(|(known, other, _)| *known == span && *other == binding) {
                    continue;
                }
                if let Some(action) = self.drop_action_for_type(&ty) {
                    copies.push((span, binding, action));
                }
            }
        }
    }

    fn arm_may_replace_storage(&self, arm: &MatchArm) -> bool {
        !(arm.guard.as_ref().is_none_or(|guard| self.only_reads(guard)) && self.only_reads(&arm.expr))
    }

    /// The bindings of `pattern` holding a `Copy` aggregate.
    fn copied_bindings(&self, pattern: &Pattern, ty: Option<&TypeKind>) -> Vec<(String, BindingCopy, TypeKind)> {
        let mut bindings = Vec::new();
        self.pattern_binding_types(pattern, ty, &mut bindings);
        bindings
            .into_iter()
            .enumerate()
            .filter(|(_, (_, ty))| self.is_copy_aggregate(ty))
            .map(|(ordinal, (name, ty))| {
                let ty_name = self.resolve_type(&ty).to_string();
                (name, BindingCopy { ordinal, ty: ty_name }, ty)
            })
            .collect()
    }

    /// The type of the value `expr` names, through one reference.
    fn referent_type_of(&self, expr: &Expr) -> Option<TypeKind> {
        self.type_of_expr(expr).map(|ty| match self.resolve_type(&ty) {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type(&inner.node),
            other => other,
        })
    }

    /// Whether a `match` scrutinee certainly is a value of its own, which
    /// nothing but the match reaches. Anything else may be a place's storage.
    fn is_fresh_scrutinee(&self, scrutinee: &Expr) -> bool {
        let scrutinee = self.strip_value_wrappers(scrutinee);
        (self.is_index_call_result(scrutinee)
            || matches!(
                scrutinee.node,
                ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::StructInit { .. } | ExprKind::Literal(_)
            ))
            && !self
            .type_of_expr(scrutinee)
            .is_none_or(|ty| matches!(self.resolve_type(&ty), TypeKind::Ref { .. } | TypeKind::MutRef { .. }))
    }

    /// Whether evaluating `expr` cannot replace a place's value: it calls
    /// and assigns nothing.
    fn only_reads(&self, expr: &Expr) -> bool {
        match &expr.node {
            ExprKind::Ident(_) => true,
            ExprKind::Literal(Literal::String(_)) => {
                crate::parser::format::expand_format_call_args(std::slice::from_ref(expr)).is_none()
            }
            ExprKind::Literal(_) => true,
            ExprKind::Group(inner)
            | ExprKind::Unary { expr: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Field { object: inner, .. } => self.only_reads(inner),
            ExprKind::Binary { left, right, .. } => self.only_reads(left) && self.only_reads(right),
            // A user `Index` is a call.
            ExprKind::Index { object, indices } => {
                let built_in = self.receiver_value_type(object).is_some_and(|ty| match ty {
                    TypeKind::Named { name, .. } => name == "Array",
                    _ => true,
                });
                built_in && self.only_reads(object) && indices.iter().all(|value| self.only_reads(value))
            }
            ExprKind::StructInit { fields, .. } => fields.iter().all(|(_, value)| self.only_reads(value)),
            ExprKind::ArrayLit(values) => values.iter().all(|value| self.only_reads(value)),
            _ => false,
        }
    }

    /// The by-value bindings of `pattern` matching a `ty`, with their types,
    /// as `compile_pattern_match` binds them.
    fn pattern_binding_types(&self, pattern: &Pattern, ty: Option<&TypeKind>, out: &mut Vec<(String, TypeKind)>) {
        match &pattern.node {
            PatternKind::Bind(name) => {
                if let Some(ty) = ty {
                    out.push((name.clone(), ty.clone()));
                }
            }
            PatternKind::Variant { sub_patterns, .. } => {
                let payloads = self
                    .match_pattern_tags
                    .get(&(pattern.span.start, pattern.span.end))
                    .and_then(|tag| self.enum_variant_payload_types(ty?, *tag))
                    .unwrap_or_default();
                for (sub, payload) in sub_patterns.iter().zip(&payloads) {
                    self.pattern_binding_types(sub, Some(payload), out);
                }
            }
            PatternKind::Struct { fields, .. } => {
                let struct_ty = self
                    .annotated_exprs
                    .iter()
                    .rev()
                    .find(|annotation| annotation.span == pattern.span)
                    .and_then(|annotation| annotation.ty.clone());
                let types = struct_ty.and_then(|ty| self.struct_field_layout(&ty)).map(|(types, _)| types);
                for (field, sub) in fields {
                    self.pattern_binding_types(sub, types.as_ref().and_then(|types| types.get(field)), out);
                }
            }
            PatternKind::RefBind(_) | PatternKind::Wildcard | PatternKind::Literal(_) => {}
        }
    }

    /// Give the bindings of a matched arm their own copies, in the slots
    /// `begin_expression_temporaries` reserved for them. Returns the slots'
    /// positions, for a guard that fails.
    fn copy_arm_bindings(&mut self, scrutinee: &Expr, arm: &MatchArm, scrutinee_ty: Option<&TypeKind>) -> Vec<usize> {
        let mut copied = Vec::new();
        if !self.arm_may_replace_storage(arm) {
            return copied;
        }
        let span = (scrutinee.span.start, scrutinee.span.end);
        for (name, binding, ty) in self.copied_bindings(&arm.pattern, scrutinee_ty) {
            let Some(position) = self
                .expression_temporaries
                .iter()
                .position(|temp| temp.span == span && temp.binding.as_ref() == Some(&binding))
            else {
                continue;
            };
            let Some(&bound) = self.regs.get(&name) else { continue };
            let scratch = self.next_reg;
            let copy = self.emit_struct_copy(bound, &ty);
            let temp = &mut self.expression_temporaries[position];
            temp.produced = true;
            let (slot, width) = (temp.slot, temp.action.inline_slots().max(1));
            self.emit_block_copy(slot, copy, width);
            self.release_scratch_registers(scratch);
            self.regs.insert(name, slot);
            copied.push(position);
        }
        copied
    }

    /// Free the copies of an arm whose guard failed: a later arm reuses
    /// their slots.
    fn release_arm_bindings(&mut self, copied: &[usize]) {
        for &position in copied {
            let temp = self.expression_temporaries[position].clone();
            let scratch = self.next_reg;
            let width = temp.action.inline_slots().max(1);
            let owner = if width > 1 { self.reserve_reg_block(width) } else { self.alloc_reg() };
            self.emit_block_copy(owner, temp.slot, width);
            // Not owned by the slot any more should the drop unwind.
            self.chunk.emit(ri16(Opcode::MovI, temp.slot, 0));
            self.emit_drop_action(owner, temp.action);
            self.release_scratch_registers(scratch);
        }
    }

    fn injected_format_view(&mut self, span: Span, owner: u8) -> u8 {
        let Some(ty) = self.format_result_type.clone() else {
            return owner;
        };
        if is_string_view_type(&ty) {
            return owner;
        }
        let Some(offset) = self.owned_string_data_offset(&ty) else {
            self.codegen_error.get_or_insert_with(|| {
                "injected formatter result must have the checked runtime String representation"
                    .to_string()
            });
            return owner;
        };
        let Some(temp) = self
            .expression_temporaries
            .iter_mut()
            .find(|temp| temp.synthetic_format && temp.span == (span.start, span.end))
        else {
            self.codegen_error.get_or_insert_with(|| {
                "injected owned formatter result has no full-expression owner slot".to_string()
            });
            return owner;
        };
        self.chunk.emit(rrr(Opcode::Mov, temp.slot, owner, 0));
        temp.produced = true;
        temp.value_reg = Some(owner);
        let data = self.emit_inline_load(owner, offset, self.str_slots());
        data
    }

    /// Clear any pending argument/receiver owner at the actual transfer point.
    /// Runtime equality also handles groups and selected match-arm results.
    fn transfer_expression_temporary(&mut self, owner: u8) {
        if self.destroying {
            return;
        }
        let slots = self
            .expression_temporaries
            .iter_mut()
            .filter_map(|temp| {
                if !temp.produced || temp.borrowed_dyn || temp.display_text || temp.binding.is_some() {
                    return None;
                }
                let direct = temp.value_reg == Some(owner);
                if direct {
                    temp.produced = false;
                }
                Some((temp.slot, direct))
            })
            .collect::<Vec<_>>();
        for (slot, direct) in slots {
            if direct {
                self.chunk.emit(ri16(Opcode::MovI, slot, 0));
            } else {
                self.chunk.emit(rrr(Opcode::Cmp, 0, slot, owner));
                let skip = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
                self.chunk.emit(ri16(Opcode::MovI, slot, 0));
                self.chunk.patch_jump(skip, self.chunk.len() as u16);
            }
        }
    }

    fn emit_expression_temporary_cleanup(&mut self, retained: Option<u8>) {
        let temps = self
            .expression_temporaries
            .iter()
            .filter(|temp| temp.produced)
            .cloned()
            .collect::<Vec<_>>();
        if temps.is_empty() {
            return;
        }
        let zero = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, zero, 0));
        // One copy register (block) per width serves every owner: a format
        // call with many `Display` texts must not take a register per text
        // on each exit path (plan C20ef review 3).
        let mut copies: HashMap<usize, u8> = HashMap::new();
        for temp in temps.into_iter().rev() {
            self.chunk.emit(rrr(Opcode::Cmp, 0, temp.slot, zero));
            let empty = self.chunk.emit(ri16(Opcode::Je, 0, 0));
            // A consumer copies what an arm yields out of its binding, so
            // the binding's own copy always ends here.
            let retained = retained.filter(|_| temp.binding.is_none());
            let transferred = retained.map(|owner| {
                self.chunk.emit(rrr(Opcode::Cmp, 0, temp.slot, owner));
                self.chunk.emit(ri16(Opcode::Je, 0, 0))
            });
            // A fixed-array owner is a register block (plan C35): its drop
            // reads every slot of the block (plan C20e review).
            let width = temp.action.inline_slots().max(1);
            let owner = match copies.get(&width) {
                Some(&owner) => owner,
                None => {
                    let owner = if width > 1 { self.reserve_reg_block(width) } else { self.alloc_reg() };
                    copies.insert(width, owner);
                    owner
                }
            };
            if width > 1 {
                self.emit_block_copy(owner, temp.slot, width);
            } else {
                self.chunk.emit(rrr(Opcode::Mov, owner, temp.slot, 0));
            }
            // Runtime state changes only on this path; compiling an early
            // return must not erase the success path's pending owners. The
            // slot is empty before a `free` hook runs: one that panics
            // unwinds through it (batch 16 review 2: the owner was destroyed
            // again).
            self.chunk.emit(ri16(Opcode::MovI, temp.slot, 0));
            self.emit_drop_action(owner, temp.action);
            let end = self.chunk.len() as u16;
            self.chunk.patch_jump(empty, end);
            if let Some(jump) = transferred {
                self.chunk.patch_jump(jump, end);
            }
        }
    }

    fn mark_consumed_expr(&mut self, expr: &Expr) {
        self.pending_consumption
            .insert((expr.span.start, expr.span.end));
        if let Some(temp) = self
            .expression_temporaries
            .iter_mut()
            .find(|temp| temp.holds_value_of(expr))
        {
            temp.consumed = true;
        }
        match &expr.node {
            ExprKind::Group(inner) | ExprKind::Cast { expr: inner, .. } => self.mark_consumed_expr(inner),
            // `?` consumes only an owned operand (it lowers that itself); a
            // `Copy` one (`op?` of `op: Option[i64]`) is read in place, or
            // its consumer's copy leaked (plan C20gx).
            ExprKind::Try { expr: inner } => {
                if self.consuming_match_type(inner).is_some() {
                    self.mark_consumed_expr(inner);
                }
            }
            ExprKind::ArrayLit(elems) => {
                for elem in elems {
                    self.mark_consumed_expr(elem);
                }
            }
            // An assignment arm yields nothing (plan C20bi).
            ExprKind::Match { arms, .. } => {
                for arm in arms {
                    if !crate::parser::ast::is_assignment_arm(&arm.expr) {
                        self.mark_consumed_expr(&arm.expr);
                    }
                }
            }
            _ => {}
        }
    }

    fn mark_consumed_value(&mut self, expr: &Expr, value: u8) {
        self.transfer_expression_temporary(value);
        self.mark_consumed_binding(expr, value);
    }

    /// The expression a place `root.a[i].b` starts from, when the storage it
    /// names is always initialized: a binding, a call result, or a safe
    /// exclusive reference (`rf(&w!).s`, `(*r).s`: plan C20ip). A raw pointer
    /// may point at storage never written.
    fn initialized_place_root<'e>(&self, place: &'e Expr) -> Option<&'e Expr> {
        match &place.node {
            ExprKind::Group(inner) => self.initialized_place_root(inner),
            // `x[0].f = v`: a field of a fixed array element.
            ExprKind::Field { object, .. } | ExprKind::Index { object, .. } => self.initialized_place_root(object),
            ExprKind::Ident(_) => Some(place),
            ExprKind::Call { .. } | ExprKind::MethodCall { .. } => {
                let ty = self.type_of_expr(place).map(|ty| self.resolve_type(&ty))?;
                (!matches!(ty, TypeKind::RawPtr { .. })).then_some(place)
            }
            // Only a reference it yields is assigned through (S07 otherwise).
            ExprKind::Match { .. } => {
                let ty = self.type_of_expr(place).map(|ty| self.resolve_type(&ty))?;
                matches!(ty, TypeKind::MutRef { .. }).then_some(place)
            }
            ExprKind::Unary { op: UnaryOpKind::Deref, expr: pointer } => {
                let ty = self.type_of_expr(pointer).map(|ty| self.resolve_type(&ty))?;
                matches!(ty, TypeKind::MutRef { .. }).then_some(place)
            }
            _ => None,
        }
    }

    /// The destruction a field assignment owes the field's previous value:
    /// for a field chain rooted at initialized storage (`w.a`, `self.slots`)
    /// whose type owns resources.
    fn replaced_field_drop(&self, target: &Expr) -> Option<DropAction> {
        let mut target = target;
        while let ExprKind::Group(inner) = &target.node {
            target = inner;
        }
        // `*p = value` through a safe exclusive reference destroys the value
        // it replaces (moves out through a dereference are rejected, so the
        // referent is always initialized). Raw pointers keep C semantics.
        if let ExprKind::Unary { op: UnaryOpKind::Deref, expr: pointer } = &target.node {
            return match self.type_of_expr(pointer).map(|ty| self.resolve_type(&ty)) {
                Some(TypeKind::MutRef { inner }) => self.drop_action_for_type(&inner.node),
                _ => None,
            };
        }
        // `a[i] = value` of a fixed array element destroys the element it
        // replaces (moves out of elements are rejected, so it is always
        // initialized).
        if let ExprKind::Index { object, .. } = &target.node {
            self.initialized_place_root(object)?;
            let container = self.type_of_expr(object).map(|ty| self.resolve_type(&ty));
            let element = match container {
                Some(TypeKind::Array { elem_ty, .. }) => elem_ty.node,
                Some(TypeKind::Ref { inner } | TypeKind::MutRef { inner }) => match self.resolve_type(&inner.node) {
                    TypeKind::Array { elem_ty, .. } => elem_ty.node,
                    _ => return None,
                },
                _ => return None,
            };
            // The old value is loaded as one slot: a multi-slot element (a
            // row of a nested fixed array) is not destroyed here.
            let element = self.resolve_type(&element);
            if crate::runtime_layout::runtime_value_layout(&element).slot_count() != Some(1) {
                return None;
            }
            return self.drop_action_for_type(&element);
        }
        let ExprKind::Field { object, name: field } = &target.node else {
            return None;
        };
        let root = self.initialized_place_root(object)?;
        // Inside a type's own `free` hook a field moved out of `self` has its
        // bit in the receiver's structural drop guard (D-028), so the
        // assignment destroys the old value only when it is still there
        // (plan C20al: it leaked).
        if matches!(&root.node, ExprKind::Ident(name) if name == "self")
            && self.compiling_destructor_hook()
            && !self.drop_local("self").is_some_and(|local| matches!(local.action, DropAction::Structural(_)))
        {
            return None;
        }
        let ty = self
            .type_of_expr(target)
            .or_else(|| self.declared_field_type(object, field))?;
        self.drop_action_for_type(&ty)
    }

    /// Whether this chunk is a type's consuming `free` hook (`T.free`,
    /// including specializations `T.free<...>` and QZI per-target copies
    /// `T.free@t<mask>`).
    fn compiling_destructor_hook(&self) -> bool {
        let name = crate::semantic::target_views::strip_variant_markers(&self.chunk.name);
        let base = name.split('<').next().unwrap_or(&name);
        base.ends_with(".free")
    }

    /// The declared type of `object.field`, from the object's struct type
    /// (with its type arguments substituted).
    fn declared_field_type(&self, object: &Expr, field: &str) -> Option<TypeKind> {
        let Some(TypeKind::Named { name, type_args }) =
            self.aggregate_type_of_span((object.span.start, object.span.end))
        else {
            return None;
        };
        let declared = self
            .struct_defs
            .get(&name)?
            .iter()
            .find(|(candidate, _)| candidate == field)?
            .1
            .clone();
        let substitution: HashMap<String, TypeKind> = self
            .struct_generic_params
            .get(&name)
            .into_iter()
            .flatten()
            .cloned()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        Some(self.resolve_type(&crate::semantic::typecheck::substitute_type_kind(
            &declared,
            &substitution,
        )))
    }

    /// A field moved out of a struct local (analysis allows it only in the
    /// local's own straight-line region): the local's cleanup now destroys
    /// the remaining fields and the storage shell, not the moved field.
    /// A place-level move clears the field's ownership in the local's drop
    /// guard: bit 0 means the value is live and bit `i + 1` that the i-th
    /// field of the local's structural plan (numbered depth first, so nested
    /// fields such as `p.inner.name` have their own bits) has moved out.
    /// Being a runtime mask, it is exact when the move happens on only some
    /// paths (inside an `if` or `match` arm).
    fn move_field_out_of_local(&mut self, root: &str, path: &[u16]) {
        let Some(local) = self.drop_local(root).cloned() else {
            return;
        };
        let DropAction::Structural(fields) = &local.action else {
            return;
        };
        let Some(index) = structural_bit_paths(fields).iter().position(|bits| bits == path) else {
            return;
        };
        if index + 1 >= 63 {
            self.codegen_error.get_or_insert_with(|| {
                format!("`{root}` has too many owned fields for place-level moves")
            });
            return;
        }
        let bit = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, bit, 1));
        let shift = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, shift, (index + 1) as u16));
        self.chunk.emit(rrr(Opcode::Shl, bit, bit, shift));
        self.chunk.emit(rrr(Opcode::Or, local.initialized, local.initialized, bit));
        self.field_moved_guards.insert(local.initialized);
    }

    /// `root[k]` with an integer literal index: the local and the index
    /// (D-048 element moves).
    fn constant_element_of_local(&self, expr: &Expr) -> Option<(String, u64)> {
        let ExprKind::Index { object, indices } = &strip_codegen_groups(expr).node else {
            return None;
        };
        let ExprKind::Ident(root) = &strip_codegen_groups(object).node else {
            return None;
        };
        let [index] = indices.as_slice() else { return None };
        let ExprKind::Literal(Literal::Int(index)) = strip_codegen_groups(index).node else {
            return None;
        };
        Some((root.clone(), index))
    }

    /// An element moved out of a local fixed array (D-048): bit `k + 1` of
    /// the array's drop guard marks element `k` moved, as for a field.
    fn move_element_out_of_local(&mut self, root: &str, index: u64) {
        let Some(local) = self.drop_local(root).cloned() else {
            return;
        };
        let DropAction::FixedArray { len, .. } = &local.action else {
            return;
        };
        if index >= u64::from(*len) {
            return;
        }
        if index + 1 >= 63 {
            self.codegen_error.get_or_insert_with(|| {
                format!("`{root}` has too many elements for element moves")
            });
            return;
        }
        let bit = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, bit, 1));
        let shift = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, shift, (index + 1) as u16));
        self.chunk.emit(rrr(Opcode::Shl, bit, bit, shift));
        self.chunk.emit(rrr(Opcode::Or, local.initialized, local.initialized, bit));
        self.field_moved_guards.insert(local.initialized);
    }

    /// For an assignment to `root[k]` of a local fixed array some element
    /// has moved out of: the guard and the element's bit (D-048).
    fn moved_element_bit(&mut self, target: &Expr) -> Option<(u8, u8)> {
        let (root, index) = self.constant_element_of_local(target)?;
        let local = self.drop_local(&root).cloned()?;
        if !self.field_moved_guards.contains(&local.initialized)
            || !matches!(local.action, DropAction::FixedArray { .. })
            || index + 1 >= 63
        {
            return None;
        }
        let bit = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, bit, 1));
        let shift = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, shift, (index + 1) as u16));
        self.chunk.emit(rrr(Opcode::Shl, bit, bit, shift));
        Some((local.initialized, bit))
    }

    /// For an assignment to `root.a.b` of a local some field has moved out
    /// of: its drop guard, a register holding the moved bits of `a.b` and of
    /// every field nested in it, whether `a.b` itself has a bit (it may have
    /// moved out whole), and the bit paths of the local's plan.
    fn moved_field_bits(&mut self, target: &Expr) -> Option<MovedFieldBits> {
        let (root, path) = self.field_chain_offsets(target)?;
        let local = self.drop_local(&root).cloned()?;
        if !self.field_moved_guards.contains(&local.initialized) {
            return None;
        }
        let DropAction::Structural(fields) = &local.action else {
            return None;
        };
        let bits = structural_bit_paths(fields);
        let mut mask: u64 = 0;
        let mut own = None;
        for (index, bit_path) in bits.iter().enumerate() {
            if bit_path.starts_with(&path) && index + 1 < 63 {
                mask |= 1 << (index + 1);
                if bit_path.len() == path.len() {
                    own = Some(1u64 << (index + 1));
                }
            }
        }
        if mask == 0 {
            return None;
        }
        let load = |this: &mut Self, value: u64| {
            let reg = this.alloc_reg();
            this.chunk.emit(ri16(Opcode::MovI, reg, 0));
            let shift = this.alloc_reg();
            for index in (0..63).filter(|index| value & (1 << index) != 0) {
                let bit = this.alloc_reg();
                this.chunk.emit(ri16(Opcode::MovI, bit, 1));
                this.chunk.emit(ri16(Opcode::MovI, shift, index as u16));
                this.chunk.emit(rrr(Opcode::Shl, bit, bit, shift));
                this.chunk.emit(rrr(Opcode::Or, reg, reg, bit));
            }
            reg
        };
        let own = own.map(|value| load(self, value));
        let mask = load(self, mask);
        Some(MovedFieldBits { guard: local.initialized, own, mask, path, bits })
    }

    /// The local and field offsets of a field chain `root.a.b`. The borrow
    /// checker sees through parentheses, and so must the moved-field bits.
    fn field_chain_offsets(&mut self, expr: &Expr) -> Option<(String, Vec<u16>)> {
        fn ungrouped(mut expr: &Expr) -> &Expr {
            while let ExprKind::Group(inner) = &expr.node {
                expr = inner;
            }
            expr
        }
        let ExprKind::Field { object, name } = &ungrouped(expr).node else {
            return None;
        };
        let object = ungrouped(object);
        let (root, mut path) = match &object.node {
            ExprKind::Ident(root) => (root.clone(), Vec::new()),
            ExprKind::Field { .. } => self.field_chain_offsets(object)?,
            _ => return None,
        };
        path.push(self.field_offset(object, name));
        Some((root, path))
    }

    fn mark_consumed_binding(&mut self, expr: &Expr, value: u8) {
        // Its consumer received a copy: the place keeps its own value.
        if self.copied_values.contains(&(expr.span.start, expr.span.end)) {
            return;
        }
        match &expr.node {
            // A `match` receiver only lends it (plan C20ia).
            ExprKind::Ident(_) if self.lent_arms.contains(&(expr.span.start, expr.span.end)) => {}
            ExprKind::Ident(name) => {
                if let Some(local) = self.drop_local(name).cloned() {
                    if local.reg == value {
                        self.chunk.emit(ri16(Opcode::MovI, local.initialized, 0));
                    } else {
                        // The other match arm may hold an uninitialized or moved
                        // binding. Do not read its value unless its guard is set.
                        let empty = self.chunk.emit(ri16(Opcode::Jz, local.initialized, 0));
                        self.chunk.emit(rrr(Opcode::Cmp, 0, local.reg, value));
                        let different = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
                        self.chunk.emit(ri16(Opcode::MovI, local.initialized, 0));
                        let end = self.chunk.len() as u16;
                        self.chunk.patch_jump(empty, end);
                        self.chunk.patch_jump(different, end);
                    }
                }
            }
            ExprKind::Field { .. } => {
                if let Some((root, path)) = self.field_chain_offsets(expr) {
                    self.move_field_out_of_local(&root, &path);
                }
            }
            ExprKind::Index { .. } => {
                if let Some((root, index)) = self.constant_element_of_local(expr) {
                    self.move_element_out_of_local(&root, index);
                }
            }
            ExprKind::Group(inner) | ExprKind::Cast { expr: inner, .. } => self.mark_consumed_binding(inner, value),
            // `?` marks an operand it takes itself. A `Copy` one it reads in
            // place stays with its owner: `const x = w.t?;` leaked `w.t`
            // (plan C20jn).
            ExprKind::Try { .. } => {}
            ExprKind::Assign { target, .. } => self.mark_consumed_binding(target, value),
            // An assignment arm yields nothing (plan C20bi): its target
            // keeps the value.
            ExprKind::Match { arms, .. } => {
                for arm in arms {
                    if !crate::parser::ast::is_assignment_arm(&arm.expr) {
                        self.mark_consumed_arm_binding(&arm.expr, value);
                    }
                }
            }
            _ => {}
        }
    }

    /// A `match` arm's value moved out only if that arm ran: like the
    /// identifier case of `mark_consumed_binding`, a field is marked moved
    /// only when it still holds the produced value (owned values are
    /// distinct allocations), so the other arms leave it owned.
    fn mark_consumed_arm_binding(&mut self, expr: &Expr, value: u8) {
        if self.copied_values.contains(&(expr.span.start, expr.span.end)) {
            return;
        }
        match &expr.node {
            ExprKind::Field { .. } => {
                let Some((root, path)) = self.field_chain_offsets(expr) else {
                    return;
                };
                let Some(local) = self.drop_local(&root).cloned() else {
                    return;
                };
                if !matches!(local.action, DropAction::Structural(_)) {
                    return;
                }
                let empty = self.chunk.emit(ri16(Opcode::Jz, local.initialized, 0));
                let mut current = local.reg;
                for offset in &path {
                    let next = self.alloc_reg();
                    self.chunk.emit(field_load(next, current, *offset));
                    current = next;
                }
                self.chunk.emit(rrr(Opcode::Cmp, 0, current, value));
                let different = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
                self.move_field_out_of_local(&root, &path);
                let end = self.chunk.len() as u16;
                self.chunk.patch_jump(empty, end);
                self.chunk.patch_jump(different, end);
            }
            // An element moves out only if it still holds the produced value.
            ExprKind::Index { .. } => {
                let Some((root, index)) = self.constant_element_of_local(expr) else {
                    return;
                };
                let Some(local) = self.drop_local(&root).cloned() else {
                    return;
                };
                let DropAction::FixedArray { element_slots, .. } = &local.action else {
                    return;
                };
                let Some(element) = usize::try_from(index)
                    .ok()
                    .and_then(|index| index.checked_mul(usize::from(*element_slots)))
                    .and_then(|offset| u8::try_from(usize::from(local.reg) + offset).ok())
                else {
                    return;
                };
                let empty = self.chunk.emit(ri16(Opcode::Jz, local.initialized, 0));
                self.chunk.emit(rrr(Opcode::Cmp, 0, element, value));
                let different = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
                self.move_element_out_of_local(&root, index);
                let end = self.chunk.len() as u16;
                self.chunk.patch_jump(empty, end);
                self.chunk.patch_jump(different, end);
            }
            ExprKind::Group(inner) => self.mark_consumed_arm_binding(inner, value),
            // `place?` already consumed its operand where the arm evaluated
            // it; its value is the payload, so the place's own guard must not
            // be cleared again on the join (the other arm's place leaked).
            ExprKind::Try { .. } => {}
            _ => self.mark_consumed_binding(expr, value),
        }
    }

    fn emit_scope_cleanup(&mut self) {
        let Some(scope) = self.drop_scopes.last().cloned() else {
            return;
        };
        for local in scope.iter().rev() {
            self.emit_guarded_local_drop(local, local.action.clone());
        }
    }

    fn emit_all_cleanup(&mut self) {
        self.emit_expression_temporary_cleanup(None);
        self.emit_cleanup_from_depth(0);
    }

    /// Runtime guards carry branch-local initialization and transfer state.
    fn emit_cleanup_from_depth(&mut self, first: usize) {
        debug_assert!(first <= self.drop_scopes.len());
        for depth in (first..self.drop_scopes.len()).rev() {
            let locals = self.drop_scopes[depth].clone();
            for local in locals.iter().rev() {
                self.emit_guarded_local_drop(local, local.action.clone());
            }
        }
    }

    fn emit_all_cleanup_except_structural_field(&mut self, local_name: &str, offset: u16) {
        self.emit_expression_temporary_cleanup(None);
        let returned_binding = self.drop_local(local_name).map(|local| local.reg);
        for depth in (0..self.drop_scopes.len()).rev() {
            for local in self.drop_scopes[depth].clone().iter().rev() {
                let action = if local.name == local_name && Some(local.reg) == returned_binding {
                    let DropAction::Structural(fields) = &local.action else {
                        self.codegen_error.get_or_insert_with(|| {
                            format!("returning `{local_name}` field requires structural receiver cleanup")
                        });
                        continue;
                    };
                    // A field already moved out of the local (place-level
                    // move) is no longer part of its cleanup.
                    let mut remaining = fields.clone();
                    remaining.retain(|field| field.offset != offset);
                    DropAction::Structural(remaining)
                } else {
                    local.action.clone()
                };
                let run_hook = !(local.name == local_name && Some(local.reg) == returned_binding);
                self.emit_guarded_local_drop_with(local, action, run_hook);
            }
        }
    }

    fn returned_structural_field(&mut self, expr: &Expr) -> Option<(String, u16)> {
        let ExprKind::Field { object, name } = &expr.node else {
            return None;
        };
        let ExprKind::Ident(local_name) = &object.node else {
            return None;
        };
        self.drop_local(local_name)?;
        let key = (object.span.start, object.span.end);
        let Some(TypeKind::Named {
            name: struct_name,
            type_args,
        }) = self.aggregate_type_of_span(key)
        else {
            self.codegen_error.get_or_insert_with(|| {
                format!("cannot resolve aggregate type for returned `{local_name}.{name}` field")
            });
            return None;
        };
        let Some(offset) = self
            .struct_offsets_for(&struct_name, &type_args)
            .iter()
            .find(|(field, _)| field == name)
            .and_then(|(_, offset)| u16::try_from(*offset).ok())
        else {
            self.codegen_error.get_or_insert_with(|| {
                format!("cannot resolve layout for returned `{struct_name}.{name}` field")
            });
            return None;
        };
        self.drop_scopes
            .iter()
            .rev()
            .flatten()
            .rev()
            .find(|local| {
                local.name == *local_name
                    && self.regs.get(local_name) == Some(&local.reg)
                    && matches!(
                        &local.action,
                        DropAction::Structural(fields)
                            if fields.iter().any(|field| field.offset == offset)
                    )
            })
            .map(|_| (local_name.clone(), offset))
    }

    fn has_cleanup_bindings(&self) -> bool {
        self.drop_scopes.iter().any(|scope| !scope.is_empty())
    }

    /// Emit an indirect call through a register, dispatching via env-wrapper convention
    /// when `callee_reg` is a closure environment struct pointer.
    /// Register slots of each parameter and of the result of a `fn` type
    /// (1 for unknown types).
    fn fn_type_slots(&self, fn_ty: Option<&TypeKind>) -> (Vec<usize>, usize) {
        let slots = |ty: &TypeKind| {
            crate::runtime_layout::runtime_value_layout(&self.resolve_type(ty))
                .slot_count()
                .unwrap_or(1)
        };
        match fn_ty.map(|ty| self.resolve_type(ty)) {
            Some(TypeKind::Fn { params, return_ty }) => (
                params.iter().map(|param| slots(&param.node).max(1)).collect(),
                slots(&return_ty.node),
            ),
            _ => (Vec::new(), 1),
        }
    }

    /// The chunk a named function value dispatches to:
    /// `(env, [sret], param slots...)` forwarded to `target` with the
    /// direct-call ABI (`[sret], param slots...`).
    fn function_value_forwarder(&self, name: &str, target: &str, fn_ty: Option<&TypeKind>) -> Chunk {
        // The target's own recorded layout is authoritative; the value's
        // `fn` type is the fallback.
        let (params, result_slots) = match self.fn_value_layouts.get(target) {
            Some(layout) => (
                layout
                    .params
                    .iter()
                    .map(|param| param.layout.slot_count().unwrap_or(1).max(1))
                    .collect::<Vec<_>>(),
                layout.result.layout.slot_count().unwrap_or(1),
            ),
            None => self.fn_type_slots(fn_ty),
        };
        let sret = usize::from(result_slots > 1);
        let forwarded = sret + params.iter().sum::<usize>();
        let mut chunk = Chunk::with_params(name, forwarded + 1);
        for register in 1..=forwarded {
            chunk.emit(rrr(Opcode::CallArg, register as u8, 0, 0));
        }
        chunk.emit_named_call(target, 0, result_slots.max(1) as u8);
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        chunk
    }

    /// Call through a `fn` value (an environment whose word 0 is the code
    /// address): `(env, [sret], param slots...)`. Returns the result's first
    /// register (`dst`, or a new block for a multi-slot result).
    fn emit_indirect_call(&mut self, dst: u8, callee_reg: u8, arg_regs: &[u8], fn_ty: Option<&TypeKind>) -> u8 {
        for &reg in arg_regs {
            self.transfer_expression_temporary(reg);
        }
        let (param_slots, result_slots) = self.fn_type_slots(fn_ty);
        // All fn-ptr values use env struct representation: {fn_ptr at offset 0, captures...}.
        // Always do env dispatch: load fn_ptr from env[0], pass env as hidden first arg.
        let fn_ptr_reg = self.alloc_reg();
        self.chunk.emit(rrr(
            Opcode::FieldLoad,
            fn_ptr_reg,
            callee_reg,
            ENUM_DISCRIM_OFFSET,
        ));
        let sret_base = (result_slots > 1).then(|| {
            let base = self.reserve_reg_block(result_slots);
            let pointer = self.alloc_reg();
            self.chunk
                .emit(mem_lea_block(base, pointer, 0, result_slots as u8));
            (base, pointer)
        });
        self.chunk.emit(rrr(Opcode::CallArg, callee_reg, 0, 0));
        if let Some((_, pointer)) = sret_base {
            self.chunk.emit(rrr(Opcode::CallArg, pointer, 0, 0));
        }
        for (index, &r) in arg_regs.iter().enumerate() {
            let slots = param_slots.get(index).copied().unwrap_or(1);
            for slot in 0..slots {
                self.chunk.emit(rrr(Opcode::CallArg, r + slot as u8, 0, 0));
            }
        }
        self.chunk.emit(rrr(Opcode::CallReg, dst, fn_ptr_reg, 0));
        match sret_base {
            Some((base, _)) => base,
            None => dst,
        }
    }

    fn emit_c_indirect_call(
        &mut self,
        dst: u8,
        callee_reg: u8,
        arg_regs: &[u8],
        signature: AbiSignature,
    ) {
        for &reg in arg_regs {
            self.chunk.emit(rrr(Opcode::CallArg, reg, 0, 0));
        }
        let signature_index =
            self.chunk
                .add_constant(ConstPoolEntry::ForeignSymbol(ForeignSymbol {
                    symbol: "<function-pointer>".to_string(),
                    signature,
                }));
        self.chunk
            .emit(call_c_reg(dst, callee_reg, signature_index));
    }

    fn emit_c_callback_address(&mut self, resolved_name: &str) -> Option<u8> {
        if !self.fn_index.contains_key(resolved_name) {
            return None;
        }
        let adapter_name = export_adapter_name(resolved_name);
        let dst = self.alloc_reg();
        let constant = self
            .chunk
            .add_constant(ConstPoolEntry::FnAddr(adapter_name));
        self.chunk.emit(ri16(Opcode::MovConst, dst, constant));
        Some(dst)
    }

    // ── Block / statement ──

    /// Compile an else-if / else chain.  `end_jumps` collects the `Jmp`
    /// instructions emitted after each branch's then-block; they are all
    /// patched to the final end-of-chain address by the caller.
    fn compile_else_if_chain(
        &mut self,
        else_if: &[(Expr, Block)],
        else_block: &Option<Block>,
        end_jumps: &mut Vec<usize>,
    ) -> bool {
        if else_if.is_empty() {
            return if let Some(eb) = else_block {
                self.compile_block(eb)
            } else {
                false
            };
        }
        let (cond, block) = &else_if[0];
        let rest = &else_if[1..];
        let cond_key = (cond.span.start, cond.span.end);
        if let Some(ConstValue::Bool(b)) = self.const_map.get(&cond_key).cloned() {
            if b {
                let returns = self.compile_block(block);
                let jmp = self.chunk.emit(ri16(Opcode::Jmp, 0, 0));
                end_jumps.push(jmp);
                return returns;
            }
            return self.compile_else_if_chain(rest, else_block, end_jumps);
        }
        let jump_else = self.compile_condition_jump(cond, true);
        let block_returns = self.compile_block(block);
        let jmp = self.chunk.emit(ri16(Opcode::Jmp, 0, 0));
        end_jumps.push(jmp);
        self.chunk.patch_jump(jump_else, self.chunk.len() as u16);
        let rest_returns = self.compile_else_if_chain(rest, else_block, end_jumps);
        block_returns && rest_returns
    }

    fn compile_block(&mut self, block: &Block) -> bool {
        let previous_regs = self.regs.clone();
        let previous_types = self.local_types.clone();
        self.drop_scopes.push(Vec::new());
        let mut exits = false;
        for stmt in &block.stmts {
            if self.compile_stmt(stmt) {
                exits = true;
                break;
            }
        }
        if !exits {
            self.emit_scope_cleanup();
        }
        self.drop_scopes.pop();
        self.refresh_pad();
        self.regs = previous_regs;
        self.local_types = previous_types;
        exits
    }

    /// Reports a known terminal transfer (return, break, or continue).
    fn compile_stmt(&mut self, stmt: &Stmt) -> bool {
        let first_statement_reg = self.next_reg;
        let terminal = self.compile_stmt_inner(stmt);
        self.release_statement_temporaries(first_statement_reg);
        terminal
            || self
                .terminal_statements
                .contains(&(stmt.span.start, stmt.span.end))
    }

    /// After a statement, its expression temporaries are dead: hand their
    /// register numbers back, keeping every register still owned by a live
    /// binding, cleanup slot or closure environment. Linear-scan allocation
    /// later assigns physical slots, so a reused number is just another
    /// non-overlapping live range. Without this, long functions exhausted the
    /// 255-register QZI encoding even though few values were live at once.
    fn release_statement_temporaries(&mut self, first_statement_reg: u16) {
        if self.codegen_error.is_some() {
            return;
        }
        let mut live_end = first_statement_reg;
        let mut keep = |start: u8, width: usize| {
            live_end = live_end.max(start as u16 + width.max(1) as u16);
        };
        for &reg in self.regs.values() {
            keep(reg, self.binding_slots.get(&reg).copied().unwrap_or(1));
        }
        for scope in &self.drop_scopes {
            for local in scope {
                keep(local.reg, self.binding_slots.get(&local.reg).copied().unwrap_or(1));
                keep(local.initialized, 1);
            }
        }
        for &reg in &self.closure_env_regs {
            keep(reg, 1);
        }
        for temporary in &self.expression_temporaries {
            keep(temporary.slot, 1);
            if let Some(reg) = temporary.value_reg {
                keep(reg, 1);
            }
        }
        if live_end < self.next_reg {
            self.reg_high_water = self.reg_high_water.max(self.next_reg);
            // Width records of released registers must not describe a later
            // value that reuses the same number.
            self.binding_slots.retain(|&reg, _| (reg as u16) < live_end);
            self.next_reg = live_end;
        }
    }

    fn compile_stmt_inner(&mut self, stmt: &Stmt) -> bool {
        match &stmt.node {
            StmtKind::Var {
                name, ty, value, ..
            } => {
                if let Some(expr) = value {
                    let declared = ty.as_ref().map(|t| self.resolve_type(&t.node));
                    let early = self.reserve_scalar_binding(declared.as_ref(), expr);
                    self.mark_consumed_expr(expr);
                    let src = self.compile_expr(expr);
                    let coerced = self.coerce_declared_value(src, expr, ty.as_ref());
                    let local_ty = ty
                        .as_ref()
                        .map(|t| self.resolve_type(&t.node))
                        .or_else(|| self.type_of_span((expr.span.start, expr.span.end)));
                    // A binding is a new storage location when it copies an existing
                    // value. Fixed-array literals already produce a fresh contiguous
                    // block, so the binding can take that block directly; other fixed
                    // array initializers require an element-wise block copy.
                    let slots = self.value_slot_count(expr);
                    let reg = if let Some(ty) =
                        local_ty.as_ref().filter(|ty| is_multi_slot_value(ty))
                    {
                        if matches!(expr.node, ExprKind::ArrayLit(_)) {
                            self.regs.insert(name.clone(), coerced);
                            coerced
                        } else {
                            let block_length = crate::runtime_layout::runtime_value_layout(ty)
                                .slot_count()
                                .unwrap_or(0);
                            let base = self.reserve_reg_block(block_length);
                            self.regs.insert(name.clone(), base);
                            self.emit_block_copy(base, coerced, block_length);
                            base
                        }
                    } else {
                        let reg = self.bind_reserved(name.clone(), early);
                        if reg != coerced {
                            self.chunk.emit(rrr(Opcode::Mov, reg, coerced, 0));
                        }
                        reg
                    };
                    if let Some(local_ty) = local_ty.clone() {
                        self.local_types.insert(name.clone(), local_ty);
                    }
                    self.binding_slots.insert(reg, slots);
                    self.register_reserved_drop_local(name, reg, local_ty, early);
                } else {
                    let local_ty = ty.as_ref().map(|t| self.resolve_type(&t.node));
                    let reg = if let Some(ty) =
                        local_ty.as_ref().filter(|ty| is_multi_slot_value(ty))
                    {
                        let block_length = crate::runtime_layout::runtime_value_layout(ty)
                            .slot_count()
                            .unwrap_or(0);
                        let base = self.reserve_reg_block(block_length);
                        self.regs.insert(name.clone(), base);
                        base
                    } else {
                        self.bind(name.clone())
                    };
                    if let Some(local_ty) = local_ty.clone() {
                        self.local_types.insert(name.clone(), local_ty);
                    }
                    if let Some(slots) = local_ty
                        .as_ref()
                        .and_then(|ty| crate::runtime_layout::runtime_value_layout(ty).slot_count())
                    {
                        self.binding_slots.insert(reg, slots);
                    }
                    self.register_uninitialized_drop_local(name, reg, local_ty);
                }
                false
            }
            StmtKind::Const { name, ty, value, .. } => {
                let declared = match ty.as_ref().map(|ty| self.resolve_type(&ty.node)) {
                    declared @ Some(TypeKind::Dyn { .. }) => declared,
                    _ => None,
                };
                let early = self.reserve_scalar_binding(declared.as_ref(), value);
                self.mark_consumed_expr(value);
                let src = self.compile_expr(value);
                let src = self.coerce_declared_value(src, value, ty.as_ref());
                // An initializer without its own type (`Option.None`) takes
                // the declared one; otherwise the binding would own nothing.
                let local_ty = match ty.as_ref().map(|ty| self.resolve_type(&ty.node)) {
                    Some(declared @ TypeKind::Dyn { .. }) => Some(declared),
                    declared => self
                        .type_of_span((value.span.start, value.span.end))
                        .or(declared),
                };
                let slots = self.value_slot_count(value);
                let reg = if let Some(ty) =
                    local_ty.as_ref().filter(|ty| is_multi_slot_value(ty))
                {
                    if matches!(value.node, ExprKind::ArrayLit(_)) {
                        self.regs.insert(name.clone(), src);
                        src
                    } else {
                        let block_length = crate::runtime_layout::runtime_value_layout(ty)
                            .slot_count()
                            .unwrap_or(0);
                        let base = self.reserve_reg_block(block_length);
                        self.regs.insert(name.clone(), base);
                        self.emit_block_copy(base, src, block_length);
                        base
                    }
                } else {
                    let reg = self.bind_reserved(name.clone(), early);
                    if reg != src {
                        self.chunk.emit(rrr(Opcode::Mov, reg, src, 0));
                    }
                    reg
                };
                if let Some(local_ty) = local_ty.clone() {
                    self.local_types.insert(name.clone(), local_ty);
                }
                self.binding_slots.insert(reg, slots);
                self.register_reserved_drop_local(name, reg, local_ty, early);
                false
            }
            StmtKind::Return(expr) => {
                let result_slots = self.result_slot_count();
                let result_base = self.result_base_reg();
                if let Some(expr) = expr {
                    let returned_field = self.returned_structural_field(expr);
                    self.mark_consumed_expr(expr);
                    let src = self.compile_expr(expr);
                    // A `Copy` field was copied out: the local still owns its
                    // own (`ret w.t` of an `Option[i64]` leaked it, plan
                    // C20ja).
                    let returned_field = returned_field
                        .filter(|_| !self.copied_values.contains(&(expr.span.start, expr.span.end)));
                    if result_slots > 1 {
                        if self.has_cleanup_bindings() {
                            let tmp_base = self.reserve_reg_block(result_slots);
                            self.emit_block_copy(tmp_base, src, result_slots);
                            if let Some((local_name, offset)) = returned_field.as_ref() {
                                self.emit_all_cleanup_except_structural_field(local_name, *offset);
                            } else {
                                self.emit_all_cleanup();
                            }
                            self.emit_block_copy(result_base, tmp_base, result_slots);
                        } else if src != result_base {
                            self.emit_block_copy(result_base, src, result_slots);
                        }
                    } else if self.has_cleanup_bindings() {
                        let tmp = self.alloc_reg();
                        self.chunk.emit(rrr(Opcode::Mov, tmp, src, 0));
                        if let Some((local_name, offset)) = returned_field.as_ref() {
                            self.emit_all_cleanup_except_structural_field(local_name, *offset);
                        } else {
                            self.emit_all_cleanup();
                        }
                        if tmp != 0 {
                            self.chunk.emit(rrr(Opcode::Mov, 0, tmp, 0));
                        }
                    } else if src != 0 {
                        self.chunk.emit(rrr(Opcode::Mov, 0, src, 0));
                    }
                } else {
                    self.emit_all_cleanup();
                    self.chunk.emit(ri16(Opcode::MovI, 0, 0));
                }
                let mut ret = rrr(Opcode::Ret, 0, 0, 0);
                ret.flags = result_slots as u8;
                self.chunk.emit(ret);
                true
            }
            StmtKind::ExprStmt(expr) => {
                // A discarded `match` result is destroyed here, so an arm
                // yielding an outer owner (`match k { 1: a, _: b };`) moves
                // it (review 2026-12-09: it was destroyed twice).
                if matches!(expr.node, ExprKind::Match { .. }) && !self.expr_has_retained_storage(expr) {
                    self.mark_consumed_expr(expr);
                }
                let result = self.compile_expr(expr);
                self.cleanup_discarded_owned_value(expr, result);
                false
            }
            StmtKind::CfgBlock { body, condition } => {
                if cfg_condition_matches(condition) {
                    self.compile_block(body)
                } else {
                    false
                }
            }
            StmtKind::If {
                condition,
                then_block,
                else_if,
                else_block,
            } => {
                // Constant-condition elimination: skip the dead branch entirely.
                let cond_key = (condition.span.start, condition.span.end);
                if let Some(ConstValue::Bool(b)) = self.const_map.get(&cond_key).cloned() {
                    if b {
                        return self.compile_block(then_block);
                    }
                    let mut end_jumps = Vec::new();
                    let returns = self.compile_else_if_chain(else_if, else_block, &mut end_jumps);
                    for jmp in end_jumps {
                        self.chunk.patch_jump(jmp, self.chunk.len() as u16);
                    }
                    return returns;
                }

                // Emit condition + jump-if-false past the then block.
                let jump_else = self.compile_condition_jump(condition, true);
                let then_returns = self.compile_block(then_block);
                let mut end_jumps = vec![self.chunk.emit(ri16(Opcode::Jmp, 0, 0))];
                self.chunk.patch_jump(jump_else, self.chunk.len() as u16);

                let chain_returns = self.compile_else_if_chain(else_if, else_block, &mut end_jumps);
                for jmp in end_jumps {
                    self.chunk.patch_jump(jmp, self.chunk.len() as u16);
                }
                then_returns && chain_returns
            }
            StmtKind::Break | StmtKind::Continue => {
                if let Some(depth) = self.loop_stack.last().map(|frame| frame.cleanup_depth) {
                    self.emit_cleanup_from_depth(depth);
                    let jmp = self.chunk.emit(ri16(Opcode::Jmp, 0, 0));
                    let frame = self.loop_stack.last_mut().expect("loop frame");
                    if matches!(&stmt.node, StmtKind::Break) {
                        frame.break_jumps.push(jmp);
                    } else {
                        frame.continue_jumps.push(jmp);
                    }
                }
                true
            }
            StmtKind::For { kind, body } => {
                if let ForLoop::Cond {
                    condition: Some(condition),
                } = kind
                    && self
                        .const_map
                        .get(&(condition.span.start, condition.span.end))
                        == Some(&ConstValue::Bool(false))
                {
                    return false;
                }
                let previous_regs = self.regs.clone();
                let previous_types = self.local_types.clone();
                self.drop_scopes.push(Vec::new());
                match kind {
                    ForLoop::Cond { condition: None } => {
                        let loop_top = self.chunk.len() as u16;
                        self.loop_stack
                            .push(LoopFrame::new(self.drop_scopes.len()));
                        self.compile_block(body);
                        let frame = self.loop_stack.pop().unwrap();
                        for jmp in &frame.continue_jumps {
                            self.chunk.patch_jump(*jmp, loop_top);
                        }
                        self.chunk.emit(ri16(Opcode::Jmp, 0, loop_top));
                        let exit_pos = self.chunk.len() as u16;
                        for jmp in &frame.break_jumps {
                            self.chunk.patch_jump(*jmp, exit_pos);
                        }
                    }
                    ForLoop::Cond {
                        condition: Some(condition),
                    } => {
                        let loop_top = self.chunk.len() as u16;
                        let jump_exit = self.compile_condition_jump(condition, true);
                        self.loop_stack
                            .push(LoopFrame::new(self.drop_scopes.len()));
                        self.compile_block(body);
                        let frame = self.loop_stack.pop().unwrap();
                        for jmp in &frame.continue_jumps {
                            self.chunk.patch_jump(*jmp, loop_top);
                        }
                        self.chunk.emit(ri16(Opcode::Jmp, 0, loop_top));
                        let exit_pos = self.chunk.len() as u16;
                        self.chunk.patch_jump(jump_exit, exit_pos);
                        for jmp in &frame.break_jumps {
                            self.chunk.patch_jump(*jmp, exit_pos);
                        }
                    }
                    ForLoop::CStyle {
                        init,
                        condition,
                        update,
                    } => {
                        if let Some(init_stmt) = init {
                            self.compile_stmt(init_stmt);
                        }
                        let loop_top = self.chunk.len() as u16;
                        let jump_exit = condition
                            .as_ref()
                            .map(|cond| self.compile_condition_jump(cond, true));
                        self.loop_stack
                            .push(LoopFrame::new(self.drop_scopes.len()));
                        self.compile_block(body);
                        let frame = self.loop_stack.pop().unwrap();
                        let continue_pos = self.chunk.len() as u16;
                        for jmp in &frame.continue_jumps {
                            self.chunk.patch_jump(*jmp, continue_pos);
                        }
                        if let Some(upd) = update {
                            self.compile_expr(upd);
                        }
                        self.chunk.emit(ri16(Opcode::Jmp, 0, loop_top));
                        let exit_pos = self.chunk.len() as u16;
                        if let Some(je) = jump_exit {
                            self.chunk.patch_jump(je, exit_pos);
                        }
                        for jmp in &frame.break_jumps {
                            self.chunk.patch_jump(*jmp, exit_pos);
                        }
                    }
                    ForLoop::Each { vars, iter, .. } => match iter {
                        ForIter::Range {
                            start,
                            end,
                            inclusive,
                        } => {
                            let loop_var = vars.first().map(|s| s.as_str()).unwrap_or("_");
                            let r_start = self.compile_value(start);
                            let r_end = self.compile_value(end);
                            let r_i = self.bind(loop_var.to_string());
                            if r_start != r_i {
                                self.chunk.emit(rrr(Opcode::Mov, r_i, r_start, 0));
                            }
                            let loop_top = self.chunk.len() as u16;
                            self.chunk.emit(rrr(Opcode::Cmp, 0, r_i, r_end));
                            let exit_opcode = if *inclusive { Opcode::Jg } else { Opcode::Jge };
                            let jump_exit = self.chunk.emit(ri16(exit_opcode, 0, 0));
                            self.loop_stack
                                .push(LoopFrame::new(self.drop_scopes.len()));
                            self.compile_block(body);
                            let frame = self.loop_stack.pop().unwrap();
                            let continue_pos = self.chunk.len() as u16;
                            for jmp in &frame.continue_jumps {
                                self.chunk.patch_jump(*jmp, continue_pos);
                            }
                            // `..=` stops after the last value instead of
                            // incrementing past it (which overflows at MAX).
                            let jump_last = inclusive.then(|| {
                                self.chunk.emit(rrr(Opcode::Cmp, 0, r_i, r_end));
                                self.chunk.emit(ri16(Opcode::Je, 0, 0))
                            });
                            self.chunk.emit(rrr(Opcode::Inc, r_i, r_i, 0));
                            self.chunk.emit(ri16(Opcode::Jmp, 0, loop_top));
                            let exit_pos = self.chunk.len() as u16;
                            self.chunk.patch_jump(jump_exit, exit_pos);
                            if let Some(jump_last) = jump_last {
                                self.chunk.patch_jump(jump_last, exit_pos);
                            }
                            for jmp in &frame.break_jumps {
                                self.chunk.patch_jump(*jmp, exit_pos);
                            }
                        }
                        ForIter::Iter(expr) => {
                            let iter_key = (expr.span.start, expr.span.end);
                            let mut iter_ty = self
                                .type_of_span(iter_key)
                                .map(|ty| self.resolve_type(&ty));
                            let original_expr = expr.clone();
                            let mut expr = expr;
                            // `for x : r` with `r: &[T; N]`: walk the
                            // referent (it was walked as a register block
                            // and crashed or ran no iterations: plan C31).
                            let mut array_reference = None;
                            let is_borrow =
                                if let Some(TypeKind::Ref { inner } | TypeKind::MutRef { inner }) =
                                    &iter_ty
                                {
                                    if self.iterator_item_type(&inner.node).is_some() {
                                        // A reference to an iterator (`g: &Gen!`,
                                        // `&c!`, `&h.it!`): evaluate the reference
                                        // once and pass it directly to `has_next` /
                                        // `next` (preserving projected field and
                                        // element slots for in-place replacement).
                                        iter_ty = Some(self.resolve_type(&inner.node));
                                        true
                                    } else if let ExprKind::Unary {
                                        op: UnaryOpKind::Ref | UnaryOpKind::RefMut,
                                        expr: inner_expr,
                                    } = &expr.node
                                    {
                                        expr = inner_expr;
                                        iter_ty = Some(self.resolve_type(&inner.node));
                                        true
                                    } else if matches!(
                                        self.resolve_type(&inner.node),
                                        TypeKind::Named { ref name, .. } if name == "Array"
                                    ) {
                                        // A reference-typed value (`values: &Array[T]`):
                                        // its methods take the reference itself.
                                        iter_ty = Some(self.resolve_type(&inner.node));
                                        true
                                    } else if matches!(
                                        self.resolve_type(&inner.node),
                                        TypeKind::Array { .. } | TypeKind::Slice { .. }
                                    ) {
                                        // `xs: &[T]` is one word naming the
                                        // slice's `{ptr, len}` (plan C20fd).
                                        array_reference = iter_ty.clone();
                                        iter_ty = Some(self.resolve_type(&inner.node));
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                };
                            if !is_borrow {
                                self.mark_consumed_expr(&original_expr);
                            }
                            let static_array_len: Option<u16> = match &iter_ty {
                                Some(TypeKind::Array { len, .. }) => {
                                    Some(self.qzi_u16_from_u64(*len, "fixed array length"))
                                }
                                _ => None,
                            };
                            if matches!(
                                iter_ty,
                                Some(TypeKind::Slice { .. }) | Some(TypeKind::Array { .. })
                            ) {
                                let mut ptr = self.compile_expr(expr);
                                if array_reference.is_some() {
                                    // A word copy of the referent; the loop
                                    // borrows it, so element shells are shared.
                                    ptr = self.load_reference_value(ptr, array_reference.clone());
                                }
                                // D-045: a `Copy` fixed array iterated by value
                                // stays usable, so the body may change it; the
                                // loop walks a snapshot (as for an array field).
                                if !is_borrow
                                    && let (Some(length), Some(ty)) = (static_array_len, iter_ty.as_ref())
                                    && crate::runtime_layout::runtime_move_kind(&self.resolve_type(ty))
                                        == crate::runtime_layout::MoveKind::Plain
                                {
                                    let slots = usize::from(length) * self.sequence_element_slots(Some(ty));
                                    let snapshot = self.reserve_reg_block(slots.max(1));
                                    self.emit_block_copy(snapshot, ptr, slots);
                                    ptr = snapshot;
                                }
                                if !is_borrow {
                                    self.register_drop_local("__for_iter", ptr, iter_ty.clone());
                                }
                                let len_reg = if let Some(n) = static_array_len {
                                    let r = self.alloc_reg();
                                    self.chunk.emit(ri16(Opcode::MovI, r, n));
                                    r
                                } else if array_reference.is_some() {
                                    ptr + 1
                                } else {
                                    if let ExprKind::Ident(vname) = &expr.node {
                                        self.regs
                                            .get(&format!("__len_{}", vname))
                                            .copied()
                                            .unwrap_or(ptr + 1)
                                    } else {
                                        ptr + 1
                                    }
                                };
                                let element_slots = self.sequence_element_slots(iter_ty.as_ref());
                                let base_addr = if static_array_len.is_some() {
                                    let r = self.alloc_reg();
                                    let block_length = self.fixed_array_block_length(
                                        u64::from(static_array_len.unwrap())
                                            .saturating_mul(element_slots as u64),
                                    );
                                    self.chunk.emit(mem_lea_block(ptr, r, 0, block_length));
                                    r
                                } else {
                                    ptr
                                };
                                let bind_value = |codegen: &mut Self, name: &String| {
                                    if element_slots > 1 {
                                        let block = codegen.reserve_reg_block(element_slots);
                                        codegen.regs.insert(name.clone(), block);
                                        block
                                    } else {
                                        codegen.bind(name.clone())
                                    }
                                };
                                let (r_counter, r_val_opt) = match vars.as_slice() {
                                    [] => (self.alloc_reg(), None),
                                    [v] => (self.alloc_reg(), Some(bind_value(self, v))),
                                    [i, v, ..] => {
                                        let ri = self.bind(i.clone());
                                        let rv = bind_value(self, v);
                                        (ri, Some(rv))
                                    }
                                };
                                // A by-value iteration over an owning variadic
                                // parameter moves each element into the loop
                                // variable (plan item 49): the iteration owns
                                // it, and the parameter's cleanup skips it.
                                // `Copy` elements are not moved: the
                                // parameter stays readable after the loop.
                                let copied_elements = matches!(
                                    &iter_ty,
                                    Some(TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty })
                                        if self.is_copy_storage(&elem_ty.node)
                                );
                                let consumed = match (&expr.node, is_borrow || copied_elements) {
                                    (ExprKind::Ident(vname), false) => {
                                        self.regs.get(&format!("__consumed_{vname}")).copied()
                                    }
                                    _ => None,
                                };
                                let element_ty = match &iter_ty {
                                    Some(TypeKind::Slice { elem_ty }) => Some(self.resolve_type(&elem_ty.node)),
                                    _ => None,
                                };
                                // The loop variable's type, so a closure
                                // capturing a `Copy` aggregate element takes
                                // its own copy (it shared the element, freed
                                // with the loop's array: review 2026-12-14).
                                if let (Some(TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty }), Some(value_var)) =
                                    (&iter_ty, vars.last())
                                    && r_val_opt.is_some()
                                {
                                    let element = self.resolve_type(&elem_ty.node);
                                    self.local_types.insert(value_var.clone(), element);
                                }
                                self.chunk.emit(ri16(Opcode::MovI, r_counter, 0));
                                let loop_top = self.chunk.len() as u16;
                                self.chunk.emit(rrr(Opcode::Cmp, 0, r_counter, len_reg));
                                let jump_exit = self.chunk.emit(ri16(Opcode::Jge, 0, 0));
                                if let Some(r_val) = r_val_opt {
                                    self.emit_block_element_load(base_addr, r_counter, element_slots, r_val);
                                }
                                let own_copy = copied_elements
                                    && self.own_loop_variable(vars.last(), r_val_opt, iter_ty.as_ref(), body);
                                let owned_iteration = consumed.is_some() || own_copy;
                                if let Some(consumed) = consumed {
                                    self.chunk.emit(rrr(Opcode::Mov, consumed, r_counter, 0));
                                    self.chunk.emit(rrr(Opcode::Inc, consumed, consumed, 0));
                                    self.drop_scopes.push(Vec::new());
                                    if let (Some(r_val), Some(value_var)) = (r_val_opt, vars.last()) {
                                        self.register_drop_local(value_var, r_val, element_ty.clone());
                                    }
                                }
                                self.loop_stack.push(LoopFrame::new(
                                    self.drop_scopes.len() - usize::from(owned_iteration),
                                ));
                                let exits = self.compile_block(body);
                                let frame = self.loop_stack.pop().unwrap();
                                if owned_iteration {
                                    if !exits {
                                        self.emit_scope_cleanup();
                                    }
                                    self.drop_scopes.pop();
                                    self.refresh_pad();
                                }
                                let continue_pos = self.chunk.len() as u16;
                                for jmp in &frame.continue_jumps {
                                    self.chunk.patch_jump(*jmp, continue_pos);
                                }
                                self.chunk.emit(rrr(Opcode::Inc, r_counter, r_counter, 0));
                                self.chunk.emit(ri16(Opcode::Jmp, 0, loop_top));
                                let exit_pos = self.chunk.len() as u16;
                                self.chunk.patch_jump(jump_exit, exit_pos);
                                for jmp in &frame.break_jumps {
                                    self.chunk.patch_jump(*jmp, exit_pos);
                                }
                            } else if !is_borrow
                                && let Some(TypeKind::Named { name, type_args }) = &iter_ty
                                && name == "Array"
                                && type_args.len() == 1
                                && self.drop_action_for_type(&type_args[0].node).is_some()
                            {
                                // Owning elements are moved out one at a time
                                // (`remove(0)`), so the loop variable owns its
                                // value: it is dropped at the end of every
                                // iteration unless the body moves it, and the
                                // elements left after `break` are dropped with
                                // the array.
                                let element_ty = type_args[0].node.clone();
                                let type_kinds = vec![element_ty.clone()];
                                let target = |codegen: &Self, method: &str| {
                                    let base = format!("Array.{method}");
                                    let mangled = crate::semantic::typecheck::mangle_monomorphized(
                                        &base,
                                        &type_kinds,
                                    );
                                    if codegen.fn_index.contains_key(&mangled) { mangled } else { base }
                                };
                                let len_target = target(self, "len");
                                let remove_target = target(self, "remove");
                                let arr_reg = self.compile_expr(expr);
                                self.register_drop_local("__for_iter", arr_reg, iter_ty.clone());
                                let index_var = if vars.len() >= 2 { vars.first() } else { None };
                                let value_var = vars.last().cloned().unwrap_or_else(|| "_".to_string());
                                let r_index = match index_var {
                                    Some(name) => self.bind(name.clone()),
                                    None => self.alloc_reg(),
                                };
                                self.chunk.emit(ri16(Opcode::MovI, r_index, 0));
                                let loop_top = self.chunk.len() as u16;
                                let len_reg = self.alloc_reg();
                                let receiver = self.prepare_method_receiver(
                                    arr_reg,
                                    self.type_of_expr(expr),
                                    &len_target,
                                );
                                self.emit_call_by_name(&len_target, &[receiver], len_reg);
                                let jump_exit = self.chunk.emit(ri16(Opcode::Jz, len_reg, 0));
                                self.drop_scopes.push(Vec::new());
                                let r_val = self.bind(value_var.clone());
                                let zero = self.alloc_reg();
                                self.chunk.emit(ri16(Opcode::MovI, zero, 0));
                                let receiver = self.prepare_method_receiver(
                                    arr_reg,
                                    self.type_of_expr(expr),
                                    &remove_target,
                                );
                                self.emit_call_by_name(&remove_target, &[receiver, zero], r_val);
                                self.register_drop_local(&value_var, r_val, Some(element_ty));
                                self.loop_stack
                                    .push(LoopFrame::new(self.drop_scopes.len() - 1));
                                let exits = self.compile_block(body);
                                let frame = self.loop_stack.pop().unwrap();
                                if !exits {
                                    self.emit_scope_cleanup();
                                }
                                // `continue` has already run this scope's cleanup.
                                let continue_pos = self.chunk.len() as u16;
                                for jmp in &frame.continue_jumps {
                                    self.chunk.patch_jump(*jmp, continue_pos);
                                }
                                self.drop_scopes.pop();
                                self.refresh_pad();
                                self.chunk.emit(rrr(Opcode::Inc, r_index, r_index, 0));
                                self.chunk.emit(ri16(Opcode::Jmp, 0, loop_top));
                                let exit_pos = self.chunk.len() as u16;
                                self.chunk.patch_jump(jump_exit, exit_pos);
                                for jmp in &frame.break_jumps {
                                    self.chunk.patch_jump(*jmp, exit_pos);
                                }
                            } else if matches!(&iter_ty, Some(TypeKind::Named { name, .. }) if name == "Array")
                            {
                                let type_kinds: Vec<TypeKind> =
                                    if let Some(TypeKind::Named { type_args, .. }) = &iter_ty {
                                        type_args.iter().map(|t| t.node.clone()).collect()
                                    } else {
                                        vec![]
                                    };
                                let len_target = if type_kinds.is_empty() {
                                    "Array.len".to_string()
                                } else {
                                    let mangled = crate::semantic::typecheck::mangle_monomorphized(
                                        "Array.len",
                                        &type_kinds,
                                    );
                                    if self.fn_index.contains_key(&mangled) {
                                        mangled
                                    } else {
                                        "Array.len".to_string()
                                    }
                                };
                                // `Array.index` loads the element in place
                                // (`get` gives a `Copy` aggregate its own
                                // storage, which the loop variable never frees).
                                let get_target = if type_kinds.is_empty() {
                                    "Array.index".to_string()
                                } else {
                                    let mangled = crate::semantic::typecheck::mangle_monomorphized(
                                        "Array.index",
                                        &type_kinds,
                                    );
                                    if self.fn_index.contains_key(&mangled) {
                                        mangled
                                    } else {
                                        "Array.index".to_string()
                                    }
                                };
                                let arr_reg = self.compile_expr(expr);
                                if !is_borrow {
                                    self.register_drop_local(
                                        "__for_iter",
                                        arr_reg,
                                        iter_ty.clone(),
                                    );
                                }
                                let len_reg = self.alloc_reg();
                                let receiver = self.prepare_method_receiver(
                                    arr_reg,
                                    self.type_of_expr(expr),
                                    &len_target,
                                );
                                self.emit_call_by_name(&len_target, &[receiver], len_reg);

                                // A multi-slot element (`str`) needs a register
                                // block for the loop variable and the result of
                                // `get` (the call copies every slot into it).
                                let element_slots = self
                                    .fn_value_layouts
                                    .get(&get_target)
                                    .and_then(|layout| layout.result.layout.slot_count())
                                    .unwrap_or(1);
                                let bind_value = |codegen: &mut Self, name: &String| {
                                    if element_slots > 1 {
                                        let block = codegen.reserve_reg_block(element_slots);
                                        codegen.regs.insert(name.clone(), block);
                                        block
                                    } else {
                                        codegen.bind(name.clone())
                                    }
                                };
                                let (r_idx, r_val_opt) = match vars.as_slice() {
                                    [] => (self.alloc_reg(), None),
                                    [v] => (self.alloc_reg(), Some(bind_value(self, v))),
                                    [i, v, ..] => {
                                        let ri = self.bind(i.clone());
                                        let rv = bind_value(self, v);
                                        (ri, Some(rv))
                                    }
                                };
                                self.chunk.emit(ri16(Opcode::MovI, r_idx, 0));
                                let loop_top = self.chunk.len() as u16;
                                self.chunk.emit(rrr(Opcode::Cmp, 0, r_idx, len_reg));
                                let jump_exit = self.chunk.emit(ri16(Opcode::Jge, 0, 0));
                                if let Some(r_val) = r_val_opt {
                                    let elem_reg = if element_slots > 1 {
                                        self.reserve_reg_block(element_slots)
                                    } else {
                                        self.alloc_reg()
                                    };
                                    let receiver = self.prepare_method_receiver(
                                        arr_reg,
                                        self.type_of_expr(expr),
                                        &get_target,
                                    );
                                    self.emit_call_by_name(
                                        &get_target,
                                        &[receiver, r_idx],
                                        elem_reg,
                                    );
                                    if element_slots > 1 {
                                        self.emit_block_copy(r_val, elem_reg, element_slots);
                                    } else {
                                        self.chunk.emit(rrr(Opcode::Mov, r_val, elem_reg, 0));
                                    }
                                }
                                let own_copy = self.own_loop_variable(vars.last(), r_val_opt, iter_ty.as_ref(), body);
                                self.loop_stack
                                    .push(LoopFrame::new(self.drop_scopes.len() - usize::from(own_copy)));
                                let exits = self.compile_block(body);
                                let frame = self.loop_stack.pop().unwrap();
                                if own_copy {
                                    if !exits {
                                        self.emit_scope_cleanup();
                                    }
                                    self.drop_scopes.pop();
                                    self.refresh_pad();
                                }
                                let continue_pos = self.chunk.len() as u16;
                                for jmp in &frame.continue_jumps {
                                    self.chunk.patch_jump(*jmp, continue_pos);
                                }
                                self.chunk.emit(rrr(Opcode::Inc, r_idx, r_idx, 0));
                                self.chunk.emit(ri16(Opcode::Jmp, 0, loop_top));
                                let exit_pos = self.chunk.len() as u16;
                                self.chunk.patch_jump(jump_exit, exit_pos);
                                for jmp in &frame.break_jumps {
                                    self.chunk.patch_jump(*jmp, exit_pos);
                                }
                            } else {
                                let iter_reg = self.compile_expr(expr);
                                if !is_borrow {
                                    self.register_drop_local(
                                        "__for_iter",
                                        iter_reg,
                                        iter_ty.clone(),
                                    );
                                }
                                let iter_key = (expr.span.start, expr.span.end);
                                // A `&dyn Trait` iterator is read through its
                                // reference once: the loop borrows it, so its
                                // trait-object block cannot change.
                                let raw_iter_ty = self.type_of_span(iter_key);
                                let iter_reg = match raw_iter_ty.as_ref().map(|ty| self.resolve_type(ty)) {
                                    Some(TypeKind::Ref { inner } | TypeKind::MutRef { inner })
                                        if matches!(self.resolve_type(&inner.node), TypeKind::Dyn { .. }) =>
                                    {
                                        self.load_reference_value(iter_reg, raw_iter_ty.clone())
                                    }
                                    _ => iter_reg,
                                };
                                let iter_ty = self.type_of_span(iter_key).map(|ty| {
                                    match self.resolve_type(&ty) {
                                        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => {
                                            self.resolve_type(&inner.node)
                                        }
                                        other => other,
                                    }
                                });

                                // `for value : iterator` or `for index, value : iterator`.
                                let r_index = if vars.len() >= 2 {
                                    let register = self.bind(vars[0].clone());
                                    self.chunk.emit(ri16(Opcode::MovI, register, 0));
                                    Some(register)
                                } else {
                                    None
                                };
                                let loop_var = vars.last().map(|s| s.as_str()).unwrap_or("_");
                                // The item `T` of `next`'s `Option[T]`: all its
                                // slots, and its destruction (plan C20be).
                                let item_ty = iter_ty.as_ref().and_then(|ty| self.iterator_item_type(ty));
                                let item_slots = item_ty.as_ref().map_or(1, |ty| self.type_slot_count(ty)).max(1);
                                let r_val = if item_slots > 1 {
                                    let block = self.reserve_reg_block(item_slots);
                                    self.regs.insert(loop_var.to_string(), block);
                                    block
                                } else {
                                    self.bind(loop_var.to_string())
                                };

                                let loop_top = self.chunk.len() as u16;

                                let r_has_next = self.alloc_reg();
                                match &iter_ty {
                                    Some(TypeKind::Named { name, type_args }) => {
                                        let base = format!("{}.has_next", name);
                                        let mangled = if type_args.is_empty() {
                                            base.clone()
                                        } else {
                                            let type_kinds: Vec<TypeKind> =
                                                type_args.iter().map(|t| t.node.clone()).collect();
                                            crate::semantic::typecheck::mangle_monomorphized(
                                                &base,
                                                &type_kinds,
                                            )
                                        };
                                        let target = if self.fn_index.contains_key(&mangled) {
                                            mangled
                                        } else {
                                            base
                                        };
                                        let receiver = self.prepare_method_receiver(
                                            iter_reg,
                                            self.type_of_expr(expr)
                                                .map(|ty| self.resolve_type(&ty)),
                                            &target,
                                        );
                                        self.emit_call_by_name(&target, &[receiver], r_has_next);
                                    }
                                    Some(TypeKind::Dyn { trait_name }) => {
                                        if let Some(slots) = self.trait_method_slots.get(trait_name)
                                        {
                                            let slot = slots.iter().position(|m| m == "has_next");
                                            let slot_idx = match slot {
                                                Some(slot) => {
                                                    self.qzi_u8(slot, "trait method slot")
                                                }
                                                None => {
                                                    if self.codegen_error.is_none() {
                                                        self.codegen_error = Some(format!(
                                                            "trait `{trait_name}` has no `has_next` slot"
                                                        ));
                                                    }
                                                    0
                                                }
                                            };
                                            let vtbl_ptr = self.alloc_reg();
                                            self.chunk.emit(rrr(
                                                Opcode::FieldLoad,
                                                vtbl_ptr,
                                                iter_reg,
                                                8,
                                            ));
                                            let fn_ptr = self.alloc_reg();
                                            self.chunk.emit(rrr(
                                                Opcode::VtblLoad,
                                                fn_ptr,
                                                vtbl_ptr,
                                                slot_idx,
                                            ));
                                            let data_ptr = self.alloc_reg();
                                            self.chunk.emit(rrr(
                                                Opcode::FieldLoad,
                                                data_ptr,
                                                iter_reg,
                                                0,
                                            ));
                                            let receiver = self.dynamic_receiver(
                                                iter_reg, data_ptr, trait_name, "has_next",
                                            );
                                            self.chunk.emit(rrr(Opcode::CallArg, receiver, 0, 0));
                                            self.chunk.emit(rrr(
                                                Opcode::CallReg,
                                                r_has_next,
                                                fn_ptr,
                                                0,
                                            ));
                                        }
                                    }
                                    _ => {}
                                }

                                let jump_exit = self.chunk.emit(ri16(Opcode::Jz, r_has_next, 0));

                                let r_next_opt = self.alloc_reg();
                                match &iter_ty {
                                    Some(TypeKind::Named { name, type_args }) => {
                                        let base = format!("{}.next", name);
                                        let mangled = if type_args.is_empty() {
                                            base.clone()
                                        } else {
                                            let type_kinds: Vec<TypeKind> =
                                                type_args.iter().map(|t| t.node.clone()).collect();
                                            crate::semantic::typecheck::mangle_monomorphized(
                                                &base,
                                                &type_kinds,
                                            )
                                        };
                                        let target = if self.fn_index.contains_key(&mangled) {
                                            mangled
                                        } else {
                                            base
                                        };
                                        let receiver = self.prepare_method_receiver(
                                            iter_reg,
                                            self.type_of_expr(expr)
                                                .map(|ty| self.resolve_type(&ty)),
                                            &target,
                                        );
                                        self.emit_call_by_name(&target, &[receiver], r_next_opt);
                                    }
                                    Some(TypeKind::Dyn { trait_name }) => {
                                        if let Some(slots) = self.trait_method_slots.get(trait_name)
                                        {
                                            let slot = slots.iter().position(|m| m == "next");
                                            let slot_idx = match slot {
                                                Some(slot) => {
                                                    self.qzi_u8(slot, "trait method slot")
                                                }
                                                None => {
                                                    if self.codegen_error.is_none() {
                                                        self.codegen_error = Some(format!(
                                                            "trait `{trait_name}` has no `next` slot"
                                                        ));
                                                    }
                                                    0
                                                }
                                            };
                                            let vtbl_ptr = self.alloc_reg();
                                            self.chunk.emit(rrr(
                                                Opcode::FieldLoad,
                                                vtbl_ptr,
                                                iter_reg,
                                                8,
                                            ));
                                            let fn_ptr = self.alloc_reg();
                                            self.chunk.emit(rrr(
                                                Opcode::VtblLoad,
                                                fn_ptr,
                                                vtbl_ptr,
                                                slot_idx,
                                            ));
                                            let data_ptr = self.alloc_reg();
                                            self.chunk.emit(rrr(
                                                Opcode::FieldLoad,
                                                data_ptr,
                                                iter_reg,
                                                0,
                                            ));
                                            let receiver = self.dynamic_receiver(
                                                iter_reg, data_ptr, trait_name, "next",
                                            );
                                            self.chunk.emit(rrr(Opcode::CallArg, receiver, 0, 0));
                                            self.chunk.emit(rrr(
                                                Opcode::CallReg,
                                                r_next_opt,
                                                fn_ptr,
                                                0,
                                            ));
                                        }
                                    }
                                    _ => {}
                                }

                                let r_tag = self.alloc_reg();
                                self.chunk.emit(rrr(
                                    Opcode::FieldLoad,
                                    r_tag,
                                    r_next_opt,
                                    ENUM_DISCRIM_OFFSET,
                                ));
                                let r_one = self.alloc_reg();
                                self.chunk.emit(ri16(Opcode::MovI, r_one, 1));
                                self.chunk.emit(rrr(Opcode::Cmp, 0, r_tag, r_one));
                                let jump_none = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
                                // The item moves out of the `Option`, whose
                                // storage is released; the loop variable owns
                                // the item for one iteration, like a body local.
                                let payload = self.emit_inline_load(r_next_opt, ENUM_PAYLOAD_OFFSET, item_slots);
                                self.emit_block_copy(r_val, payload, item_slots);
                                self.emit_drop_action(r_next_opt, DropAction::ReleaseStorage);
                                self.drop_scopes.push(Vec::new());
                                if let Some(ty) = &item_ty {
                                    if self.drop_action_for_type(ty).is_some() {
                                        self.register_drop_local(loop_var, r_val, Some(ty.clone()));
                                    } else {
                                        self.local_types.insert(loop_var.to_string(), ty.clone());
                                    }
                                }

                                self.loop_stack
                                    .push(LoopFrame::new(self.drop_scopes.len() - 1));
                                let exits = self.compile_block(body);
                                let frame = self.loop_stack.pop().unwrap();
                                if !exits {
                                    self.emit_scope_cleanup();
                                }
                                // `continue` has already run this scope's cleanup.
                                let continue_pos = self.chunk.len() as u16;
                                for jmp in &frame.continue_jumps {
                                    self.chunk.patch_jump(*jmp, continue_pos);
                                }
                                self.drop_scopes.pop();
                                self.refresh_pad();
                                if let Some(r_index) = r_index {
                                    self.chunk.emit(rrr(Opcode::Inc, r_index, r_index, 0));
                                }
                                self.chunk.emit(ri16(Opcode::Jmp, 0, loop_top));

                                // `None` ends the loop; its storage is released.
                                self.chunk.patch_jump(jump_none, self.chunk.len() as u16);
                                self.emit_drop_action(r_next_opt, DropAction::ReleaseStorage);
                                let exit_pos = self.chunk.len() as u16;
                                self.chunk.patch_jump(jump_exit, exit_pos);
                                for jmp in &frame.break_jumps {
                                    self.chunk.patch_jump(*jmp, exit_pos);
                                }
                            }
                        }
                    },
                }
                self.emit_scope_cleanup();
                self.drop_scopes.pop();
                self.refresh_pad();
                self.regs = previous_regs;
                self.local_types = previous_types;
                false
            }
            StmtKind::UnsafeBlock { body } => {
                self.compile_block(body);
                false
            }
        }
    }

    // ── Condition helpers ─────────────────────────────────────────────────────

    /// Emit instructions for a boolean condition and a conditional jump.
    /// `jump_if_false = true` means jump when condition is false (used for if/while).
    /// Returns the index of the emitted jump instruction (caller must patch).
    fn compile_condition_jump(&mut self, expr: &Expr, jump_if_false: bool) -> usize {
        let mut owned_sites = Vec::new();
        self.expression_owner_sites(expr, true, false, &[], &mut owned_sites);
        if owned_sites.iter().any(|(_, _, producer, _, _, _)| *producer) {
            let condition = self.compile_expr(expr);
            let zero = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, zero, 0));
            self.chunk.emit(rrr(Opcode::Cmp, 0, condition, zero));
            return self.chunk.emit(ri16(
                if jump_if_false {
                    Opcode::Je
                } else {
                    Opcode::Jne
                },
                0,
                0,
            ));
        }
        match &expr.node {
            ExprKind::Binary { op, .. } if is_comparison(op) => {
                let ExpressionControl::EagerBinary { left, right } = expression_control(expr)
                else {
                    unreachable!("comparison operands");
                };
                let string_comparison = self
                    .type_of_span((left.span.start, left.span.end))
                    .as_ref()
                    .is_some_and(|ty| self.is_string_type(ty))
                    && self
                        .type_of_span((right.span.start, right.span.end))
                        .as_ref()
                        .is_some_and(|ty| self.is_string_type(ty));
                let (r1, r2) = if string_comparison {
                    let result = self.emit_string_cmp(left, right);
                    let zero = self.alloc_reg();
                    self.chunk.emit(ri16(Opcode::MovI, zero, 0));
                    (result, zero)
                } else {
                    (self.compile_value(left), self.compile_value(right))
                };
                let is_float = self.is_float_span((left.span.start, left.span.end));
                let is_unsigned = self.is_unsigned_span((left.span.start, left.span.end));
                let mut comparison = rrr(Opcode::Cmp, 0, r1, r2);
                if is_float {
                    comparison.flags |= FLOAT_FLAG;
                }
                self.chunk.emit(comparison);
                let jop = if jump_if_false {
                    negate_cmp(op)
                } else {
                    direct_cmp(op)
                };
                let mut jump = ri16(jop, 0, 0);
                if is_float {
                    jump.flags |= FLOAT_FLAG;
                    if jump_if_false {
                        jump.flags |= NEGATED_COMPARE_FLAG;
                    }
                } else if is_unsigned && is_ordered_comparison(op) {
                    jump.flags |= UNSIGNED_FLAG;
                }
                self.chunk.emit(jump)
            }
            ExprKind::Group(_) => {
                let ExpressionControl::UnaryChild(inner) = expression_control(expr) else {
                    unreachable!("group operand");
                };
                self.compile_condition_jump(inner, jump_if_false)
            }
            _ => {
                let r = self.compile_expr(expr);
                let jop = if jump_if_false {
                    Opcode::Jz
                } else {
                    Opcode::Jnz
                };
                // ri16 layout: ops[0]=register, ops[1..2]=target (patched later)
                self.chunk.emit(ri16(jop, r, 0))
            }
        }
    }

    /// Source calls can retain a generic wrapper without a concrete layout.
    /// Transfer only fixed arguments whose declared capability consumes and
    /// whose actual type is owned in this caller's specialization. A symbolic
    /// callee binder alone is not proof that an actual scalar argument owns.
    fn emit_source_call_by_name(&mut self, name: &str, arg_bases: &[u8], args: &[Expr], dst: u8) {
        if !self.fn_value_layouts.contains_key(name) {
            let owned_arguments = args
                .iter()
                .zip(arg_bases)
                .enumerate()
                .filter_map(|(index, (arg, &reg))| {
                    let declared = self.declared_fixed_parameter_type(name, index)?;
                    let actual = self.type_of_expr(arg)?;
                    // An unresolved caller binder has no actual owner contract.
                    if !self.actual_argument_owns(&actual) {
                        return None;
                    }
                    let owned = crate::runtime_layout::MoveKind::Owned;
                    (crate::runtime_layout::runtime_move_kind(&declared) == owned).then_some(reg)
                })
                .collect::<Vec<_>>();
            for reg in owned_arguments {
                self.transfer_expression_temporary(reg);
            }
        }
        self.emit_call_by_name(name, arg_bases, dst);
    }

    fn actual_argument_owns(&self, ty: &TypeKind) -> bool {
        actual_type_owns(ty, &self.bound_names, &self.type_subst, &|name| {
            self.struct_defs.contains_key(name) || self.enum_defs.contains_key(name)
        })
    }

    /// `object[i:j]` for a local fixed array or a `[T]` slice (D-043): pass
    /// the elements as a slice (block address and length) to the prelude
    /// `__slice_copy[T]` specialization the analyzer requested.
    fn compile_fixed_or_slice_view(&mut self, object: &Expr, args: &[Expr]) -> Option<u8> {
        let object_ty = self.type_of_expr(object).map(|ty| self.resolve_type(&ty))?;
        let (element, length) = match &object_ty {
            TypeKind::Array { elem_ty, len } => (self.resolve_type(&elem_ty.node), Some(*len)),
            TypeKind::Slice { elem_ty } => (self.resolve_type(&elem_ty.node), None),
            _ => return None,
        };
        // The analyzer requested the specialization under the helper's
        // canonical (module-qualified) name.
        let helper = self
            .monomorphizations
            .iter()
            .map(|mono| mono.fn_name.as_str())
            .find(|name| name.rsplit('.').next() == Some("__slice_copy"))?
            .to_string();
        let target = self.require_monomorphized_name(&helper, &[Spanned::new(element, object.span)])?;
        let slice = match length {
            Some(length) => {
                let block = self.compile_expr(object);
                let element_slots = self.sequence_element_slots(Some(&object_ty));
                let block_length = self.fixed_array_block_length(length.saturating_mul(element_slots as u64));
                let slice = self.reserve_reg_block(2);
                self.chunk.emit(mem_lea_block(block, slice, 0, block_length));
                let length = self.qzi_u16_from_u64(length, "fixed array length");
                self.chunk.emit(ri16(Opcode::MovI, slice + 1, length));
                slice
            }
            None => {
                let value = self.compile_value(object);
                self.load_reference_value(value, self.type_of_expr(object))
            }
        };
        let mut bases = vec![slice];
        for argument in args {
            bases.push(self.compile_value(argument));
        }
        let result_slots = self
            .fn_value_layouts
            .get(&target)
            .and_then(|layout| layout.result.layout.slot_count())
            .unwrap_or(1);
        let dst = self.reserve_reg_block(result_slots);
        self.emit_call_by_name(&target, &bases, dst);
        Some(dst)
    }

    /// `a.view(i, j)` of a local fixed array or a `[T]` slice (D-046): the
    /// slice `{address of element i, j - i}` of the same storage, after
    /// checking `i <= j <= len`. Slice elements descend from the base
    /// address (register blocks), so element `i` is `base - i * stride`.
    fn compile_fixed_or_slice_window(&mut self, object: &Expr, args: &[Expr], span: Span) -> Option<u8> {
        let object_ty = self.type_of_expr(object).map(|ty| self.resolve_type(&ty))?;
        let [start, end] = args else { return None };
        let element_slots = self.sequence_element_slots(Some(&object_ty));
        let (base, length) = match &object_ty {
            TypeKind::Array { len, .. } => {
                let block = self.compile_expr(object);
                let block_length = self.fixed_array_block_length(len.saturating_mul(element_slots as u64));
                let base = self.alloc_reg();
                self.chunk.emit(mem_lea_block(block, base, 0, block_length));
                let length = self.emit_length_constant(*len);
                (base, length)
            }
            TypeKind::Slice { .. } => {
                let value = self.compile_value(object);
                let slice = self.load_reference_value(value, self.type_of_expr(object));
                (slice, slice + 1)
            }
            _ => return None,
        };
        let start = self.compile_value(start);
        let end = self.compile_value(end);
        for (low, high) in [(start, end), (end, length)] {
            self.chunk.emit(rrr(Opcode::Cmp, 0, low, high));
            let in_bounds = self.chunk.emit(ri16(Opcode::Ja, 0, 0));
            let skip = self.chunk.emit(ri16(Opcode::Jmp, 0, 0));
            self.chunk.patch_jump(in_bounds, self.chunk.len() as u16);
            self.emit_language_panic(span, "view range out of bounds");
            self.chunk.patch_jump(skip, self.chunk.len() as u16);
        }
        let stride = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, stride, (8 * element_slots).min(u16::MAX as usize) as u16));
        let offset = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mul, offset, start, stride));
        let dst = self.reserve_reg_block(2);
        self.chunk.emit(rrr(Opcode::Sub, dst, base, offset));
        self.chunk.emit(rrr(Opcode::Sub, dst + 1, end, start));
        Some(dst)
    }

    /// Emit a call to a named function. `arg_bases` carries one base register
    /// per *logical* argument; multi-slot parameters are expanded to the
    /// recorded number of consecutive slots before `CallIdx` is emitted.
    /// `dst` is the base of a result block that must already be large enough
    /// for the callee's result layout.
    fn emit_call_by_name(&mut self, name: &str, arg_bases: &[u8], dst: u8) {
        let owned_arguments = self
            .fn_value_layouts
            .get(name)
            .map(|layout| {
                arg_bases
                    .iter()
                    .zip(&layout.params)
                    .filter_map(|(&reg, parameter)| {
                        (parameter.move_kind == crate::runtime_layout::MoveKind::Owned)
                            .then_some(reg)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for reg in owned_arguments {
            self.transfer_expression_temporary(reg);
        }
        if self.emit_specialized_storage_intrinsic(name, arg_bases, dst) {
            return;
        }
        if self.fn_index.contains_key(name) {
            let result_slots = self
                .fn_value_layouts
                .get(name)
                .and_then(|layout| layout.result.layout.slot_count())
                .unwrap_or(1);
            let needs_sret = result_slots > 1;
            let sret_base = if needs_sret {
                let base = self.reserve_reg_block(result_slots);
                let ptr = self.alloc_reg();
                self.chunk
                    .emit(mem_lea_block(base, ptr, 0, result_slots as u8));
                self.chunk.emit(rrr(Opcode::CallArg, ptr, 0, 0));
                Some(base)
            } else {
                None
            };
            if let Some(layout) = self.fn_value_layouts.get(name) {
                let fixed = layout.params.len();
                for (i, &base) in arg_bases.iter().take(fixed).enumerate() {
                    // One register for a `void` argument (see the callee).
                    let slots = layout.params[i].layout.slot_count().unwrap_or(1).max(1);
                    for offset in 0..slots {
                        self.chunk
                            .emit(rrr(Opcode::CallArg, base + offset as u8, 0, 0));
                    }
                }
                for &base in &arg_bases[fixed..] {
                    self.chunk.emit(rrr(Opcode::CallArg, base, 0, 0));
                }
            } else {
                for &r in arg_bases {
                    self.chunk.emit(rrr(Opcode::CallArg, r, 0, 0));
                }
            }
            self.chunk.emit_named_call(name, dst, result_slots as u8);
            if let Some(base) = sret_base {
                self.emit_block_copy(dst, base, result_slots);
            }
        } else {
            if self.codegen_error.is_none() {
                self.codegen_error = Some(format!(
                    "internal codegen error: function `{name}` called by `{}` is missing from the function table",
                    self.chunk.name
                ));
            }
        }
    }

    fn is_runtime_panic(&self, call_name: &str) -> bool {
        self.runtime_panic
            .as_ref()
            .is_some_and(|panic| panic.names.contains(call_name))
    }

    fn emit_language_panic(&mut self, span: Span, message: &str) {
        let panic_name = self
            .runtime_panic
            .as_ref()
            .map(|panic| panic.resolved.clone())
            .filter(|name| self.fn_index.contains_key(name));
        if let Some(panic_name) = panic_name.as_deref() {
            let message_reg = self.emit_str_constant(message.to_string());
            let file_reg = self.emit_str_constant(source_file_for_span(span, self.source_files));

            let line = self
                .source_files
                .iter()
                .find(|source| source.contains(span))
                .map(|source| source.line_col(span).0 as i64)
                .unwrap_or(span.line as i64);
            let line_idx = self.chunk.add_constant(ConstPoolEntry::Int(line));
            let line_reg = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovConst, line_reg, line_idx));

            let variadic_ptr = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, variadic_ptr, 0));
            let variadic_len = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, variadic_len, 0));
            let ignored_result = self.alloc_reg();
            self.emit_call_by_name(
                panic_name,
                &[message_reg, file_reg, line_reg, variadic_ptr, variadic_len],
                ignored_result,
            );
        }
        // Panic is expected not to return. Trap as a deterministic fallback,
        // and as the complete safety path for `std = false` packages.
        self.chunk.emit(rrr(Opcode::Trap, 0, 0, 0));
    }

    /// Emit the language-level panic used by integer `/` and `%` when the
    /// divisor is zero. Floating-point operations intentionally skip this
    /// guard and retain IEEE-754 NaN/infinity behavior.
    fn emit_integer_zero_guard(&mut self, divisor: u8, span: Span, message: &str) {
        let nonzero = self.chunk.emit(ri16(Opcode::Jnz, divisor, 0));
        self.emit_language_panic(span, message);

        self.chunk.patch_jump(nonzero, self.chunk.len() as u16);
    }

    /// Continue only when `index < length` using unsigned comparison. This
    /// single comparison also rejects negative signed indices.
    fn emit_bounds_guard(&mut self, index: u8, length: u8, span: Span) {
        self.chunk.emit(rrr(Opcode::Cmp, 0, index, length));
        let in_bounds = self.chunk.emit(ri16(Opcode::Jb, 0, 0));
        self.emit_language_panic(span, "index out of bounds");
        self.chunk.patch_jump(in_bounds, self.chunk.len() as u16);
    }

    fn emit_length_constant(&mut self, length: u64) -> u8 {
        let length = self.qzi_u16_from_u64(length, "indexable length");
        let register = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, register, length));
        register
    }

    fn fixed_array_block_length(&mut self, length: u64) -> u8 {
        u8::try_from(length).unwrap_or_else(|_| {
            self.codegen_error.get_or_insert_with(|| {
                format!(
                    "fixed array in `{}` exceeds the 255-register QZI block limit",
                    self.chunk.name
                )
            });
            0
        })
    }

    fn emit_compound_arithmetic(
        &mut self,
        op: &CompoundAssignOp,
        is_float: bool,
        is_unsigned: bool,
        dst: u8,
        left: u8,
        right: u8,
        span: Span,
    ) {
        let opcode = match op {
            CompoundAssignOp::Add => Opcode::Add,
            CompoundAssignOp::Sub => Opcode::Sub,
            CompoundAssignOp::Mul => Opcode::Mul,
            CompoundAssignOp::Div => Opcode::Div,
            CompoundAssignOp::Mod => Opcode::Mod,
        };
        if !is_float {
            match op {
                CompoundAssignOp::Div => {
                    self.emit_integer_zero_guard(right, span, "integer division by zero")
                }
                CompoundAssignOp::Mod => {
                    self.emit_integer_zero_guard(right, span, "integer remainder by zero")
                }
                _ => {}
            }
        }
        let mut instruction = if is_float {
            rrr_f(opcode, dst, left, right)
        } else {
            rrr(opcode, dst, left, right)
        };
        if is_unsigned && matches!(op, CompoundAssignOp::Div | CompoundAssignOp::Mod) {
            instruction.flags |= UNSIGNED_FLAG;
        }
        self.chunk.emit(instruction);
    }

    fn emit_c_variadic_call(&mut self, name: &str, args: &[Expr], dst: u8) -> bool {
        let Some(declaration) = self.foreign_imports.get(name).cloned() else {
            return false;
        };
        if !declaration.signature.variadic {
            return false;
        }

        let fixed_count = declaration.signature.params.len();
        let arg_regs: Vec<u8> = self.compile_consumed_arguments(args);
        let mut params = declaration.signature.params.clone();
        for arg in args.iter().skip(fixed_count) {
            let Some(ty) = self
                .type_of_span((arg.span.start, arg.span.end))
                .and_then(|ty| {
                    abi_type_from_layout(
                        &ty,
                        self.struct_defs,
                        self.struct_sizes,
                        self.struct_field_offsets,
                        self.struct_alignments,
                        self.bit_field_layouts,
                        self.repr_c_structs,
                        self.type_aliases,
                        self.type_name_bindings,
                        &self.resolution_errors,
                    )
                })
            else {
                if self.codegen_error.is_none() {
                    self.codegen_error = Some(format!(
                        "unsupported C variadic argument type at {}:{}",
                        arg.span.line, arg.span.col
                    ));
                }
                return true;
            };
            params.push(match ty {
                // C default argument promotions.
                AbiType::Float32 => AbiType::Float64,
                AbiType::Integer { bytes: 1 | 2, .. } => AbiType::Integer {
                    bytes: 4,
                    signed: true,
                },
                other => other,
            });
        }
        let foreign = ForeignSymbol {
            symbol: declaration.symbol,
            signature: AbiSignature {
                params,
                return_type: declaration.signature.return_type,
                variadic: true,
            },
        };
        for reg in arg_regs {
            self.chunk.emit(rrr(Opcode::CallArg, reg, 0, 0));
        }
        let symbol_index = self
            .chunk
            .add_constant(ConstPoolEntry::ForeignSymbol(foreign));
        self.chunk.emit(ri16(Opcode::CallExt, dst, symbol_index));
        true
    }

    /// If `object` is a module alias (imported via `import std.X;`), returns its base name.
    fn module_import_base(&self, object: &Expr) -> Option<String> {
        let (base, _) = extract_field_chain(object)?;
        if self.regs.contains_key(&base) {
            return None;
        }
        if self.import_names.contains(&base) {
            Some(base)
        } else {
            None
        }
    }

    // ── Expression ───────────────────────────────────────────────────────────

    /// Pack source variadics into their internal pointer/count ABI. Formatting
    /// borrows display arguments; ordinary variadics transfer owned elements.
    fn compile_variadic_call(&mut self, name: &str, args: &[Expr]) -> u8 {
        let fixed_count = self.variadic_info_for(name).unwrap_or(0);
        if self.is_display_variadic(name) {
            self.begin_format_scratch(true);
            let (registers, _) = self.compile_display_actuals(name, 0, args, fixed_count);
            let result_dst = self.alloc_result_block(name);
            // The owned fixed arguments move into the callee here, after
            // every value ran.
            self.emit_source_call_by_name(name, &registers, &args[..fixed_count.min(args.len())], result_dst);
            self.end_format_scratch();
            return result_dst;
        }
        self.begin_format_scratch(false);
        // Variadic call: compile fixed args, pack variadic args into
        // consecutive stack slots, pass (ptr, len) as hidden trailing args.
        // A named call evaluates every actual in written order first, the
        // variadic one included (plan C20dz).
        self.evaluate_actuals_in_written_order(args, |_, _, arg| {
            (!matches!(arg.node, ExprKind::Spread(_))).then_some(true)
        });
        let fixed = &args[..fixed_count.min(args.len())];
        let mut all_regs: Vec<u8> = fixed.iter().map(|a| self.argument_value(a, true)).collect();
        let var_args = &args[fixed_count.min(args.len())..];
        let (r_ptr, r_len) = if let Some(forwarded) = self.forwarded_variadic(name, var_args) {
            forwarded
        } else if var_args.is_empty() {
            // Zero variadic args: pass null ptr + count 0.
            let rp = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, rp, 0));
            let rl = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, rl, 0));
            (rp, rl)
        } else {
            self.compile_consuming_variadic_block(var_args)
        };
        all_regs.push(r_ptr);
        all_regs.push(r_len);
        let result_dst = self.alloc_result_block(name);
        self.emit_source_call_by_name(name, &all_regs, fixed, result_dst);
        self.end_format_scratch();
        result_dst
    }

    /// The registers a `...: Display` call passes after any receiver: the
    /// actuals in front of the tail, then the (pointer, count) of the tail's
    /// texts; and the owned fixed arguments, which the caller moves into the
    /// call. `fixed` actuals precede the tail, the template first when there
    /// is one (`fixed >= 1`); `parameter_offset` is the declared index of
    /// `args[0]` (1 after a method's `self`).
    ///
    /// Every actual runs in written order (D-024, plan C20dz): a literal
    /// template's placeholders, then the fixed arguments and the explicit
    /// values as written, named ones included. The fixed arguments ran
    /// first, so `mid("{s.len()}", take(s))` read `s` after `take` freed it
    /// (batch 5 review). The owned ones move only after every value is
    /// ready, so a later `?` still destroys them.
    fn compile_display_actuals(
        &mut self,
        target: &str,
        parameter_offset: usize,
        args: &[Expr],
        fixed: usize,
    ) -> (Vec<u8>, Vec<u8>) {
        #[derive(Clone, Copy)]
        enum Actual {
            Fixed(usize),
            Value(usize),
        }
        let fixed = fixed.min(args.len());
        let expanded = (fixed >= 1)
            .then(|| {
                crate::parser::format::expand_format_call_args(
                    &crate::parser::format::format_template_and_values(args, fixed),
                )
            })
            .flatten();
        let values: Vec<Expr> = match &expanded {
            Some(expanded) => expanded.args.clone(),
            None => args[fixed..].to_vec(),
        };
        let specs: Vec<String> = expanded.as_ref().map(|expanded| expanded.specs.clone()).unwrap_or_default();
        let forwarded = self.forwarded_variadic(target, &values);
        let mut registers = vec![0u8; fixed];
        // A literal template is a constant: its placeholders are values.
        // Without values nothing formats at run time, so the template's
        // `{{`/`}}` escapes are resolved here. Any other first actual is an
        // ordinary fixed one (`write_formatted(fd, template, ...args)`).
        if let Some(expanded) = &expanded {
            registers[0] = self.emit_str_constant(if expanded.args.is_empty() {
                expanded.clean_template.replace("{{", "{").replace("}}", "}")
            } else {
                expanded.clean_template.clone()
            });
        }
        let first_fixed = usize::from(expanded.is_some());
        let mut order: Vec<(usize, Actual)> = (first_fixed..fixed)
            .map(|index| (args[index].span.start, Actual::Fixed(index)))
            .collect();
        if forwarded.is_none() {
            order.extend(values.iter().enumerate().map(|(index, value)| (value.span.start, Actual::Value(index))));
        }
        order.sort_by_key(|&(start, _)| start);
        let mut owned = Vec::new();
        let mut value_registers = vec![0u8; values.len()];
        let mut texts: Vec<Option<u8>> = vec![None; values.len()];
        for (_, actual) in order {
            match actual {
                Actual::Fixed(index) => {
                    let argument = &args[index];
                    let parameter = index + parameter_offset;
                    registers[index] = if self.format_fixed_parameter_is_view(target, parameter) {
                        let value = self.argument_value(argument, false);
                        self.coerce_to_display_str(value, argument.span)
                    } else {
                        let value = self.argument_value(argument, true);
                        if let Some(declared) = self.declared_fixed_parameter_type(target, parameter)
                            && self.type_of_expr(argument).is_some_and(|actual| self.actual_argument_owns(&actual))
                            && crate::runtime_layout::runtime_move_kind(&declared) == crate::runtime_layout::MoveKind::Owned
                        {
                            owned.push(value);
                        }
                        value
                    };
                }
                // A value shown through `Display.to_string` becomes its text
                // right away, as in `compile_format_arguments` (plan C20ef).
                Actual::Value(index) => {
                    self.note_lent_arms(&values[index], &[]);
                    let value = self.argument_value(&values[index], false);
                    value_registers[index] = value;
                    if self.shows_through_to_string(&values[index]) {
                        let spec = specs.get(index).map(String::as_str).unwrap_or("");
                        texts[index] = Some(self.coerce_with_spec(value, spec, values[index].span));
                    }
                }
            }
        }
        let (pointer, count) = match forwarded {
            Some(forwarded) => forwarded,
            None => {
                let texts: Vec<u8> = (0..values.len())
                    .map(|index| match texts[index] {
                        Some(text) => text,
                        None => {
                            let spec = specs.get(index).map(String::as_str).unwrap_or("");
                            self.coerce_with_spec(value_registers[index], spec, values[index].span)
                        }
                    })
                    .collect();
                // Display variadics carry each value's text (a `str`).
                self.pack_variadic_block_with(&texts, self.str_slots())
            }
        };
        registers.extend([pointer, count]);
        (registers, owned)
    }

    /// A variadic tail written `...values` forwards the enclosing function's
    /// variadic parameter: its (pointer, count) pair is passed on unchanged.
    fn forwarded_variadic(&mut self, callee: &str, tail: &[Expr]) -> Option<(u8, u8)> {
        let [forwarded] = tail else {
            return None;
        };
        let ExprKind::Spread(inner) = &forwarded.node else {
            return None;
        };
        let ExprKind::Ident(name) = &inner.node else {
            return None;
        };
        let pointer = *self.regs.get(name)?;
        let count = *self.regs.get(&format!("__len_{name}"))?;
        // The forwarded elements belong to the callee now, when it owns its
        // tail (not a `Display` variadic, which only reads each value).
        let callee_owns = !self.is_display_variadic(callee)
            && self
                .fn_value_layouts
                .get(callee)
                .and_then(|layout| layout.variadic_element.as_ref())
                .is_some_and(|element| element.move_kind == crate::runtime_layout::MoveKind::Owned);
        if callee_owns && let Some(&consumed) = self.regs.get(&format!("__consumed_{name}")) {
            self.chunk.emit(rrr(Opcode::Mov, consumed, count, 0));
        }
        Some((pointer, count))
    }

    /// Copy `values` (elements of `slots` registers each) into consecutive
    /// frame slots and return the (pointer, count) pair a variadic parameter
    /// receives; the callee indexes the block with that stride.
    fn pack_variadic_block_with(&mut self, values: &[u8], slots: usize) -> (u8, u8) {
        if values.is_empty() {
            let pointer = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, pointer, 0));
            let count = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, count, 0));
            return (pointer, count);
        }
        let first_slot = self.reserve_reg_block(values.len() * slots);
        for (index, &value) in values.iter().enumerate() {
            for part in 0..slots {
                let slot = first_slot + (index * slots + part) as u8;
                let source = value + part as u8;
                if source != slot {
                    self.chunk.emit(rrr(Opcode::Mov, slot, source, 0));
                }
            }
        }
        // Lea first_slot → pointer to its stack slot on this frame.
        let pointer = self.alloc_reg();
        let block_length = self.qzi_u8(values.len() * slots, "variadic argument block");
        self.chunk
            .emit(mem_lea_block(first_slot, pointer, 0, block_length));
        let count = self.alloc_reg();
        self.chunk
            .emit(ri16(Opcode::MovI, count, values.len() as u16));
        (pointer, count)
    }

    fn compile_consuming_variadic_block(&mut self, args: &[Expr]) -> (u8, u8) {
        let values: Vec<_> = args
            .iter()
            .map(|arg| self.argument_value(arg, true))
            .collect();
        let slots = args
            .iter()
            .filter_map(|arg| self.known_value_slot_count(arg))
            .max()
            .unwrap_or(1)
            .max(1);
        let packed = self.pack_variadic_block_with(&values, slots);
        // Like fixed arguments, pending owners transfer only after the
        // arguments are ready. A later argument can return early via `?`.
        for (arg, value) in args.iter().zip(values) {
            if self
                .type_of_expr(arg)
                .is_some_and(|ty| self.actual_argument_owns(&ty))
            {
                self.transfer_expression_temporary(value);
            }
        }
        packed
    }

    /// Argument registers of an instance-method call after its receiver. A
    /// variadic method receives its tail packed like a free function's.
    fn compile_method_arguments(&mut self, call_target: &str, args: &[Expr]) -> Vec<u8> {
        let Some(fixed) = self.variadic_info_for(call_target) else {
            return self.compile_consumed_arguments(args);
        };
        // `fixed` counts the receiver parameter. A named call evaluates its
        // actuals in written order first (plan C20dz).
        let split = fixed.saturating_sub(1).min(args.len());
        self.evaluate_actuals_in_written_order(args, |_, _, arg| {
            (!matches!(arg.node, ExprKind::Spread(_))).then_some(true)
        });
        let mut registers: Vec<u8> = args[..split]
            .iter()
            .map(|arg| self.argument_value(arg, true))
            .collect();
        let (pointer, count) = match self.forwarded_variadic(call_target, &args[split..]) {
            Some(forwarded) => forwarded,
            None => self.compile_consuming_variadic_block(&args[split..]),
        };
        registers.extend([pointer, count]);
        registers
    }

    /// A format method call `receiver.method("template {x}", args...)`: the
    /// template and arguments are formatted first and the method receives
    /// the result (plus an empty tail when its variadic is not erased).
    /// A `...: Display` method call: the receiver, the template, the fixed
    /// arguments after it and the text of each value of the tail. A literal
    /// template's `{expr}` placeholders become values in front of the
    /// explicit ones (D-024); the fixed parameters after the template are
    /// ordinary arguments (plan C20ej: `l.lg("{}", 9, 2)` passed `9` as a
    /// value and read the tail from the wrong slots).
    fn compile_display_method_call(&mut self, target: &str, receiver: u8, args: &[Expr]) -> u8 {
        // The declared parameters are `self`, the template (when the method
        // has one), the fixed ones, then the tail: `fn cnt(self: &L, ...xs:
        // Display)` has no template (batch 5 review: its first value was
        // passed as one).
        let fixed = self.variadic_info_for(target).unwrap_or(2).saturating_sub(1);
        self.begin_format_scratch(true);
        let (registers, owned) = self.compile_display_actuals(target, 1, args, fixed);
        for value in owned {
            self.transfer_expression_temporary(value);
        }
        let mut call_args = vec![receiver];
        call_args.extend(registers);
        let result = self.alloc_result_block(target);
        self.emit_call_by_name(target, &call_args, result);
        self.end_format_scratch();
        result
    }


    /// Whether `name` is a `...: Display` function, looked up by its
    /// declared name for monomorphized targets (`B.bm<i32>` passed its raw
    /// values as the `[str]` tail, plan C20ek).
    fn is_display_variadic(&self, name: &str) -> bool {
        self.str_variadic_fns.contains(name)
            || name
                .split_once('<')
                .is_some_and(|(declared, _)| self.str_variadic_fns.contains(declared))
    }

    /// Fixed-parameter count of a variadic callable, looked up by its
    /// declared name for monomorphized targets (`Bag.sum<i32>`).
    fn variadic_info_for(&self, call_target: &str) -> Option<usize> {
        self.variadic_fn_info
            .get(call_target)
            .or_else(|| {
                self.variadic_fn_info
                    .get(call_target.split('<').next().unwrap_or(call_target))
            })
            .copied()
    }

    /// Start a format call whose numeric arguments get private digit buffers.
    /// `private_buffers` is false for calls whose result may still view
    /// their arguments; conversions nested in them keep the static buffer
    /// rather than joining an enclosing format call's buffers.
    fn begin_format_scratch(&mut self, private_buffers: bool) {
        self.format_scratch.push(private_buffers.then(Vec::new));
        self.format_owners.push(Vec::new());
    }

    /// Release the digit buffers of the innermost format call; its result
    /// (an owned String) no longer refers to them.
    fn end_format_scratch(&mut self) {
        for (owner, action) in self.format_owners.pop().unwrap_or_default() {
            self.emit_drop_action(owner, action);
        }
        let Some(Some(buffers)) = self.format_scratch.pop() else {
            return;
        };
        for buffer in buffers {
            let argument = self.alloc_reg();
            self.chunk.emit(rrr(Opcode::Mov, argument, buffer, 0));
            let mut release = ri16(Opcode::Intrinsic, argument, 4);
            release.flags = 1;
            self.chunk.emit(release);
        }
    }

    /// Evaluate every format argument before converting any, as Rust's
    /// `format_args!` does: conversions allocate digit buffers, and an early
    /// exit (`?`) or branch inside a later argument must not skip their release.
    fn compile_format_arguments(&mut self, args: &[Expr], specs: &[String]) -> Vec<u8> {
        // Values run in written order and are passed in template order. A
        // value shown through `Display.to_string` becomes its text right
        // away: `to_string` reads the value in place, which a later value
        // may change or free (`println("{} {}", a[0], set(&a!))` read a
        // freed element, plan C20ef). Its text is a full-expression owner,
        // released by a later `?` too. Numbers and strings become text after
        // every value ran, so such an exit leaves no digit buffer behind.
        let mut values = vec![0u8; args.len()];
        let mut texts: Vec<Option<u8>> = vec![None; args.len()];
        for index in crate::parser::format::format_evaluation_order(args) {
            self.note_lent_arms(&args[index], &[]);
            let value = self.argument_value(&args[index], false);
            values[index] = value;
            if self.shows_through_to_string(&args[index]) {
                let spec = specs.get(index).map(String::as_str).unwrap_or("");
                texts[index] = Some(self.coerce_with_spec(value, spec, args[index].span));
            }
        }
        (0..args.len())
            .map(|index| match texts[index] {
                Some(text) => text,
                None => {
                    let spec = specs.get(index).map(String::as_str).unwrap_or("");
                    self.coerce_with_spec(values[index], spec, args[index].span)
                }
            })
            .collect()
    }

    /// Emit a numeric-to-text conversion. Inside a format call it writes into
    /// a fresh heap buffer, because the instruction's static scratch would be
    /// shared by every thread running the same code.
    /// Emit `PrimToStr` and return the resulting `str` (with its length when
    /// `str` is fat: the text is a fresh NUL-terminated buffer).
    fn emit_prim_to_str(&mut self, instruction: super::instruction::Instruction) -> u8 {
        let dst = instruction.ops[0];
        self.emit_prim_to_str_raw(instruction);
        if self.str_slots() > 1 {
            let block = self.reserve_reg_block(2);
            self.chunk.emit(rrr(Opcode::Mov, block, dst, 0));
            self.chunk.emit(rrr(Opcode::StrLen, block + 1, dst, 0));
            return block;
        }
        dst
    }

    fn emit_prim_to_str_raw(&mut self, mut instruction: super::instruction::Instruction) {
        if matches!(self.format_scratch.last(), Some(Some(_))) {
            let buffer = self.alloc_reg();
            self.chunk.emit(ri16(Opcode::MovI, buffer, 80));
            let mut allocate = ri16(Opcode::Intrinsic, buffer, 3);
            allocate.flags = 1;
            self.chunk.emit(allocate);
            instruction.ops[3] = buffer;
            instruction.flags |= crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG;
            if let Some(Some(buffers)) = self.format_scratch.last_mut() {
                buffers.push(buffer);
            }
        }
        self.chunk.emit(instruction);
    }


    fn declared_fixed_parameter_type(&self, target: &str, index: usize) -> Option<TypeKind> {
        let declared = target.split('<').next().unwrap_or(target);
        let Some(entry) = self
            .symbol_table
            .entries
            .iter()
            .find(|entry| entry.scope_depth == 0 && entry.name == declared)
        else {
            return None;
        };
        let fixed_count = entry
            .symbol
            .params
            .len()
            .saturating_sub(usize::from(entry.symbol.variadic));
        if index >= fixed_count {
            return None;
        }
        let Some(parameter) = entry.symbol.params.get(index) else {
            return None;
        };
        let names = entry
            .symbol
            .generic_params
            .iter()
            .chain(self.impl_generic_params.get(declared).into_iter().flatten())
            .cloned()
            .collect::<HashSet<_>>();
        match crate::type_resolution::resolve_type(
            parameter,
            self.type_aliases,
            &HashMap::new(),
            &names,
            |_| None,
        ) {
            Ok(ty) => Some(ty),
            Err(error) => {
                self.resolution_errors.borrow_mut().push(error.to_string());
                None
            }
        }
    }

    /// Whether actual `index` of a `...: Display` call stands in front of
    /// its tail (the template or a fixed argument); `parameter_offset` is
    /// the declared index of the first actual (1 after a method's `self`).
    fn display_call_fixed(&self, target: &str, parameter_offset: usize, index: usize) -> bool {
        let declared = self.variadic_info_for(target).unwrap_or(parameter_offset + 1);
        index + parameter_offset < declared
    }

    /// Whether a `...: Display` call moves its actual `index` into the
    /// callee: a fixed argument of an owned parameter. Until the call it is
    /// a pending owner of the full expression, so a later `?` destroys it
    /// (batch 5 review: `mid("{}", st, none()?)` leaked `st`).
    fn display_call_consumes(&self, target: &str, parameter_offset: usize, index: usize) -> bool {
        self.display_call_fixed(target, parameter_offset, index)
            && !self.format_fixed_parameter_is_view(target, index + parameter_offset)
    }

    /// Whether a fixed parameter of a `...: Display` callable takes a `str`
    /// view by value (`str`, `&str`, D-030): its argument is passed as the
    /// view. `&str!` and `&&str` point at a view's slot and take the address
    /// as written (batch 5 review: `o: &str!` got the view, and `*o = ..`
    /// wrote into the text's bytes).
    fn format_fixed_parameter_is_view(&self, target: &str, index: usize) -> bool {
        match self.declared_fixed_parameter_type(target, index) {
            Some(TypeKind::Str) => true,
            Some(TypeKind::Ref { inner }) => matches!(inner.node, TypeKind::Str),
            _ => false,
        }
    }

    fn coerce_to_display_str(&mut self, reg: u8, span: crate::parser::ast::Span) -> u8 {
        let key = (span.start, span.end);
        let source_ty = self.type_of_span(key);
        // A `str` chain is shown as its view: a shared level is its
        // referent's value and an exclusive one points at the referent's
        // slot (D-030), so `&&str!` is a `&str!` (plan C20fn: it was shown
        // as the view itself).
        if let Some(ty) = source_ty.as_ref().filter(|ty| is_string_view_type(ty)) {
            return self.load_string_view_chain(reg, ty);
        }
        let source_reg = reg;
        let source_ty_kept = source_ty.clone();
        let reg = self.load_reference_value(reg, source_ty.clone());
        let value_ty = source_ty.map(|ty| match ty {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type(&inner.node),
            other => other,
        });
        if let Some(offset) = value_ty
            .as_ref()
            .and_then(|ty| self.owned_string_data_offset(ty))
        {
            let data = self.emit_inline_load(reg, offset, self.str_slots());
            return data;
        }
        if let Some(text) = self.display_through_to_string(reg, source_reg, &source_ty_kept, &value_ty, span) {
            return text;
        }
        let unsigned = matches!(
            &value_ty,
            Some(
                TypeKind::Uint8
                    | TypeKind::Uint16
                    | TypeKind::Uint32
                    | TypeKind::Uint64
                    | TypeKind::Usize
            )
        );
        let type_tag: Option<u8> = match value_ty {
            Some(
                TypeKind::Int8
                | TypeKind::Int16
                | TypeKind::Int32
                | TypeKind::Int64
                | TypeKind::Uint8
                | TypeKind::Uint16
                | TypeKind::Uint32
                | TypeKind::Uint64
                | TypeKind::Isize
                | TypeKind::Usize,
            ) => Some(0), // int
            Some(TypeKind::Float16 | TypeKind::Float32 | TypeKind::Float64) => Some(1), // float
            Some(TypeKind::Bool) => Some(2),                                            // bool
            Some(ref ty) if is_string_view_type(ty) => None,
            // Unemitted generic helper chunks still need a representation.
            // Only an actual unspecialized declaration binder can use the
            // provisional integer formatting path; an unknown nominal name
            // never establishes a string representation.
            Some(TypeKind::Named {
                ref name,
                ref type_args,
            }) if type_args.is_empty()
                && self.bound_names.contains(name)
                && !self.type_subst.contains_key(name) =>
            {
                Some(0)
            }
            Some(
                TypeKind::Named { .. }
                | TypeKind::Ref { .. }
                | TypeKind::MutRef { .. }
                | TypeKind::RawPtr { .. }
                | TypeKind::Slice { .. },
            ) => {
                self.codegen_error.get_or_insert_with(|| format!(
                    "unsupported implicit display at {}:{}; an explicit string conversion is required",
                    span.line, span.col));
                return reg;
            }
            Some(TypeKind::Error) => {
                self.codegen_error.get_or_insert_with(|| {
                    format!(
                        "internal codegen invariant violated: format argument at {}:{} has no runtime representation",
                        span.line, span.col
                    )
                });
                return reg;
            }
            None | Some(_) => Some(0),
        };
        if let Some(tag) = type_tag {
            let dst = self.alloc_reg();
            let mut instr = rrr(Opcode::PrimToStr, dst, reg, tag);
            if tag == 0 && unsigned {
                instr.flags |= UNSIGNED_FLAG;
            }
            self.emit_prim_to_str(instr)
        } else {
            reg
        }
    }

    /// A value of a type implementing `Display` is shown through its
    /// `to_string(&self)`: the owned text lives until the format call ends.
    fn display_through_to_string(
        &mut self,
        value: u8,
        source: u8,
        source_ty: &Option<TypeKind>,
        value_ty: &Option<TypeKind>,
        span: Span,
    ) -> Option<u8> {
        let target = match value_ty {
            Some(ty) if is_dynamic_display(ty) => None,
            Some(ty) => Some(self.display_method_of(ty)?),
            None => return None,
        };
        // A borrowed argument is already the reference; a value is borrowed
        // through its slot.
        let reference = if target.is_none() {
            value
        } else if matches!(source_ty, Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. })) {
            source
        } else {
            let reference = self.alloc_reg();
            self.chunk.emit(mem_lea_block(value, reference, 0, 1));
            reference
        };
        // The text is produced into its full-expression slot when it has one
        // (no register of its own: a call may show many values).
        let slot = self
            .expression_temporaries
            .iter()
            .find(|temp| temp.display_text && temp.span == (span.start, span.end))
            .map(|temp| temp.slot);
        let owner = slot.unwrap_or_else(|| self.alloc_reg());
        match target {
            Some(target) => self.emit_call_by_name(&target, &[reference], owner),
            None => self.emit_dynamic_display_call(reference, owner)?,
        }
        let string_ty = self.format_result_type.clone()?;
        let offset = self.owned_string_data_offset(&string_ty)?;
        if let Some(temp) = self
            .expression_temporaries
            .iter_mut()
            .find(|temp| temp.display_text && temp.span == (span.start, span.end))
        {
            temp.produced = true;
            temp.value_reg = Some(owner);
        } else if let Some(action) = self.drop_action_for_resolved_type(&string_ty)
            && let Some(owners) = self.format_owners.last_mut()
        {
            owners.push((owner, action));
        }
        let data = self.emit_inline_load(owner, offset, self.str_slots());
        Some(data)
    }

    /// The function `Display.to_string` of `ty` names, when it is shown
    /// through one.
    fn display_method_of(&self, ty: &TypeKind) -> Option<String> {
        let TypeKind::Named { name, type_args } = ty else {
            return None;
        };
        if self.owned_string_data_offset(ty).is_some()
            || is_string_view_type(ty)
            || !self.trait_impls.get(name.as_str()).is_some_and(|traits| traits.contains("Display"))
        {
            return None;
        }
        let base = format!("{name}.to_string");
        let target = if type_args.is_empty() {
            base
        } else {
            let kinds: Vec<TypeKind> = type_args.iter().map(|arg| arg.node.clone()).collect();
            crate::semantic::typecheck::mangle_monomorphized(&base, &kinds)
        };
        self.fn_index.contains_key(&target).then_some(target)
    }

    /// `object.to_string()` of a `dyn Display`, through its vtable.
    fn emit_dynamic_display_call(&mut self, object: u8, text: u8) -> Option<()> {
        let slots = self.trait_method_slots.get("Display")?;
        let slot = slots.iter().position(|method| method == "to_string")?;
        let slot = self.qzi_u8(slot, "trait method slot");
        let (vtable, function, value) = (self.alloc_reg(), self.alloc_reg(), self.alloc_reg());
        self.chunk.emit(rrr(Opcode::FieldLoad, vtable, object, 8));
        self.chunk.emit(rrr(Opcode::VtblLoad, function, vtable, slot));
        self.chunk.emit(rrr(Opcode::FieldLoad, value, object, 0));
        let receiver = self.dynamic_receiver(object, value, "Display", "to_string");
        self.chunk.emit(rrr(Opcode::CallArg, receiver, 0, 0));
        self.chunk.emit(rrr(Opcode::CallReg, text, function, 0));
        Some(())
    }

    /// Coerce `reg` to str applying a format spec extracted from the template.
    /// Falls back to `coerce_to_display_str` for unknown or inapplicable specs.
    fn coerce_with_spec(&mut self, reg: u8, spec: &str, span: crate::parser::ast::Span) -> u8 {
        if spec.is_empty() {
            return self.coerce_to_display_str(reg, span);
        }
        let key = (span.start, span.end);
        let source_ty = self.type_of_span(key);
        let ty = source_ty.clone().map(|ty| match ty {
            TypeKind::Ref { inner } | TypeKind::MutRef { inner } => self.resolve_type(&inner.node),
            other => other,
        });
        let is_int = matches!(
            ty.as_ref(),
            Some(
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
        );
        let is_float = matches!(ty.as_ref(), Some(TypeKind::Float32 | TypeKind::Float64));
        let tag: Option<u8> = if is_int {
            match spec {
                "x" | "#x" => Some(3),
                "X" | "#X" => Some(4),
                "o" | "#o" => Some(5),
                "b" | "#b" => Some(6),
                _ => None,
            }
        } else if is_float && spec.starts_with('.') {
            let prec = spec[1..].parse::<u8>().unwrap_or(6).min(9);
            Some(20 + prec)
        } else {
            None
        };
        if let Some(t) = tag {
            let reg = self.load_reference_value(reg, source_ty);
            let dst = self.alloc_reg();
            self.emit_prim_to_str(rrr(Opcode::PrimToStr, dst, reg, t))
        } else {
            self.coerce_to_display_str(reg, span)
        }
    }

    /// A concrete value bound to a `dyn Trait` declaration becomes a trait
    /// object (see `coerce_to_dyn`) unless compile_expr already built it;
    /// other declarations take the value as is.
    fn coerce_declared_value(&mut self, src: u8, value: &Expr, declared: Option<&Type>) -> u8 {
        let Some(TypeKind::Dyn { trait_name }) = declared.map(|ty| &ty.node) else {
            return src;
        };
        if self.annotated_exprs.iter().any(|annotation| {
            annotation.span == value.span && annotation.dyn_coercion.is_some()
        }) {
            // compile_expr already built the trait object.
            return src;
        }
        let Some(TypeKind::Named { name, type_args }) =
            self.type_of_span((value.span.start, value.span.end))
        else {
            return src;
        };
        let type_args: Vec<TypeKind> = type_args.iter().map(|arg| arg.node.clone()).collect();
        self.coerce_to_dyn(src, &name, &type_args, trait_name)
    }

    /// Build a 24-byte trait object: word 0 the concrete value, word 1 the
    /// vtable, word 2 the destroy word (`DropAction::DynObject`).
    fn coerce_to_dyn(
        &mut self,
        obj_reg: u8,
        type_name: &str,
        type_args: &[TypeKind],
        trait_name: &str,
    ) -> u8 {
        let fat = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::New, fat, 24));
        // fat[0] = concrete ptr
        self.chunk.emit(rrr(Opcode::FieldStore, obj_reg, fat, 0));
        // fat[16] = the concrete type's drop function, or 0 if it owns nothing.
        let destroy = self.alloc_reg();
        let concrete = TypeKind::Named {
            name: type_name.to_string(),
            type_args: type_args
                .iter()
                .map(|argument| crate::parser::ast::Spanned::new(argument.clone(), crate::parser::ast::Span::new(0, 0, 0, 0)))
                .collect(),
        };
        match self.dyn_destroy(&concrete) {
            DynDestroy::Glue(glue) => {
                let constant = self.chunk.add_constant(ConstPoolEntry::FnAddr(glue));
                self.chunk.emit(ri16(Opcode::MovConst, destroy, constant));
            }
            DynDestroy::Storage => {
                self.chunk.emit(ri16(Opcode::MovI, destroy, DYN_DESTROY_STORAGE));
            }
            DynDestroy::Nothing => {
                self.chunk.emit(ri16(Opcode::MovI, destroy, 0));
            }
        }
        self.chunk.emit(rrr(Opcode::FieldStore, destroy, fat, 16));
        // Retain exact implementation symbols in semantic slot order. Native
        // emission must not reconstruct this layout from a source-only report.
        let methods = self.trait_method_slots.get(trait_name).map(|slots| {
            slots
                .iter()
                .map(|method| {
                    // A generic type's vtable holds its specialized methods.
                    let base = format!("{type_name}.{method}");
                    if type_args.is_empty() {
                        base
                    } else {
                        crate::semantic::typecheck::mangle_monomorphized(&base, type_args)
                    }
                })
                .collect::<Vec<_>>()
        });
        let Some(methods) = methods else {
            self.codegen_error
                .get_or_insert_with(|| format!("missing vtable layout for trait `{trait_name}`"));
            return fat;
        };
        if let Some(missing) = methods
            .iter()
            .find(|method| !self.fn_index.contains_key(*method))
        {
            self.codegen_error
                .get_or_insert_with(|| format!("missing vtable implementation `{missing}`"));
            return fat;
        }
        // Each instantiation of a generic type has its own table.
        let layout_type = if type_args.is_empty() {
            type_name.to_string()
        } else {
            crate::semantic::typecheck::mangle_monomorphized(type_name, type_args)
        };
        let layout = super::vtable::VtableLayout {
            type_name: layout_type,
            trait_name: trait_name.to_string(),
            methods,
        };
        if let Err(error) = layout.validate() {
            self.codegen_error.get_or_insert(error);
            return fat;
        }
        let vtbl_reg = self.alloc_reg();
        let idx = self.chunk.add_constant(ConstPoolEntry::Vtable(layout));
        self.chunk.emit(ri16(Opcode::MovConst, vtbl_reg, idx));
        self.chunk.emit(rrr(Opcode::FieldStore, vtbl_reg, fat, 8));
        fat
    }

    fn compile_expr(&mut self, expr: &Expr) -> u8 {
        // A zero-argument call may share its span with its callee identifier.
        // Claim the request before descending, then transfer only its result.
        let consumed = self
            .pending_consumption
            .remove(&(expr.span.start, expr.span.end));
        let root = self.expression_depth == 0;
        if root {
            self.begin_expression_temporaries(expr);
        }
        self.expression_depth += 1;
        let key = (expr.span.start, expr.span.end);
        let lends_view = self.exclusive_view_lend(key).is_some();
        if lends_view {
            self.view_lends_in_progress.insert(key);
        }
        let reg = self.compile_expr_inner(expr);
        if lends_view {
            self.view_lends_in_progress.remove(&key);
        }
        let mut reg = self.emit_autoderef_load(expr.span, reg);
        // `__ptr_read` leaves the element in place, so a `Copy` aggregate
        // read out of a container gets its own storage shell. `Array.index`
        // loads a place for `a[i]`; called as a method its result is owned.
        let element_read = match &expr.node {
            ExprKind::Call { .. } => Some("array.__ptr_read"),
            ExprKind::MethodCall { .. } => Some("Array.index"),
            _ => None,
        };
        if let Some(element_read) = element_read
            && self.resolved_fn_for_span(expr.span).as_deref() == Some(element_read)
            && let Some(ty) = self.type_of_expr(expr)
            && self.is_copy_aggregate(&ty)
        {
            reg = self.emit_struct_copy(reg, &ty);
        }
        // `Enum.Variant` is a constructor, not a place: its fresh value moves.
        let variant_constructor = matches!(&expr.node, ExprKind::Field { object, name }
            if matches!(&object.node, ExprKind::Ident(enum_name)
                if !self.regs.contains_key(enum_name)
                    && self.enum_defs.get(enum_name).is_some_and(|variants| variants.contains_key(name))));
        // A bare variant (`None`) is a fresh value, not a place: copying it
        // leaked the original shell (review 2026-12-09, `Option[i32]`).
        let bare_constructor = matches!(&expr.node, ExprKind::Ident(name) if !self.regs.contains_key(name));
        // `*(p as *T)` of a type parameter `T` takes the value out of raw
        // storage (a task result, a buffer slot), like `ptr::read`: copying
        // a `Copy` aggregate there leaked the storage left behind (plan C25).
        // A raw read of a concrete `Copy` type still copies.
        let raw_read = self.takes_raw_storage(expr);
        let copied_place = consumed
            && !variant_constructor
            && !bare_constructor
            && !raw_read
            && !self.is_index_call_result(expr)
            // A part of a temporary moves out of it: a copy would leave the
            // part itself without an owner (plan C20hq).
            && self.struct_temporary_field_drop(expr).is_none()
            && self.fixed_array_temporary_element_drop(expr).is_none()
            && matches!(
                expr.node,
                ExprKind::Ident(_)
                    | ExprKind::Field { .. }
                    | ExprKind::Unary { op: UnaryOpKind::Deref, .. }
                    | ExprKind::Index { .. }
            )
            && self
                .type_of_expr(expr)
                .is_some_and(|ty| self.is_copy_aggregate(&ty));
        if matches!(expr.node, ExprKind::Assign { .. }) {
            self.transfer_expression_temporary(reg);
        }
        // The value of an assignment is its target's storage: a consumer of a
        // `Copy` aggregate one (`showw((o = W { x: 9 }))`, `ret (*o = ..)`,
        // an untyped closure body) gets a copy, or it freed the target's
        // shell (plan C20et).
        let assigned = strip_codegen_groups(expr);
        let assigned_copy = consumed
            && matches!(assigned.node, ExprKind::Assign { .. })
            && self.type_of_expr(expr).is_some_and(|ty| self.is_copy_aggregate(&ty));
        let assigned_key = (assigned.span.start, assigned.span.end);
        if assigned_copy && self.copied_values.contains(&assigned_key) {
            // The assignment inside this group already gave its consumer a
            // copy; the target keeps its value.
        } else if copied_place || assigned_copy {
            self.copied_values.insert((expr.span.start, expr.span.end));
            if assigned_copy {
                self.copied_values.insert(assigned_key);
            }
            // A `Copy` struct place stays usable: the consumer receives its
            // own storage shell (D-025).
            let ty = self.type_of_expr(expr).expect("copied place has a type");
            reg = self.emit_struct_copy(reg, &ty);
        } else if consumed {
            // Pending argument ownership remains in a full-expression slot
            // until the call commits, including through groups and match arms.
            self.mark_consumed_binding(expr, reg);
        }
        if let Some(temp) = self
            .expression_temporaries
            .iter_mut()
            .find(|temp| temp.holds_value_of(expr))
            && (temp.producer || temp.consumed || consumed)
        {
            let width = temp.action.inline_slots().max(1);
            if width > 1 {
                let slot = temp.slot;
                self.emit_block_copy(slot, reg, width);
            } else {
                self.chunk.emit(rrr(Opcode::Mov, temp.slot, reg, 0));
            }
            let temp = self
                .expression_temporaries
                .iter_mut()
                .find(|temp| temp.holds_value_of(expr))
                .expect("temporary found above");
            temp.produced = true;
            temp.value_reg = Some(reg);
        }
        // `&a` of a fixed array lent as `[T]` (plan C15): a slice is the
        // element block's address and its length.
        if let Some(length) = self
            .annotation_at((expr.span.start, expr.span.end))
            .and_then(|annotation| annotation.slice_coercion)
        {
            let slice = self.reserve_reg_block(2);
            self.chunk.emit(rrr(Opcode::Mov, slice, reg, 0));
            let length = self.qzi_u16_from_u64(length, "fixed array length");
            self.chunk.emit(ri16(Opcode::MovI, slice + 1, length));
            reg = slice;
        }
        if let Some((name, type_args, trait_name, borrowed)) = self.claim_dyn_coercion(expr) {
            if borrowed {
                reg = self.borrowed_dyn_reference(expr, reg, &name, &type_args, &trait_name);
            } else {
                // The trait object owns the value from here on.
                self.transfer_expression_temporary(reg);
                reg = self.coerce_to_dyn(reg, &name, &type_args, &trait_name);
                let span = (expr.span.start, expr.span.end);
                if let Some(temp) = self.expression_temporaries.iter_mut().find(|temp| temp.converted && temp.span == span) {
                    temp.produced = true;
                    temp.value_reg = Some(reg);
                    let slot = temp.slot;
                    self.chunk.emit(rrr(Opcode::Mov, slot, reg, 0));
                }
            }
            self.dyn_coercions_in_progress.remove(&(expr.span.start, expr.span.end));
        }
        self.expression_depth -= 1;
        if root {
            let retained = self
                .type_of_expr(expr)
                .filter(|ty| matches!(ty, TypeKind::Named { .. }))
                .and_then(|ty| self.drop_action_for_type(&ty))
                .map(|_| reg);
            self.emit_expression_temporary_cleanup(retained);
            self.expression_temporaries.clear();
            self.refresh_pad();
            self.pending_consumption.clear();
            // Every value evaluated ahead in written order is passed by its
            // call within the same full expression; one left over was
            // evaluated for nothing (plan C20dz review).
            if !self.written_order_values.is_empty() {
                self.codegen_error.get_or_insert(
                    "a named call argument was evaluated but not passed".to_string(),
                );
                self.written_order_values.clear();
            }
        }
        reg
    }

    /// Whether `ty` is a `Copy` value held in storage shells: a `Copy`
    /// aggregate or a fixed array of them.
    fn is_copy_storage(&self, ty: &TypeKind) -> bool {
        self.is_copy_aggregate(ty) || self.copy_array_shell_words(ty).is_some_and(|(_, shells)| !shells.is_empty())
    }

    /// The loop variable of a `for` reads a `Copy` aggregate element in
    /// place. A body that may change the variable gets a copy instead, owned
    /// for one iteration: a change reached the iterated value, and a
    /// replaced shell was freed twice (plan C20hz). Opens the iteration's
    /// drop scope and returns whether it did.
    fn own_loop_variable(
        &mut self,
        variable: Option<&String>,
        register: Option<u8>,
        iterated: Option<&TypeKind>,
        body: &Block,
    ) -> bool {
        let (Some(variable), Some(register)) = (variable, register) else {
            return false;
        };
        let element = match iterated {
            Some(TypeKind::Array { elem_ty, .. } | TypeKind::Slice { elem_ty }) => self.resolve_type(&elem_ty.node),
            Some(TypeKind::Named { type_args, .. }) if type_args.len() == 1 => self.resolve_type(&type_args[0].node),
            _ => return false,
        };
        if !self.is_copy_storage(&element) || !crate::parser::captures::block_may_change(body, variable) {
            return false;
        }
        let scratch = self.next_reg;
        let copy = self.emit_struct_copy(register, &element);
        let slots = self.type_slot_count(&element).max(1);
        self.emit_block_copy(register, copy, slots);
        self.release_scratch_registers(scratch);
        self.local_types.insert(variable.clone(), element.clone());
        self.drop_scopes.push(Vec::new());
        self.register_drop_local(variable, register, Some(element));
        true
    }

    /// Whether `ty` is a struct or enum with an `impl Copy` (`@derive(Copy)`).
    fn is_copy_aggregate(&self, ty: &TypeKind) -> bool {
        self.is_copy_aggregate_at(ty, 0)
    }

    /// A `@derive(Copy)` generic struct is `Copy` exactly when its type
    /// arguments are: every field of this specialization must own nothing
    /// (or be a `Copy` struct itself). `P[String]` moves.
    fn is_copy_aggregate_at(&self, ty: &TypeKind, depth: usize) -> bool {
        // D-045 stage 2: a fixed array of `Copy` aggregates.
        if matches!(self.resolve_type(ty), TypeKind::Array { .. }) {
            return depth <= 16 && self.copy_array_shell_words(ty).is_some_and(|(_, shells)| !shells.is_empty());
        }
        let TypeKind::Named { name, type_args } = self.resolve_type(ty) else {
            return false;
        };
        if depth > 16 || !self.trait_impls.get(&name).is_some_and(|traits| traits.contains("Copy")) {
            return false;
        }
        if let Some((params, variants)) = self.enum_payloads.get(name.as_str()) {
            let substitution: HashMap<String, TypeKind> = params
                .iter()
                .cloned()
                .zip(type_args.iter().map(|argument| argument.node.clone()))
                .collect();
            return variants.iter().flatten().all(|payload| {
                let payload = self.resolve_type(&crate::semantic::typecheck::substitute_type_kind(payload, &substitution));
                self.is_copy_aggregate_at(&payload, depth + 1) || self.drop_action_for_type(&payload).is_none()
            });
        }
        if !self.struct_defs.contains_key(name.as_str()) {
            return false;
        }
        if type_args.is_empty() {
            return true;
        }
        let params = self.struct_generic_params.get(&name).cloned().unwrap_or_default();
        let substitution: HashMap<String, TypeKind> = params
            .iter()
            .cloned()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        let fields = self.struct_defs.get(name.as_str()).cloned().unwrap_or_default();
        fields.iter().all(|(_, field_ty)| {
            let field_ty = self.resolve_type(&crate::semantic::typecheck::substitute_type_kind(
                field_ty,
                &substitution,
            ));
            self.is_copy_aggregate_at(&field_ty, depth + 1)
                || self.drop_action_for_type(&field_ty).is_none()
        })
    }

    /// A new allocation holding a copy of the `Copy` enum in `src`: the
    /// current variant's discriminant and payload words; `Copy` struct and
    /// enum payloads are copied recursively.
    fn emit_enum_copy(&mut self, src: u8, ty: &TypeKind) -> u8 {
        let resolved = self.resolve_type(ty);
        let TypeKind::Named { name, .. } = &resolved else {
            return src;
        };
        let variant_count = self.enum_payloads.get(name.as_str()).map_or(0, |(_, variants)| variants.len());
        let copy = self.alloc_reg();
        let discriminant = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::FieldLoad, discriminant, src, ENUM_DISCRIM_OFFSET));
        let mut done = Vec::new();
        for tag in 0..variant_count {
            let payloads = self.enum_variant_payload_types(&resolved, tag).unwrap_or_default();
            let layout = self.enum_payload_layout(Some(&resolved), tag, payloads.len());
            let words: usize = layout.iter().map(|(_, slots)| *slots).sum();
            let expected = self.alloc_reg();
            let encoded = self.qzi_u16(tag, "enum variant tag");
            self.chunk.emit(ri16(Opcode::MovI, expected, encoded));
            self.chunk.emit(rrr(Opcode::Cmp, 0, discriminant, expected));
            let other = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
            self.chunk.emit(ri16(Opcode::New, copy, enum_variant_alloc_size(words)));
            self.chunk.emit(field_store(discriminant, copy, u16::from(ENUM_DISCRIM_OFFSET)));
            for (payload, (offset, slots)) in payloads.iter().zip(&layout) {
                self.emit_copy_words(src, copy, *offset, payload, *slots);
            }
            done.push(self.chunk.emit(ri16(Opcode::Jmp, 0, 0)));
            self.chunk.patch_jump(other, self.chunk.len() as u16);
        }
        let end = self.chunk.len() as u16;
        for jump in done {
            self.chunk.patch_jump(jump, end);
        }
        copy
    }

    /// A new storage shell holding a copy of the `Copy` struct in `src`;
    /// nested `Copy` struct fields are copied recursively.
    fn emit_struct_copy(&mut self, src: u8, ty: &TypeKind) -> u8 {
        // D-045 stage 2: a fixed array of `Copy` aggregates in a register
        // block: copy the words, then give every element its own shell.
        if let Some((words, shells)) = self.copy_array_shell_words(ty) {
            let block = self.reserve_reg_block(words.max(1));
            self.emit_block_copy(block, src, words);
            for (word, element) in shells {
                let slot = block + word as u8;
                let copied = self.emit_struct_copy(slot, &element);
                self.chunk.emit(rrr(Opcode::Mov, slot, copied, 0));
            }
            return block;
        }
        let TypeKind::Named { name, type_args } = self.resolve_type(ty) else {
            return src;
        };
        if self.enum_payloads.contains_key(name.as_str()) {
            return self.emit_enum_copy(src, ty);
        }
        let Some(fields) = self.struct_defs.get(name.as_str()).cloned() else {
            return src;
        };
        let params = self.struct_generic_params.get(&name).cloned().unwrap_or_default();
        let substitution: HashMap<String, TypeKind> = params
            .iter()
            .cloned()
            .zip(type_args.iter().map(|argument| argument.node.clone()))
            .collect();
        // A generic struct's layout follows its instantiation, and a field may
        // span several words (a fat `str`, D-030; an inline fixed array).
        let offsets = self.struct_offsets_for(&name, &type_args);
        let size = self
            .struct_size_for(&name, &type_args)
            .unwrap_or(fields.len() * 8);
        let size = u16::try_from(size).unwrap_or(0);
        let repr_c = self.repr_c_structs.contains(&name);
        let copy = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::New, copy, size));
        for (field, field_ty) in fields {
            let offset = offsets
                .iter()
                .find(|(candidate, _)| *candidate == field)
                .and_then(|(_, offset)| u16::try_from(*offset).ok())
                .unwrap_or_else(|| self.field_offset_by_name(&name, &field));
            let field_ty = crate::semantic::typecheck::substitute_type_kind(&field_ty, &substitution);
            let slots = if repr_c {
                1
            } else {
                crate::runtime_layout::runtime_value_layout(&self.resolve_type(&field_ty))
                    .slot_count()
                    .unwrap_or(1)
                    .max(1)
            };
            self.emit_copy_words(src, copy, offset, &field_ty, slots);
        }
        copy
    }

    /// Copy the `slots` words of a `ty` value at `offset` of storage `src`
    /// into storage `copy`. A `Copy` aggregate gets its own shell; in a fixed
    /// array of them (inline, one word per element) every element does.
    fn emit_copy_words(&mut self, src: u8, copy: u8, offset: u16, ty: &TypeKind, slots: usize) {
        if matches!(self.resolve_type(ty), TypeKind::Named { .. }) && self.is_copy_aggregate(ty) {
            let value = self.alloc_reg();
            self.chunk.emit(field_load(value, src, offset));
            let value = self.emit_struct_copy(value, ty);
            self.chunk.emit(field_store(value, copy, offset));
            return;
        }
        let shells = self.copy_array_shell_words(ty).map(|(_, shells)| shells).unwrap_or_default();
        for slot in 0..slots {
            let word = offset + 8 * slot as u16;
            let mut value = self.alloc_reg();
            self.chunk.emit(field_load(value, src, word));
            if let Some((_, element)) = shells.iter().find(|(index, _)| *index == slot) {
                value = self.emit_struct_copy(value, element);
            }
            self.chunk.emit(field_store(value, copy, word));
        }
    }

    /// For a fixed array (possibly nested) of `Copy` aggregates: its word
    /// count and the words holding element storage shells, with their types.
    fn copy_array_shell_words(&self, ty: &TypeKind) -> Option<(usize, Vec<(usize, TypeKind)>)> {
        let TypeKind::Array { elem_ty, len } = self.resolve_type(ty) else {
            return None;
        };
        let element = self.resolve_type(&elem_ty.node);
        let element_words = crate::runtime_layout::runtime_value_layout(&element).slot_count()?.max(1);
        let inner = if matches!(element, TypeKind::Named { .. }) && self.is_copy_aggregate(&element) {
            vec![(0, element)]
        } else {
            self.copy_array_shell_words(&element)?.1
        };
        let len = usize::try_from(len).ok()?;
        let shells = (0..len)
            .flat_map(|index| inner.iter().map(move |(word, ty)| (index * element_words + word, ty.clone())))
            .collect();
        Some((len * element_words, shells))
    }

    fn compile_expr_inner(&mut self, expr: &Expr) -> u8 {
        // An integer literal expression in a float slot (`const y: f64 = 2`,
        // `1.5 + 2`, `-3` for an `f64` parameter) is that float, not the
        // integer's bits (plan C20fq): the checker types it as the float.
        if let Some(value) = crate::evaluation::integer_literal_value(expr)
            && matches!(
                self.type_of_expr(expr).map(|ty| self.resolve_type(&ty)),
                Some(TypeKind::Float16 | TypeKind::Float32 | TypeKind::Float64)
            )
        {
            return self.emit_literal(&Literal::Float(value as f64));
        }
        // Const-fold: if the semantic pass computed a known value for a non-trivial
        // expression, emit it directly instead of computing it at runtime.
        // Skip Ident (value already in a register) and Literal (emits directly below).
        let key = (expr.span.start, expr.span.end);
        if !matches!(expr.node, ExprKind::Ident(_) | ExprKind::Literal(_))
            && let Some(cv) = self.const_map.get(&key).cloned()
        {
            return self.emit_const_value(cv);
        }
        // A module-level const has no register: its value is substituted.
        if let ExprKind::Ident(name) = &expr.node
            && !self.regs.contains_key(name)
            && let Some(cv) = self.const_map.get(&key).cloned()
        {
            return self.emit_const_value(cv);
        }

        match &expr.node {
            ExprKind::Literal(Literal::String(text)) => self.emit_string_literal(expr, text),
            ExprKind::Literal(lit) => self.emit_literal(lit),

            ExprKind::Ident(name) => {
                if let Some(global) = self.foreign_global_for_span(expr.span) {
                    let address = self.emit_foreign_global_address(&global);
                    let (width, signed, _, float32) = self.c_memory_access(&global.ty);
                    return self.emit_c_load(address, width, signed, float32);
                }
                // Use sema-resolved name when available (handles namespacing).
                let resolved_name = self
                    .resolved_fn_for_span(expr.span)
                    .unwrap_or_else(|| name.clone());
                // Zero-arg enum variant used as a value (e.g. `None`).
                // Only if not bound as a local variable.
                if !self.regs.contains_key(resolved_name.as_str()) {
                    if let Some(tag) = self.enum_ctor_tag(&resolved_name, self.type_of_expr(expr)) {
                        let dst = self.alloc_reg();
                        let ptr = self.alloc_reg();
                        self.chunk
                            .emit(ri16(Opcode::New, ptr, enum_variant_alloc_size(0)));
                        let tag_reg = self.alloc_reg();
                        let encoded_tag = self.qzi_u16(tag, "enum variant tag");
                        self.chunk.emit(ri16(Opcode::MovI, tag_reg, encoded_tag));
                        self.chunk
                            .emit(rrr(Opcode::FieldStore, tag_reg, ptr, ENUM_DISCRIM_OFFSET));
                        self.chunk.emit(rrr(Opcode::Mov, dst, ptr, 0));
                        return dst;
                    }
                    // Function name used as a value → wrap in forwarder + env struct.
                    // All fn-ptr values use the env struct representation for uniform dispatch.
                    if self.is_c_abi_function_span(expr.span)
                        && let Some(address) = self.emit_c_callback_address(&resolved_name)
                    {
                        return address;
                    }
                    if self.fn_index.contains_key(resolved_name.as_str()) {
                        let fn_ty = self.type_map.get(&key).cloned();
                        let fwd_name = format!("__quazi_fwd_{}", resolved_name);
                        let fwd_chunk = self.function_value_forwarder(&fwd_name, &resolved_name, fn_ty.as_ref());
                        if !self
                            .output_chunks
                            .iter()
                            .any(|chunk| chunk.name == fwd_name)
                        {
                            self.output_chunks.push(fwd_chunk);
                        }
                        // Env struct: {fn_ptr: forwarder_addr}
                        let env_ptr = self.alloc_reg();
                        self.chunk.emit(ri16(Opcode::New, env_ptr, 16));
                        let fn_addr_reg = self.alloc_reg();
                        let cidx = self.chunk.add_constant(ConstPoolEntry::FnAddr(fwd_name));
                        self.chunk.emit(ri16(Opcode::MovConst, fn_addr_reg, cidx));
                        self.chunk.emit(rrr(
                            Opcode::FieldStore,
                            fn_addr_reg,
                            env_ptr,
                            ENUM_DISCRIM_OFFSET,
                        ));
                        self.closure_env_regs.insert(env_ptr);
                        return env_ptr;
                    }
                }
                self.reg_of(name)
            }

            ExprKind::Spread(_) => {
                self.codegen_error.get_or_insert_with(|| {
                    "a forwarded variadic `...values` is only valid as a variadic call's tail"
                        .to_string()
                });
                self.alloc_reg()
            }
            ExprKind::Group(_) => {
                let ExpressionControl::UnaryChild(inner) = expression_control(expr) else {
                    unreachable!("transparent operand");
                };
                self.compile_expr(inner)
            }

            ExprKind::Cast { expr: inner, ty } => {
                let value = self.compile_expr(inner);
                match self.type_of_expr(inner) {
                    Some(source) => {
                        let target = self.resolve_type(&ty.node);
                        self.emit_numeric_cast(value, &source, &target)
                    }
                    None => value,
                }
            }

            ExprKind::Unary { op, .. } => {
                let ExpressionControl::UnaryChild(inner) = expression_control(expr) else {
                    unreachable!("unary operand");
                };
                match op {
                    UnaryOpKind::Ref | UnaryOpKind::RefMut => self.compile_place_address(op, inner),
                    UnaryOpKind::Deref => {
                        let ptr = self.compile_expr(inner);
                        let pointer_ty = self.type_of_expr(inner).or_else(|| match &inner.node {
                            ExprKind::Ident(name) => self.local_types.get(name).cloned(),
                            _ => None,
                        });
                        if matches!(
                            pointer_ty,
                            Some(TypeKind::Ref { .. } | TypeKind::MutRef { .. })
                        ) {
                            return self.load_reference_value(ptr, pointer_ty);
                        }
                        if let Some(TypeKind::RawPtr { inner, .. }) = &pointer_ty
                            && let TypeKind::Named { name, .. } = self.resolve_type(&inner.node)
                            && self.repr_c_structs.contains(&name)
                        {
                            // A C aggregate value is represented by its inline
                            // storage address, not by the contents of word zero.
                            return ptr;
                        }
                        if self.raw_pointee_is_zero_sized(pointer_ty.as_ref()) {
                            let dst = self.alloc_reg();
                            self.chunk.emit(ri16(Opcode::MovI, dst, 0));
                            return dst;
                        }
                        // A multi-slot pointee (`*[i64; 3]`, a generic `*T`)
                        // occupies consecutive words.
                        let slots = self.raw_pointee_slots(pointer_ty.as_ref());
                        if slots > 1 {
                            return self.emit_inline_load(ptr, 0, slots);
                        }
                        let (width, signed, float32) = self.raw_pointee_access(inner);
                        self.emit_c_load(ptr, width, signed, float32)
                    }
                    UnaryOpKind::Neg => {
                        let src = self.compile_expr(inner);
                        let dst = self.alloc_reg();
                        let mut instruction = rrr(Opcode::Neg, dst, src, 0);
                        let inner_key = (inner.span.start, inner.span.end);
                        if self.is_float_span(inner_key) {
                            instruction.flags |= FLOAT_FLAG;
                            self.chunk.emit(instruction);
                            return dst;
                        }
                        self.chunk.emit(instruction);
                        if crate::evaluation::is_integer_literal_expression(inner) {
                            return dst;
                        }
                        let zero = self.alloc_reg();
                        self.chunk.emit(ri16(Opcode::MovI, zero, 0));
                        self.emit_overflow_checked(
                            OverflowOp::Negate,
                            zero,
                            src,
                            dst,
                            inner_key,
                            expr.span,
                        )
                    }
                    UnaryOpKind::Not => {
                        let src = self.compile_expr(inner);
                        let dst = self.alloc_reg();
                        // Logical not: dst = (src == 0) ? 1 : 0
                        self.chunk.emit(ri16(Opcode::MovI, dst, 1));
                        let jump_idx = self.chunk.emit(ri16(Opcode::Jz, src, 0));
                        self.chunk.emit(ri16(Opcode::MovI, dst, 0));
                        self.chunk.patch_jump(jump_idx, self.chunk.len() as u16);
                        dst
                    }
                }
            }

            // The shared operand plan controls which RHS evaluation is reachable.
            ExprKind::Binary {
                op: BinOpKind::AndAnd | BinOpKind::OrOr,
                ..
            } => {
                let ExpressionControl::ShortCircuit {
                    left,
                    right,
                    evaluate_right_on,
                } = expression_control(expr)
                else {
                    unreachable!("logical operands");
                };
                let left_value = self.compile_expr(left);
                let dst = self.alloc_reg();
                let shortcut = self.chunk.emit(ri16(
                    if evaluate_right_on {
                        Opcode::Jz
                    } else {
                        Opcode::Jnz
                    },
                    left_value,
                    0,
                ));
                let right_value = self.compile_expr(right);
                // Logical expressions have bool type even for integer operands.
                // Materialize a canonical 0/1 on the evaluated path as well as
                // the shortcut path, matching semantic constant evaluation.
                self.chunk.emit(ri16(Opcode::MovI, dst, 0));
                let right_is_zero = self.chunk.emit(ri16(Opcode::Jz, right_value, 0));
                self.chunk.emit(ri16(Opcode::MovI, dst, 1));
                self.chunk
                    .patch_jump(right_is_zero, self.chunk.len() as u16);
                let end = self.chunk.emit(ri16(Opcode::Jmp, 0, 0));
                self.chunk.patch_jump(shortcut, self.chunk.len() as u16);
                self.chunk
                    .emit(ri16(Opcode::MovI, dst, u16::from(!evaluate_right_on)));
                self.chunk.patch_jump(end, self.chunk.len() as u16);
                dst
            }

            ExprKind::Binary { op, .. } => {
                let ExpressionControl::EagerBinary { left, right } = expression_control(expr)
                else {
                    unreachable!("eager binary operands");
                };
                let left_key = (left.span.start, left.span.end);
                let width_operand = crate::evaluation::integer_width_operand(op, left, right);
                let is_float = self.is_float_span(left_key);
                // A literal-only left operand takes the right operand's type.
                let is_unsigned = self.is_unsigned_span(
                    width_operand.map_or(left_key, |operand| (operand.span.start, operand.span.end)),
                );
                let is_str = self.is_str_span(left_key);
                let right_is_str = self.is_str_span((right.span.start, right.span.end));
                let string_comparison = is_comparison(op) && is_str && right_is_str;
                let (r1, r2) = if string_comparison {
                    let result = self.emit_string_cmp(left, right);
                    let zero = self.alloc_reg();
                    self.chunk.emit(ri16(Opcode::MovI, zero, 0));
                    (result, zero)
                } else if matches!(op, BinOpKind::Add) && is_str && right_is_str {
                    let left_value = self.compile_value(left);
                    let left_data = self.string_data_reg(left, left_value);
                    let right_value = self.compile_expr(right);
                    let right_data = self.string_data_reg(right, right_value);
                    (left_data, right_data)
                } else {
                    (self.compile_value(left), self.compile_value(right))
                };
                let dst = self.alloc_reg();
                let arith = if is_float { rrr_f } else { rrr };
                match op {
                    BinOpKind::Add if is_str && self.str_slots() > 1 => {
                        // str + str with fat views: the concat intrinsic (ID 14)
                        // takes both pointers and lengths; the result length is
                        // their sum.
                        let arguments = self.reserve_reg_block(4);
                        self.chunk.emit(rrr(Opcode::Mov, arguments, r1, 0));
                        self.chunk.emit(rrr(Opcode::Mov, arguments + 1, r1 + 1, 0));
                        self.chunk.emit(rrr(Opcode::Mov, arguments + 2, r2, 0));
                        self.chunk.emit(rrr(Opcode::Mov, arguments + 3, r2 + 1, 0));
                        let mut instr = ri16(Opcode::Intrinsic, arguments, 14);
                        instr.flags = 4;
                        self.chunk.emit(instr);
                        let block = self.reserve_reg_block(2);
                        self.chunk.emit(rrr(Opcode::Mov, block, arguments, 0));
                        self.chunk.emit(rrr(Opcode::Add, block + 1, r1 + 1, r2 + 1));
                        return block;
                    }
                    BinOpKind::Add if is_str => {
                        // str + str: call runtime concat intrinsic (ID 14).
                        // Arguments must be in consecutive registers starting at `dst`.
                        let arg2 = self.alloc_reg(); // dst + 1
                        self.chunk.emit(rrr(Opcode::Mov, dst, r1, 0));
                        self.chunk.emit(rrr(Opcode::Mov, arg2, r2, 0));
                        let mut instr = ri16(Opcode::Intrinsic, dst, 14);
                        instr.flags = 2; // 2 arguments
                        self.chunk.emit(instr);
                        if self.str_slots() > 1 {
                            // A fat `str` result: the fresh NUL-terminated
                            // buffer and its length.
                            let block = self.reserve_reg_block(2);
                            self.chunk.emit(rrr(Opcode::Mov, block, dst, 0));
                            self.chunk.emit(rrr(Opcode::StrLen, block + 1, dst, 0));
                            return block;
                        }
                    }
                    BinOpKind::Add => {
                        self.chunk.emit(arith(Opcode::Add, dst, r1, r2));
                    }
                    BinOpKind::Sub => {
                        self.chunk.emit(arith(Opcode::Sub, dst, r1, r2));
                    }
                    BinOpKind::Mul => {
                        self.chunk.emit(arith(Opcode::Mul, dst, r1, r2));
                    }
                    BinOpKind::Div => {
                        if !is_float {
                            self.emit_integer_zero_guard(r2, expr.span, "integer division by zero");
                            if let Some(operand) = width_operand {
                                self.emit_signed_division_guard(
                                    r1,
                                    r2,
                                    (operand.span.start, operand.span.end),
                                    expr.span,
                                    false,
                                );
                            }
                        }
                        let mut instruction = arith(Opcode::Div, dst, r1, r2);
                        if is_unsigned {
                            instruction.flags |= UNSIGNED_FLAG;
                        }
                        self.chunk.emit(instruction);
                    }
                    BinOpKind::Mod => {
                        if !is_float {
                            self.emit_integer_zero_guard(
                                r2,
                                expr.span,
                                "integer remainder by zero",
                            );
                            if let Some(operand) = width_operand {
                                self.emit_signed_division_guard(
                                    r1,
                                    r2,
                                    (operand.span.start, operand.span.end),
                                    expr.span,
                                    true,
                                );
                            }
                        }
                        let mut instruction = arith(Opcode::Mod, dst, r1, r2);
                        if is_unsigned {
                            instruction.flags |= UNSIGNED_FLAG;
                        }
                        self.chunk.emit(instruction);
                    }
                    // Comparisons: materialize bool result into dst.
                    _ if is_comparison(op) => {
                        self.chunk.emit(arith(Opcode::Cmp, 0, r1, r2));
                        self.chunk.emit(ri16(Opcode::MovI, dst, 1));
                        let mut jump = ri16(direct_cmp(op), 0, 0);
                        if is_float {
                            jump.flags |= FLOAT_FLAG;
                        } else if is_unsigned && is_ordered_comparison(op) {
                            jump.flags |= UNSIGNED_FLAG;
                        }
                        let skip = self.chunk.emit(jump);
                        self.chunk.emit(ri16(Opcode::MovI, dst, 0));
                        self.chunk.patch_jump(skip, self.chunk.len() as u16);
                    }
                    BinOpKind::Pow => {
                        self.emit_power(dst, r1, r2, left, right, expr.span);
                    }
                    BinOpKind::BitAnd => {
                        self.chunk.emit(rrr(Opcode::And, dst, r1, r2));
                    }
                    BinOpKind::BitOr => {
                        self.chunk.emit(rrr(Opcode::Or, dst, r1, r2));
                    }
                    BinOpKind::BitXor => {
                        self.chunk.emit(rrr(Opcode::Xor, dst, r1, r2));
                    }
                    BinOpKind::Shl => {
                        self.chunk.emit(rrr(Opcode::Shl, dst, r1, r2));
                    }
                    BinOpKind::Shr => {
                        let opcode = if is_unsigned {
                            Opcode::Shr
                        } else {
                            Opcode::Sar
                        };
                        self.chunk.emit(rrr(opcode, dst, r1, r2));
                    }
                    BinOpKind::AndAnd | BinOpKind::OrOr => unreachable!(),
                    _ => {
                        self.chunk.emit(rrr(Opcode::Add, dst, r1, r2));
                    } // fallback
                }
                // Sums, differences and products are checked; a shift keeps
                // the low bits of its type.
                if !is_float
                    && !is_str
                    && let Some(operand) = width_operand
                {
                    let key = (operand.span.start, operand.span.end);
                    let checked = match op {
                        BinOpKind::Add => Some(OverflowOp::Add),
                        BinOpKind::Sub => Some(OverflowOp::Sub),
                        BinOpKind::Mul => Some(OverflowOp::Mul),
                        _ => None,
                    };
                    if let Some(checked) = checked {
                        return self.emit_overflow_checked(checked, r1, r2, dst, key, expr.span);
                    }
                    if matches!(op, BinOpKind::Shl) {
                        return self.wrap_narrow_integer(dst, key);
                    }
                }
                dst
            }

            ExprKind::Assign { target, value } => {
                self.mark_consumed_expr(value);
                if let ExpressionControl::NamedAssignment { name, .. } = expression_control(expr) {
                    let src = self.compile_expr(value);
                    if let Some(addr) = self.foreign_global_lvalue(target.span) {
                        self.store_lvalue(&addr, src);
                        return src;
                    }
                    self.drop_local_now(name);
                    let dst = self.reg_of(name);
                    if let Some(ty) =
                        self.local_types.get(name).cloned().filter(is_multi_slot_value)
                    {
                        let slots = crate::runtime_layout::runtime_value_layout(&ty)
                            .slot_count()
                            .unwrap_or(0);
                        self.emit_block_copy(dst, src, slots);
                    } else if dst != src {
                        self.chunk.emit(rrr(Opcode::Mov, dst, src, 0));
                    }
                    self.reactivate_drop_local(name);
                    self.transfer_expression_temporary(src);
                    return dst;
                }
                let address = self.compute_lvalue_addr(target);
                let source = self.compile_expr(value);
                // Replacing an owned field destroys the value it held (the
                // semantic pass rejects assigning a field that was moved out,
                // so the old value is always initialized here).
                let replaced = self.replaced_field_drop(target).map(|action| {
                    let mut old = self.load_lvalue(&address);
                    // A constant index of a register-held fixed array names
                    // the element's own register, which the store rewrites.
                    if matches!(address, LvalueAddr::IndexFixed { literal: Some(_), .. }) {
                        let copy = self.alloc_reg();
                        self.chunk.emit(rrr(Opcode::Mov, copy, old, 0));
                        old = copy;
                    }
                    (old, action)
                });
                // A field moved out on some path (D-038 item 9) holds no
                // value: its moved bit skips the old value's destruction,
                // and the store makes the field owned again.
                // Fields moved out of the old value (`p.a.b` before `p.a =
                // ...`) are skipped: only the remaining ones are destroyed.
                let moved = self.moved_field_bits(target);
                // An element moved out (D-048) holds no old value to destroy.
                let moved_element = self.moved_element_bit(target);
                self.store_lvalue(&address, source);
                // The place owns the new value before the old one's `free`
                // hook runs, which may panic.
                self.transfer_expression_temporary(source);
                if let Some((old, action)) = replaced {
                    let element_skip = moved_element.map(|(guard, bit)| {
                        let probe = self.alloc_reg();
                        self.chunk.emit(rrr(Opcode::And, probe, guard, bit));
                        self.chunk.emit(ri16(Opcode::Jnz, probe, 0))
                    });
                    let skip = moved.as_ref().and_then(|moved| moved.own).map(|own| {
                        let probe = self.alloc_reg();
                        let guard = moved.as_ref().map_or(0, |moved| moved.guard);
                        self.chunk.emit(rrr(Opcode::And, probe, guard, own));
                        self.chunk.emit(ri16(Opcode::Jnz, probe, 0))
                    });
                    match (&moved, action) {
                        (Some(moved), DropAction::Structural(fields)) => {
                            self.emit_masked_structural_drop(old, &fields, &moved.path, &moved.bits, moved.guard);
                        }
                        (_, action) => self.emit_drop_action(old, action),
                    }
                    if let Some(skip) = skip {
                        self.chunk.patch_jump(skip, self.chunk.len() as u16);
                    }
                    if let Some(skip) = element_skip {
                        self.chunk.patch_jump(skip, self.chunk.len() as u16);
                    }
                }
                if let Some((guard, bit)) = moved_element {
                    self.chunk.emit(rrr(Opcode::Or, guard, guard, bit));
                    self.chunk.emit(rrr(Opcode::Xor, guard, guard, bit));
                }
                if let Some(moved) = moved {
                    self.chunk.emit(rrr(Opcode::Or, moved.guard, moved.guard, moved.mask));
                    self.chunk.emit(rrr(Opcode::Xor, moved.guard, moved.guard, moved.mask));
                }
                source
            }
            ExprKind::StructInit { name, fields } => {
                let resolved = self.resolve_type(&TypeKind::Named {
                    name: name.clone(),
                    type_args: Vec::new(),
                });
                let TypeKind::Named {
                    name: resolved_name,
                    ..
                } = resolved
                else {
                    self.codegen_error.get_or_insert_with(|| {
                        format!("struct initializer `{name}` has no resolved nominal declaration")
                    });
                    return self.alloc_reg();
                };
                let name = &resolved_name;
                // Get field order from struct_defs
                let field_order: Vec<String> = if let Some(defs) = self.struct_defs.get(name) {
                    defs.iter().map(|(fn_, _)| fn_.clone()).collect()
                } else {
                    fields.iter().map(|(fn_, _)| fn_.clone()).collect()
                };
                // A generic struct's layout follows its instantiation.
                let instance_args = match self.type_of_expr(expr).map(|ty| self.resolve_type(&ty)) {
                    Some(TypeKind::Named { type_args, .. }) => type_args,
                    _ => Vec::new(),
                };
                let instance_offsets = self.struct_offsets_for(name, &instance_args);
                let struct_size = self
                    .struct_size_for(name, &instance_args)
                    .unwrap_or_else(|| field_order.len() * 8);
                let struct_size = u16::try_from(struct_size).unwrap_or_else(|_| {
                    self.codegen_error.get_or_insert_with(|| {
                        format!(
                            "struct `{name}` is larger than the QZI allocation limit of {} bytes",
                            u16::MAX
                        )
                    });
                    0
                });
                let initialized = field_order
                    .iter()
                    .filter_map(|field_name| {
                        fields
                            .iter()
                            .find(|(name, _)| name == field_name)
                            .map(|(_, value)| (field_name.clone(), value))
                    })
                    .map(|(name, value)| {
                        self.mark_consumed_expr(value);
                        let reg = self.compile_value(value);
                        let slots = self.known_value_slot_count(value).unwrap_or(1);
                        (name, reg, slots)
                    })
                    .collect::<Vec<_>>();
                let dst = self.alloc_reg();
                self.chunk.emit(ri16(Opcode::New, dst, struct_size));

                // Compile and store each field in declaration order using computed offsets
                for (field_name, val, slots) in initialized {
                    self.transfer_expression_temporary(val);
                    let instance_offset = instance_offsets
                        .iter()
                        .find(|(field, _)| *field == field_name)
                        .and_then(|(_, offset)| u16::try_from(*offset).ok());
                    if slots > 1 && !self.repr_c_structs.contains(name) {
                        let off = instance_offset.unwrap_or_else(|| self.field_offset_by_name(name, &field_name));
                        for slot in 0..slots {
                            self.chunk.emit(field_store(val + slot as u8, dst, off + 8 * slot as u16));
                        }
                        continue;
                    }
                    {
                        if let Some(layout) = self.bit_field_layout_by_name(name, &field_name) {
                            self.emit_bit_field_store(dst, val, layout);
                        } else {
                            let off = instance_offset
                                .unwrap_or_else(|| self.field_offset_by_name(name, &field_name));
                            let (width, _, float32) =
                                self.ffi_field_access_by_name(name, &field_name);
                            self.chunk
                                .emit(field_store_typed(val, dst, off, width, float32));
                        }
                    }
                }
                dst
            }

            ExprKind::CompoundAssign { target, op, value } => {
                let is_float = self.is_float_span((target.span.start, target.span.end));
                let is_unsigned = self.is_unsigned_span((target.span.start, target.span.end));
                let address = self.compute_lvalue_addr(target);
                let old = self.load_lvalue(&address);
                let old = self.snapshot_slots(old, 1);
                let rhs = self.compile_expr(value);
                let result = self.alloc_reg();
                let target_key = (target.span.start, target.span.end);
                if !is_float && matches!(op, CompoundAssignOp::Div | CompoundAssignOp::Mod) {
                    self.emit_signed_division_guard(
                        old,
                        rhs,
                        target_key,
                        expr.span,
                        matches!(op, CompoundAssignOp::Mod),
                    );
                }
                self.emit_compound_arithmetic(
                    op,
                    is_float,
                    is_unsigned,
                    result,
                    old,
                    rhs,
                    expr.span,
                );
                let checked = match op {
                    CompoundAssignOp::Add => Some(OverflowOp::Add),
                    CompoundAssignOp::Sub => Some(OverflowOp::Sub),
                    CompoundAssignOp::Mul => Some(OverflowOp::Mul),
                    _ => None,
                };
                let result = match checked {
                    Some(checked) if !is_float => self.emit_overflow_checked(
                        checked, old, rhs, result, target_key, expr.span,
                    ),
                    _ => result,
                };
                self.store_lvalue(&address, result);
                result
            }

            ExprKind::IncDec {
                expr: inner,
                op,
                prefix,
            } => {
                let is_float = self.is_float_span((inner.span.start, inner.span.end));
                if !is_float
                    && let ExprKind::Ident(name) = &inner.node
                    && self.foreign_global_for_span(inner.span).is_none()
                {
                    let register = self.reg_of(name);
                    let opcode = match op {
                        IncDecOp::Inc => Opcode::Inc,
                        IncDecOp::Dec => Opcode::Dec,
                    };
                    let previous = self.alloc_reg();
                    self.chunk.emit(rrr(Opcode::Mov, previous, register, 0));
                    let result = if *prefix { register } else { previous };
                    self.chunk.emit(rrr(opcode, register, register, 0));
                    let one = self.emit_u64_constant(1);
                    let checked = match op {
                        IncDecOp::Inc => OverflowOp::Add,
                        IncDecOp::Dec => OverflowOp::Sub,
                    };
                    self.emit_overflow_checked(
                        checked,
                        previous,
                        one,
                        register,
                        (inner.span.start, inner.span.end),
                        expr.span,
                    );
                    return result;
                }
                let address = self.compute_lvalue_addr(inner);
                let old = self.load_lvalue(&address);
                // A local postfix result must survive storing the new value.
                let old = self.snapshot_slots(old, 1);
                let one = if is_float {
                    self.emit_const_value(ConstValue::Float(1.0))
                } else {
                    self.emit_u64_constant(1)
                };
                let opcode = match op {
                    IncDecOp::Inc => Opcode::Add,
                    IncDecOp::Dec => Opcode::Sub,
                };
                let result = self.alloc_reg();
                let arithmetic = if is_float { rrr_f } else { rrr };
                self.chunk.emit(arithmetic(opcode, result, old, one));
                let result = if is_float {
                    result
                } else {
                    let checked = match op {
                        IncDecOp::Inc => OverflowOp::Add,
                        IncDecOp::Dec => OverflowOp::Sub,
                    };
                    self.emit_overflow_checked(
                        checked,
                        old,
                        one,
                        result,
                        (inner.span.start, inner.span.end),
                        expr.span,
                    )
                };
                self.store_lvalue(&address, result);
                if *prefix { result } else { old }
            }

            ExprKind::Call {
                callee,
                type_args,
                args,
                named_args,
                ..
            } => {
                let dst = self.alloc_reg();
                if let ExprKind::Ident(name) = &callee.node {
                    // Use the sema-resolved name when available (handles namespacing).
                    let resolved_call = self.resolved_fn_for_span(expr.span);
                    let call_name = resolved_call.as_ref().unwrap_or(name);
                    // Merge positional + named args into correct param order if needed.
                    let merged_owned: Vec<Expr>;
                    let args: &[Expr] = if named_args.is_empty() {
                        args
                    } else {
                        merged_owned = match self.merge_named_args(expr.span, args, named_args) {
                            Ok(arguments) => arguments,
                            Err(error) => {
                                self.codegen_error.get_or_insert(error);
                                return dst;
                            }
                        };
                        &merged_owned
                    };
                    if self.emit_c_variadic_call(call_name, args, dst) {
                        return dst;
                    }
                    if args.is_empty()
                        && let Some(resolved) = resolved_call.as_deref()
                        && let Some(value) = self.layout_intrinsic_call_value(resolved, type_args)
                    {
                        self.emit_usize_constant(dst, value);
                        return dst;
                    }
                    // Calls resolved to the prelude-selected runtime panic receive
                    // file/line constants from the call site span. Ordinary
                    // functions spelled `panic` use normal dispatch.
                    if self.is_runtime_panic(call_name) {
                        // A literal message is a format template (D-020): its
                        // placeholders and explicit arguments are formatted
                        // here, like `println`, and the handler receives the
                        // text. Other messages are passed through unchanged.
                        let literal_message = args.first().is_some_and(|first| {
                            matches!(first.node, ExprKind::Literal(Literal::String(_)))
                        }) && self.fn_index.contains_key("fmt.format");
                        let message = if literal_message {
                            let owner = self.compile_variadic_call("fmt.format", args);
                            self.injected_format_view(expr.span, owner)
                        } else if let Some(first) = args.first() {
                            self.compile_value(first)
                        } else {
                            let r = self.alloc_reg();
                            self.chunk.emit(ri16(Opcode::MovI, r, 0));
                            r
                        };
                        let mut call_regs: Vec<u8> = vec![message];
                        // Inject file path string constant.
                        let file_path = source_file_for_span(expr.span, self.source_files);
                        let file_reg = self.emit_str_constant(file_path);
                        call_regs.push(file_reg);
                        // Inject line number as integer constant (relative to source file).
                        let line = self
                            .source_files
                            .iter()
                            .find(|sf| sf.contains(expr.span))
                            .map(|sf| sf.line_col(expr.span).0 as i64)
                            .unwrap_or(expr.span.line as i64);
                        let line_idx = self.chunk.add_constant(ConstPoolEntry::Int(line));
                        let line_reg = self.alloc_reg();
                        self.chunk.emit(ri16(Opcode::MovConst, line_reg, line_idx));
                        call_regs.push(line_reg);
                        // The arguments are already part of a formatted message;
                        // a non-literal message keeps its extra values.
                        let extra: Vec<u8> = if literal_message || args.len() < 2 {
                            Vec::new()
                        } else {
                            self.compile_consumed_arguments(&args[1..])
                        };
                        let (r_ptr, r_len) = self.pack_variadic_block_with(&extra, self.str_slots());
                        call_regs.push(r_ptr);
                        call_regs.push(r_len);
                        self.emit_call_by_name(call_name, &call_regs, dst);
                        return dst;
                    }
                    // Monomorphized generic function: resolve to mangled name,
                    // using the analyzer's inferred arguments when none are written.
                    let inferred_type_args;
                    let type_args = if type_args.is_empty() {
                        inferred_type_args = self.inferred_type_args_for_span(expr.span);
                        &inferred_type_args
                    } else {
                        type_args
                    };
                    if !type_args.is_empty() {
                        let Some(mono_name) =
                            self.require_monomorphized_name(call_name, type_args)
                        else {
                            return dst;
                        };
                        // A generic variadic packs its tail like any other
                        // (2026-12-08: `g(1, 2, 3)` passed the values as
                        // the slice's pointer and length).
                        if self.variadic_info_for(&mono_name).is_some() {
                            return self.compile_variadic_call(&mono_name, args);
                        }
                        let arg_regs: Vec<u8> = self.compile_consumed_arguments(args);
                        let result_dst = self.alloc_result_block(&mono_name);
                        self.emit_source_call_by_name(&mono_name, &arg_regs, args, result_dst);
                        return result_dst;
                    }
                    if call_name == "fmt.format" {
                        return self.compile_variadic_call(call_name, args);
                    }
                    // A local `fn` value shadows a function of the same name
                    // (2026-12-08: `f()` of the parameter `f` in the prelude's
                    // qoroutine trampoline called a user's variadic `f`).
                    let local_callee = self.regs.contains_key(call_name.as_str());
                    // A `...: Display` call passes its template, its fixed
                    // arguments and the text of each value (D-024).
                    if !local_callee && self.is_display_variadic(call_name.as_str()) && !args.is_empty() {
                        return self.compile_variadic_call(call_name, args);
                    }
                    if !local_callee && self.variadic_info_for(call_name.as_str()).is_some() {
                        return self.compile_variadic_call(call_name, args);
                    } else if !self.fn_index.contains_key(call_name)
                        && !self.regs.contains_key(call_name)
                        && let Some(tag) = self.enum_ctor_tag(call_name, self.type_of_expr(expr))
                    {
                        // Enum variant constructor: allocate heap struct, store discriminant + payloads.
                        let payload_regs: Vec<u8> = self.compile_consumed_arguments(args);
                        // Payloads are stored inline: a multi-slot payload
                        // takes consecutive words.
                        let payload_slots: Vec<usize> = args
                            .iter()
                            .map(|a| self.known_value_slot_count(a).unwrap_or(1).max(1))
                            .collect();
                        let ptr = self.alloc_reg();
                        self.chunk.emit(ri16(
                            Opcode::New,
                            ptr,
                            enum_variant_alloc_size(payload_slots.iter().sum()),
                        ));
                        let tag_reg = self.alloc_reg();
                        let encoded_tag = self.qzi_u16(tag, "enum variant tag");
                        self.chunk.emit(ri16(Opcode::MovI, tag_reg, encoded_tag));
                        self.chunk
                            .emit(rrr(Opcode::FieldStore, tag_reg, ptr, ENUM_DISCRIM_OFFSET));
                        let mut offset = ENUM_PAYLOAD_OFFSET;
                        for (&payload, &slots) in payload_regs.iter().zip(&payload_slots) {
                            for slot in 0..slots {
                                self.chunk.emit(field_store(
                                    payload + slot as u8,
                                    ptr,
                                    offset + 8 * slot as u16,
                                ));
                            }
                            offset += 8 * slots as u16;
                            self.transfer_expression_temporary(payload);
                        }
                        if dst != ptr {
                            self.chunk.emit(rrr(Opcode::Mov, dst, ptr, 0));
                        }
                        return dst;
                    } else if self.regs.contains_key(call_name.as_str()) {
                        // Local variable — fn pointer or closure env pointer.
                        // Its declared type, not the call's annotation.
                        let callee_type = self
                            .local_types
                            .get(call_name.as_str())
                            .cloned()
                            .filter(|ty| matches!(self.resolve_type(ty), TypeKind::Fn { .. } | TypeKind::CFn { .. }))
                            .or_else(|| self.type_of_expr(callee));
                        let fn_reg = self.compile_value(callee);
                        let arg_regs: Vec<u8> = self.compile_consumed_arguments(args);
                        if let Some(signature) = callee_type
                            .as_ref()
                            .and_then(|ty| self.c_callback_signature(ty))
                        {
                            self.emit_c_indirect_call(dst, fn_reg, &arg_regs, signature);
                        } else {
                            let result = self.emit_indirect_call(dst, fn_reg, &arg_regs, callee_type.as_ref());
                            self.cleanup_temporary_fn_callee(callee, fn_reg);
                            if result != dst {
                                return result;
                            }
                        }
                    } else {
                        let arg_regs: Vec<u8> = self.compile_consumed_arguments(args);
                        let result_dst = self.alloc_result_block(call_name);
                        self.emit_source_call_by_name(call_name, &arg_regs, args, result_dst);
                        return result_dst;
                    }
                } else {
                    // Indirect call: callee is an expression (variable, closure, etc.)
                    let callee_type = self.type_of_expr(callee);
                    // A temporary callee is destroyed after the call, so a
                    // `match`/`if` arm yielding an outer owner moves it
                    // (`(if c { f } else { g })()`): its drop flag clears.
                    if !self.expr_has_retained_storage(callee) {
                        self.mark_consumed_expr(callee);
                    }
                    let fn_reg = self.compile_value(callee);
                    let arg_regs: Vec<u8> = self.compile_consumed_arguments(args);
                    if let Some(signature) = callee_type
                        .as_ref()
                        .and_then(|ty| self.c_callback_signature(ty))
                    {
                        self.emit_c_indirect_call(dst, fn_reg, &arg_regs, signature);
                    } else {
                        let result = self.emit_indirect_call(dst, fn_reg, &arg_regs, callee_type.as_ref());
                        self.cleanup_temporary_fn_callee(callee, fn_reg);
                        if result != dst {
                            return result;
                        }
                    }
                }
                dst
            }

            ExprKind::MethodCall {
                object,
                method,
                type_args,
                args,
                named_args,
            } => {
                // Merge positional + named args if needed.
                let merged_owned: Vec<Expr>;
                let args: &[Expr] = if named_args.is_empty() {
                    args
                } else {
                    merged_owned = match self.merge_named_args(expr.span, args, named_args) {
                        Ok(arguments) => arguments,
                        Err(error) => {
                            self.codegen_error.get_or_insert(error);
                            return self.alloc_reg();
                        }
                    };
                    &merged_owned
                };
                // D-043 stage B2: `a[i:j]` of a local fixed array or a `[T]`
                // slice calls the prelude `__slice_copy[T]` with the slice.
                if method == "__view"
                    && let Some(dst) = self.compile_fixed_or_slice_view(object, args)
                {
                    return dst;
                }
                if method == "view"
                    && let Some(dst) = self.compile_fixed_or_slice_window(object, args, expr.span)
                {
                    return dst;
                }
                // Sema also resolves a namespaced file's own module calls
                // (`thread.thread_spawn()` inside `std.thread`). Such a module
                // is not imported into itself, so retain the resolved target as
                // authoritative instead of trying to compile `thread` as a
                // local value register.
                let resolved_module_call = self.resolved_fn_for_span(expr.span);
                let module_base = self.module_import_base(object).or_else(|| {
                    // Only a bare module name qualifies: `Color.Red.name()`
                    // calls `Color.name` on the unit variant `Color.Red`.
                    let (base, path) = extract_field_chain(object)?;
                    let expected = format!("{}.{}", base, method);
                    (path.is_empty() && resolved_module_call.as_deref() == Some(expected.as_str()))
                        .then_some(base)
                });
                if let Some(module_base) = module_base {
                    let dst = self.alloc_reg();
                    // Use sema-resolved name when available; otherwise form the target from
                    // the module chain. The resolved name already accounts for namespacing.
                    let is_resolved = resolved_module_call.is_some();
                    let mut call_target = resolved_module_call
                        .unwrap_or_else(|| format!("{}.{}", module_base, method));
                    if self.emit_c_variadic_call(&call_target, args, dst) {
                        return dst;
                    }
                    if args.is_empty()
                        && is_resolved
                        && let Some(value) = self.layout_intrinsic_call_value(&call_target, type_args)
                    {
                        self.emit_usize_constant(dst, value);
                        return dst;
                    }

                    // Monomorphized generic function: resolve to mangled name,
                    // using the analyzer's arguments when it recorded them: none
                    // are written, or only a generic type's function's own are
                    // (`util.Bag.first[U](..)` also infers the impl's).
                    let inferred_type_args = self.inferred_type_args_for_span(expr.span);
                    let type_args = if inferred_type_args.is_empty() {
                        type_args
                    } else {
                        &inferred_type_args
                    };
                    if !type_args.is_empty() {
                        let Some(mono_name) =
                            self.require_monomorphized_name(&call_target, type_args)
                        else {
                            return dst;
                        };
                        call_target = mono_name;
                    }
                    if call_target == "fmt.format" {
                        return self.compile_variadic_call(&call_target, args);
                    }
                    let is_fmt_fn = self.is_display_variadic(call_target.as_str());
                    let is_variadic_intrinsic =
                        self.variadic_intrinsic_fns.contains(call_target.as_str());
                    if is_fmt_fn && !args.is_empty() {
                        return self.compile_variadic_call(&call_target, args);
                    }
                    if is_variadic_intrinsic && !args.is_empty() {
                        if let Some(expanded) = crate::parser::format::expand_format_call_args(args)
                        {
                            // Without arguments nothing formats at run time: the
                            // template's `{{`/`}}` escapes are resolved here.
                            let template = if expanded.args.is_empty() {
                                expanded.clean_template.replace("{{", "{").replace("}}", "}")
                            } else {
                                expanded.clean_template
                            };
                            let template_reg = self.emit_str_constant(template);

                            // A variadic intrinsic receives the views themselves and
                            // may return one of them, so its digits stay static.
                            self.begin_format_scratch(false);
                            let mut coerced = vec![template_reg];
                            coerced.extend(
                                self.compile_format_arguments(&expanded.args, &expanded.specs),
                            );
                            self.emit_call_by_name(&call_target, &coerced, dst);
                            self.end_format_scratch();
                            return dst;
                        }
                    }
                    if self.variadic_info_for(call_target.as_str()).is_some() {
                        return self.compile_variadic_call(&call_target, args);
                    }
                    // Fallthrough: plain call (format expansion not applicable or no template match).
                    {
                        let arg_regs: Vec<u8> = self.compile_consumed_arguments(args);
                        let result_dst = self.alloc_result_block(&call_target);
                        self.emit_source_call_by_name(&call_target, &arg_regs, args, result_dst);
                        return result_dst;
                    }
                }

                // Enum namespace call: `Option.Some(42)`, `Result.Ok(v)`, `Shape.Circle(r)`, etc.
                // Object is an enum name used as a namespace, method is a variant constructor.
                if let ExprKind::Ident(type_name) = &object.node {
                    let is_enum_ns = self.enum_defs.contains_key(type_name.as_str())
                        && !self.regs.contains_key(type_name.as_str());
                    if is_enum_ns
                        && let Some(variants) = self.enum_defs.get(type_name.as_str())
                        && let Some(&tag) = variants.get(method.as_str())
                    {
                        let payload_regs: Vec<u8> = self.compile_consumed_arguments(args);
                        // Payloads are stored inline: a multi-slot payload
                        // takes consecutive words.
                        let payload_slots: Vec<usize> = args
                            .iter()
                            .map(|a| self.known_value_slot_count(a).unwrap_or(1).max(1))
                            .collect();
                        let ptr = self.alloc_reg();
                        self.chunk.emit(ri16(
                            Opcode::New,
                            ptr,
                            enum_variant_alloc_size(payload_slots.iter().sum()),
                        ));
                        let tag_reg = self.alloc_reg();
                        let encoded_tag = self.qzi_u16(tag, "enum variant tag");
                        self.chunk.emit(ri16(Opcode::MovI, tag_reg, encoded_tag));
                        self.chunk
                            .emit(rrr(Opcode::FieldStore, tag_reg, ptr, ENUM_DISCRIM_OFFSET));
                        let mut offset = ENUM_PAYLOAD_OFFSET;
                        for (&payload, &slots) in payload_regs.iter().zip(&payload_slots) {
                            for slot in 0..slots {
                                self.chunk.emit(field_store(
                                    payload + slot as u8,
                                    ptr,
                                    offset + 8 * slot as u16,
                                ));
                            }
                            offset += 8 * slots as u16;
                            self.transfer_expression_temporary(payload);
                        }
                        let dst = self.alloc_reg();
                        if dst != ptr {
                            self.chunk.emit(rrr(Opcode::Mov, dst, ptr, 0));
                        }
                        return dst;
                    }
                }

                // Static type-namespace call: `String.from(...)`, `Box.new(...)`, etc.
                // Object is a known struct name used as a namespace, not a value instance.
                // For generic structs, the typecheck pass annotates this call expression with
                // the concrete return type (e.g. Box[i32]), so we use that to pick the
                // monomorphized version (Box.new<i32>) when available.
                if let ExprKind::Ident(source_name) = &object.node {
                    let mut canonical = self.resolve_type(&TypeKind::Named {
                        name: source_name.clone(),
                        type_args: vec![],
                    });
                    // `T = &Q[i64]` stands in for its referent (plan C20ie).
                    while self.type_subst.contains_key(source_name)
                        && let TypeKind::Ref { inner } | TypeKind::MutRef { inner } = &canonical
                    {
                        canonical = self.resolve_type(&inner.node);
                    }
                    // A type parameter substituted by a primitive (`T` = `u32`)
                    // names that primitive's impl (`u32.from_ini_text`).
                    let primitive_name = (!matches!(canonical, TypeKind::Named { .. })
                        && self.type_subst.contains_key(source_name))
                    .then(|| type_kind_base_name(&canonical));
                    let type_name = match (&canonical, &primitive_name) {
                        (TypeKind::Named { name, .. }, _) => name,
                        (_, Some(primitive)) => primitive,
                        _ => source_name,
                    };
                    let is_type_ns = (self.struct_defs.contains_key(type_name.as_str())
                        || self.enum_defs.contains_key(type_name.as_str())
                        || primitive_name.is_some())
                        && !(self.bound_names.contains(source_name)
                            && !self.type_subst.contains_key(source_name))
                        && !self.regs.contains_key(source_name.as_str());
                    if is_type_ns {
                        let base_mangled = format!("{}.{}", type_name, method);
                        let expr_key = (expr.span.start, expr.span.end);
                        // Inside a specialization the annotated arguments name its
                        // type variables (`Wrap.with` in `Wrap.new<R>`): substitute them.
                        let type_kinds: Vec<TypeKind> = match self.type_map.get(&expr_key) {
                            Some(TypeKind::Named { type_args, .. }) => {
                                type_args.iter().map(|t| self.resolve_type(&t.node)).collect()
                            }
                            _ => vec![],
                        };
                        // `T.make()` of a type parameter bound to `Q[i64]` calls
                        // that instance's method, whatever it returns (plan
                        // C20hh).
                        let type_kinds = match &canonical {
                            TypeKind::Named { type_args, .. }
                                if !type_args.is_empty() && self.type_subst.contains_key(source_name) =>
                            {
                                type_args.iter().map(|argument| self.resolve_type(&argument.node)).collect()
                            }
                            _ => type_kinds,
                        };
                        let call_target = if !type_kinds.is_empty() {
                            let mono = crate::semantic::typecheck::mangle_monomorphized(
                                &base_mangled,
                                &type_kinds,
                            );
                            if self.fn_index.contains_key(&mono) {
                                mono
                            } else {
                                base_mangled.clone()
                            }
                        } else {
                            base_mangled.clone()
                        };
                        // A generic function of the type names its specialization
                        // through the arguments analysis inferred for this
                        // call. They come first: `Q.mg<String>` named by the
                        // result `Q[String]` may be another instance of `mg[C]`
                        // (plan C20hw).
                        let inferred: Vec<TypeKind> = self
                            .inferred_type_args_for_span(expr.span)
                            .iter()
                            .map(|argument| self.resolve_type(&argument.node))
                            .collect();
                        let mono = crate::semantic::typecheck::mangle_monomorphized(&base_mangled, &inferred);
                        let call_target = if !inferred.is_empty() && self.fn_index.contains_key(&mono) {
                            mono
                        } else {
                            call_target
                        };
                        if self.fn_index.contains_key(&call_target) {
                            // Variadic associated functions (and `Type.method(&value, ...)`)
                            // pack their tail like free functions.
                            if self.variadic_info_for(&call_target).is_some() {
                                return self.compile_variadic_call(&call_target, args);
                            }
                            let arg_regs: Vec<u8> = self.compile_consumed_arguments(args);
                            let result_dst = self.alloc_result_block(&call_target);
                            self.emit_source_call_by_name(&call_target, &arg_regs, args, result_dst);
                            return result_dst;
                        }
                    }
                }

                // A bounded generic receiver (`x: T` with `T: Trait`) has no
                // span-resolved target; inside a monomorphized body the
                // substituted receiver type names the concrete impl method.
                let consuming_receiver_prepared = self
                    .resolved_fn_for_span(expr.span)
                    .or_else(|| self.substituted_receiver_method(object, method))
                    .is_some_and(|target| self.has_consuming_receiver(&target));
                if consuming_receiver_prepared {
                    self.mark_consumed_expr(object);
                } else {
                    self.note_lent_arms(object, &[]);
                }
                let (obj, receiver_place) = self.compile_receiver_object(object);
                let key = (object.span.start, object.span.end);

                // A declared contiguous-element container has one destruction
                // path: direct `free()` and compiler-inserted cleanup both run
                // the generated element loop before the source release hook.
                if method == "free"
                    && args.is_empty()
                    && let Some(receiver_ty) = self.type_of_expr(object)
                    && let Some(action) = self.drop_action_for_type(&receiver_ty)
                    && matches!(
                        &action,
                        DropAction::ContiguousElements { .. }
                            | DropAction::UnsupportedContiguousElement { .. }
                            | DropAction::UnsupportedContiguousRelease { .. }
                    )
                {
                    self.mark_consumed_value(object, obj);
                    self.emit_drop_action(obj, action);
                    return self.alloc_reg();
                }

                // Semantic analysis records the exact target for imported and
                // otherwise disambiguated inherent methods. Prefer that target
                // before reconstructing it from the receiver annotation: calls
                // chained through generic helpers such as `Result.unwrap()` can
                // lose enough surface type information for reconstruction.
                if let Some(resolved_target) = self.resolved_fn_for_span(expr.span) {
                    let consuming_receiver = self.has_consuming_receiver(&resolved_target);
                    let receiver = self.prepare_method_receiver_at(
                        obj,
                        self.type_of_expr(object),
                        &resolved_target,
                        receiver_place,
                    );
                    let call_target = match self.receiver_referent_type(object) {
                        // Analysis already named a generic method's specialization.
                        _ if resolved_target.contains('<')
                            && self.fn_index.contains_key(&resolved_target) =>
                        {
                            resolved_target
                        }
                        // Inside a generic body that name uses the caller's
                        // parameters: specialize its arguments for this copy.
                        _ if let Some((template, _)) = resolved_target.split_once('<') => {
                            let type_args = self.inferred_type_args_for_span(expr.span);
                            if type_args.is_empty() {
                                resolved_target
                            } else {
                                let Some(target) =
                                    self.require_monomorphized_name(template, &type_args)
                                else {
                                    return self.alloc_reg();
                                };
                                target
                            }
                        }
                        Some(TypeKind::Named { type_args, .. }) if !type_args.is_empty() => {
                            let Some(target) =
                                self.require_monomorphized_name(&resolved_target, &type_args)
                            else {
                                return self.alloc_reg();
                            };
                            target
                        }
                        _ => resolved_target,
                    };
                    if self.fn_index.contains_key(&call_target) {
                        if self.is_display_variadic(&call_target) && !args.is_empty() {
                            return self.compile_display_method_call(&call_target, receiver, args);
                        }
                        let arg_regs = self.compile_method_arguments(&call_target, args);
                        let result_dst = self.alloc_result_block(&call_target);
                        if consuming_receiver {
                            self.transfer_expression_temporary(receiver);
                        }
                        let mut all_args = vec![receiver];
                        all_args.extend_from_slice(&arg_regs);
                        self.emit_call_by_name(&call_target, &all_args, result_dst);
                        return result_dst;
                    }
                }

                // Resolve the receiver type through monomorphization substitution,
                // so generic param `T` resolves to the concrete type (e.g., Int32).
                let receiver_ty = self.receiver_value_type(object);

                // Static dispatch: library impls for named and primitive types take
                // priority over builtins. This lets the prelude define most primitive
                // ergonomics in Quazi rather than growing compiler-only method lists.
                if let Some(receiver_ty) = receiver_ty {
                    let prefer_primitive_builtin = !matches!(receiver_ty, TypeKind::Named { .. })
                        && resolve_primitive_method(method, args, Some(&receiver_ty)).is_some();
                    let type_name = type_kind_base_name(&receiver_ty);
                    // The base name sees through references; so do its type
                    // arguments (`&&Q[i32]` calls `Q.show<i32>`).
                    let receiver_type_args = match self.receiver_referent_type(object) {
                        Some(TypeKind::Named { type_args, .. }) => type_args,
                        _ => Vec::new(),
                    };
                    // @format instance methods: pre-format args, call method with single string.
                    {
                        let mangled_check = format!("{}.{}", type_name, method);
                        if self.is_display_variadic(&mangled_check)
                            && !args.is_empty()
                            && crate::parser::format::expand_format_call_args(args).is_some()
                        {
                            let receiver = self.prepare_method_receiver_at(
                                obj,
                                self.type_of_expr(object),
                                &mangled_check,
                                receiver_place,
                            );
                            return self.compile_display_method_call(&mangled_check, receiver, args);
                        }
                    }

                    let base_mangled = format!("{}.{}", type_name, method);
                    let mangled = if receiver_type_args.is_empty() {
                        Some(base_mangled.clone())
                    } else {
                        self.require_monomorphized_name(&base_mangled, &receiver_type_args)
                    };
                    let lookup = if prefer_primitive_builtin {
                        None
                    } else if let Some(mangled) = mangled
                        && self.fn_index.contains_key(&mangled)
                    {
                        Some(mangled)
                    } else if receiver_type_args.is_empty()
                        && self.fn_index.contains_key(&base_mangled)
                    {
                        Some(base_mangled.clone())
                    } else {
                        None
                    };
                    if let Some(call_target) = lookup {
                        if self.has_consuming_receiver(&call_target) && !consuming_receiver_prepared
                        {
                            self.codegen_error.get_or_insert_with(|| "consuming method requires a resolved receiver target before argument evaluation".to_string());
                            return self.alloc_reg();
                        }
                        let receiver = self.prepare_method_receiver_at(
                            obj,
                            self.type_of_expr(object),
                            &call_target,
                            receiver_place,
                        );
                        let arg_regs = self.compile_method_arguments(&call_target, args);
                        let result_dst = self.alloc_result_block(&call_target);
                        if self.has_consuming_receiver(&call_target) {
                            self.transfer_expression_temporary(receiver);
                        }
                        let mut all_args = vec![receiver];
                        all_args.extend_from_slice(&arg_regs);
                        self.emit_call_by_name(&call_target, &all_args, result_dst);
                        return result_dst;
                    }
                }

                // Dynamic dispatch: dyn Trait receiver → vtable lookup + CallReg.
                // A `&dyn Trait` receiver is read through its reference first.
                let receiver_ty = self.type_of_span(key);
                let (dyn_ty, obj) = match receiver_ty.clone() {
                    Some(TypeKind::Ref { inner }) | Some(TypeKind::MutRef { inner })
                        if matches!(inner.node, TypeKind::Dyn { .. }) =>
                    {
                        (Some(inner.node.clone()), self.load_reference_value(obj, receiver_ty))
                    }
                    other => (other, obj),
                };
                if let Some(TypeKind::Dyn { trait_name }) = dyn_ty
                    && let Some(slots) = self.trait_method_slots.get(&trait_name)
                {
                    let slot = slots.iter().position(|m: &String| m == method);
                    let slot_idx = match slot {
                        Some(slot) => self.qzi_u8(slot, "trait method slot"),
                        None => {
                            if self.codegen_error.is_none() {
                                self.codegen_error =
                                    Some(format!("trait `{trait_name}` has no `{method}` slot"));
                            }
                            0
                        }
                    };
                    // Load vtable ptr from fat_ptr[8], then fn ptr from vtable[slot*8].
                    let vtbl_ptr = self.alloc_reg();
                    self.chunk.emit(rrr(Opcode::FieldLoad, vtbl_ptr, obj, 8));
                    let fn_ptr = self.alloc_reg();
                    self.chunk
                        .emit(rrr(Opcode::VtblLoad, fn_ptr, vtbl_ptr, slot_idx));
                    // Load concrete data ptr from fat_ptr[0].
                    let data_ptr = self.alloc_reg();
                    self.chunk.emit(rrr(Opcode::FieldLoad, data_ptr, obj, 0));
                    let mut dst = self.alloc_reg();
                    let receiver = self.dynamic_receiver(obj, data_ptr, &trait_name, method);
                    let consumes_value = receiver == data_ptr;
                    let mut all_args = vec![(receiver, 1usize)];
                    let registers = self.compile_consumed_arguments(args);
                    for (a, reg) in args.iter().zip(registers) {
                        let slots = self.known_value_slot_count(a).unwrap_or(1).max(1);
                        all_args.push((reg, slots));
                    }
                    // The method owns its by-value owned arguments, as in a
                    // direct call: the pending full-expression owner of each
                    // (a temporary, a moved local, a `Copy` shell) is
                    // committed to it, or it was destroyed twice (plan C20eb).
                    let parameter_types: Vec<TypeKind> = self
                        .trait_method_signatures
                        .get(&trait_name)
                        .and_then(|methods| methods.get(method))
                        .map(|signature| {
                            signature
                                .params
                                .iter()
                                .skip(usize::from(signature.has_explicit_receiver))
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    for (index, (a, &(reg, _))) in args.iter().zip(all_args.iter().skip(1)).enumerate() {
                        let parameter = parameter_types.get(index).cloned().or_else(|| self.type_of_expr(a));
                        if parameter.is_some_and(|ty| {
                            crate::runtime_layout::runtime_move_kind(&self.resolve_type(&ty))
                                == crate::runtime_layout::MoveKind::Owned
                        }) {
                            self.transfer_expression_temporary(reg);
                        }
                    }
                    // A multi-slot result (a fat `str`) comes back through the
                    // hidden result pointer, passed first like a direct call.
                    let result_slots = self.known_value_slot_count(expr).unwrap_or(1);
                    let result_block = (result_slots > 1).then(|| {
                        let base = self.reserve_reg_block(result_slots);
                        let pointer = self.alloc_reg();
                        self.chunk
                            .emit(mem_lea_block(base, pointer, 0, result_slots as u8));
                        self.chunk.emit(rrr(Opcode::CallArg, pointer, 0, 0));
                        base
                    });
                    for &(r, slots) in &all_args {
                        for slot in 0..slots {
                            self.chunk.emit(rrr(Opcode::CallArg, r + slot as u8, 0, 0));
                        }
                    }
                    let mut call = rrr(Opcode::CallReg, dst, fn_ptr, 0);
                    if let Some(base) = result_block {
                        call.flags = result_slots as u8;
                        dst = base;
                    }
                    self.chunk.emit(call);
                    if consumes_value {
                        // A by-value receiver took the concrete value: the
                        // trait object must not destroy it again.
                        let zero = self.alloc_reg();
                        self.chunk.emit(ri16(Opcode::MovI, zero, 0));
                        self.chunk.emit(rrr(Opcode::FieldStore, zero, obj, 16));
                    }
                    return dst;
                }

                // Built-in methods for primitive and known types.
                let resolved_receiver = self.receiver_value_type(object);
                if let Some(pm) = resolve_primitive_method(method, args, resolved_receiver.as_ref())
                {
                    // A fixed array's length is part of its type.
                    if matches!(pm, PrimitiveMethod::Len)
                        && let Some(array @ TypeKind::Array { len, .. }) = resolved_receiver.as_ref()
                    {
                        // A temporary array (`mka().len()`, `[mk(1)].len()`)
                        // is destroyed here (audit 2026-12-08: it leaked).
                        if self.is_fixed_array_temporary(object)
                            && let Some(action) = self.drop_action_for_type(array)
                        {
                            self.emit_drop_action(obj, action);
                        }
                        return self.emit_length_constant(*len);
                    }
                    let obj = self.load_reference_value(obj, self.type_of_expr(object));
                    // Slices and fat `str` views (D-030) are two slots.
                    let slots = resolved_receiver
                        .as_ref()
                        .and_then(|ty| crate::runtime_layout::runtime_value_layout(ty).slot_count())
                        .unwrap_or(1)
                        .max(1);
                    let obj = self.snapshot_slots(obj, slots);
                    match pm {
                        PrimitiveMethod::Len => {
                            if matches!(resolved_receiver.as_ref(), Some(TypeKind::Bytes)) {
                                let dst = self.alloc_reg();
                                self.chunk.emit(mem_load(obj, dst, 0));
                                return dst;
                            }
                            // Slice pointer and length travel as one captured descriptor.
                            if matches!(resolved_receiver.as_ref(), Some(TypeKind::Slice { .. })) {
                                let len_reg = obj + 1;
                                let dst = self.alloc_reg();
                                self.chunk.emit(rrr(Opcode::Mov, dst, len_reg, 0));
                                return dst;
                            }
                            // str / &str: count UTF-8 scalar values, not bytes.
                            // A fat `str` passes its length too (D-030).
                            let slots = self.str_slots();
                            let dst = self.reserve_reg_block(slots);
                            for slot in 0..slots {
                                self.chunk.emit(rrr(Opcode::Mov, dst + slot as u8, obj + slot as u8, 0));
                            }
                            let mut instruction = ri16(Opcode::Intrinsic, dst, 34);
                            instruction.flags = slots as u8;
                            self.chunk.emit(instruction);
                            return dst;
                        }
                        PrimitiveMethod::AsStr => {
                            if self.str_slots() > 1 {
                                // A fat `str` is already its own view.
                                return obj;
                            }
                            let dst = self.alloc_reg();
                            self.chunk.emit(rrr(Opcode::StrAsStr, dst, obj, 0));
                            return dst;
                        }
                        PrimitiveMethod::BytesAsPtr => {
                            let eight = self.alloc_reg();
                            self.chunk.emit(ri16(Opcode::MovI, eight, 8));
                            let dst = self.alloc_reg();
                            self.chunk.emit(rrr(Opcode::Add, dst, obj, eight));
                            return dst;
                        }
                        PrimitiveMethod::Parse => {
                            let dst = self.alloc_reg();
                            let suffix = type_args
                                .first()
                                .and_then(|ty| parse_method_suffix(&ty.node));
                            let prefix = if let Some(ty) = resolved_receiver.as_ref()
                                && self.owned_string_data_offset(ty).is_some()
                            {
                                self.checked_string_abi
                                    .as_ref()
                                    .unwrap()
                                    .declaration
                                    .name
                                    .as_str()
                            } else if resolved_receiver.as_ref().is_some_and(is_string_view_type) {
                                "str"
                            } else {
                                self.codegen_error.get_or_insert_with(||
                                    "primitive parse receiver has no checked string representation".to_string());
                                return dst;
                            };
                            if let Some(suffix) = suffix {
                                let target = format!("{prefix}.parse_{suffix}");
                                let receiver = self.prepare_method_receiver(
                                    obj,
                                    resolved_receiver.clone(),
                                    &target,
                                );
                                self.emit_call_by_name(&target, &[receiver], dst);
                            } else if self.codegen_error.is_none() {
                                self.codegen_error = Some(
                                    "unsupported parse[T]() target reached codegen".to_string(),
                                );
                            }
                            return dst;
                        }
                    }
                }
                // General vtable dispatch (fallback for dynamic/polymorphic calls).
                // Determine method slot from trait_method_slots.
                let resolved_method_slot = self.type_of_expr(object).and_then(|ty| {
                    let type_name = match &ty {
                        TypeKind::Named { name, .. } => Some(name.clone()),
                        _ => None,
                    }?;
                    // Find a trait implemented by this type that defines the method.
                    let traits = self.trait_impls.get(type_name.as_str())?;
                    for trait_name in traits {
                        if let Some(slots) = self.trait_method_slots.get(trait_name)
                            && let Some(idx) = slots.iter().position(|m| m == method)
                        {
                            return Some(idx);
                        }
                    }
                    None
                });
                let method_slot = match resolved_method_slot {
                    Some(slot) => self.qzi_u8(slot, "trait method slot"),
                    None => {
                        if self.codegen_error.is_none() {
                            let receiver = self
                                .type_of_expr(object)
                                .map(|ty| format!("{ty:?}"))
                                .unwrap_or_else(|| "unknown receiver type".to_string());
                            self.codegen_error = Some(format!(
                                "no direct or trait method resolves `{method}` for {receiver} in `{}`", self.chunk.name
                            ));
                        }
                        0
                    }
                };
                let arg_regs: Vec<u8> = self.compile_consumed_arguments(args);
                for &r in &arg_regs {
                    self.chunk.emit(rrr(Opcode::CallArg, r, 0, 0));
                }
                let vtbl = self.alloc_reg();
                let dst = self.alloc_reg();
                self.chunk
                    .emit(rrr(Opcode::VtblLoad, vtbl, obj, method_slot));
                self.chunk.emit(rrr(Opcode::CallReg, dst, vtbl, 0));
                dst
            }

            ExprKind::Field { object, name } => {
                // Module namespace field used as a function value: `bar.foo`.
                // Sema already resolved the target name; emit a fn-pointer value.
                if let Some(resolved) = self.resolved_fn_for_span(expr.span) {
                    if self.is_c_abi_function_span(expr.span)
                        && let Some(address) = self.emit_c_callback_address(&resolved)
                    {
                        return address;
                    }
                    let key = (expr.span.start, expr.span.end);
                    if self.fn_index.contains_key(resolved.as_str()) {
                        let fn_ty = self.type_map.get(&key).cloned();
                        let fwd_name = format!("__quazi_fwd_{}", resolved);
                        let fwd_chunk = self.function_value_forwarder(&fwd_name, &resolved, fn_ty.as_ref());
                        if !self
                            .output_chunks
                            .iter()
                            .any(|chunk| chunk.name == fwd_name)
                        {
                            self.output_chunks.push(fwd_chunk);
                        }
                        let env_ptr = self.alloc_reg();
                        self.chunk.emit(ri16(Opcode::New, env_ptr, 16));
                        let fn_addr_reg = self.alloc_reg();
                        let cidx = self.chunk.add_constant(ConstPoolEntry::FnAddr(fwd_name));
                        self.chunk.emit(ri16(Opcode::MovConst, fn_addr_reg, cidx));
                        self.chunk.emit(rrr(
                            Opcode::FieldStore,
                            fn_addr_reg,
                            env_ptr,
                            ENUM_DISCRIM_OFFSET,
                        ));
                        self.closure_env_regs.insert(env_ptr);
                        return env_ptr;
                    }
                }

                // Enum namespace: `Option.None`, `Result.Err(...)` zero-arg variants.
                if let ExprKind::Ident(type_name) = &object.node {
                    let is_enum_ns = self.enum_defs.contains_key(type_name.as_str())
                        && !self.regs.contains_key(type_name.as_str());
                    if is_enum_ns
                        && let Some(variants) = self.enum_defs.get(type_name.as_str())
                        && let Some(&tag) = variants.get(name.as_str())
                    {
                        let ptr = self.alloc_reg();
                        self.chunk
                            .emit(ri16(Opcode::New, ptr, enum_variant_alloc_size(0)));
                        let tag_reg = self.alloc_reg();
                        let encoded_tag = self.qzi_u16(tag, "enum variant tag");
                        self.chunk.emit(ri16(Opcode::MovI, tag_reg, encoded_tag));
                        self.chunk
                            .emit(rrr(Opcode::FieldStore, tag_reg, ptr, ENUM_DISCRIM_OFFSET));
                        let dst = self.alloc_reg();
                        if dst != ptr {
                            self.chunk.emit(rrr(Opcode::Mov, dst, ptr, 0));
                        }
                        return dst;
                    }
                }
                if matches!(
                    self.type_of_span((expr.span.start, expr.span.end)),
                    Some(TypeKind::FlexibleArray { .. })
                ) {
                    let base = self.compile_aggregate_object(object);
                    let byte_offset = self.field_offset(object, name);
                    if byte_offset == 0 {
                        return base;
                    }
                    let offset = self.emit_u64_constant(byte_offset as u64);
                    let address = self.alloc_reg();
                    self.chunk.emit(rrr(Opcode::Add, address, base, offset));
                    return address;
                }
                // An owning field of a struct temporary moves out of it; the
                // other fields and the storage are destroyed here (plan C20i).
                if self.struct_temporary_field_drop(expr).is_some()
                    && let Some(DropAction::Structural(fields)) =
                        self.type_of_expr(object).and_then(|ty| self.drop_action_for_type(&ty))
                {
                    let obj = self.compile_aggregate_object(object);
                    let byte_offset = self.field_offset(object, name);
                    let dst = self.alloc_reg();
                    self.chunk.emit(field_load(dst, obj, byte_offset));
                    let bits = structural_bit_paths(&fields);
                    let Some(index) = bits.iter().position(|path| path.as_slice() == [byte_offset]) else {
                        self.codegen_error.get_or_insert_with(|| {
                            format!("field `{name}` of a temporary has no structural cleanup entry")
                        });
                        return dst;
                    };
                    if index + 1 >= 63 {
                        self.codegen_error.get_or_insert_with(|| {
                            "a temporary has too many owned fields for a field move".to_string()
                        });
                        return dst;
                    }
                    let mask = self.emit_u64_constant(1 | (1u64 << (index + 1)));
                    self.emit_masked_structural_drop(obj, &fields, &[], &bits, mask);
                    self.transfer_expression_temporary(obj);
                    return dst;
                }
                let obj = self.compile_aggregate_object(object);
                if let Some(layout) = self.bit_field_layout(object, name) {
                    return self.emit_bit_field_load(obj, layout);
                }
                let byte_offset = self.field_offset(object, name);
                // A multi-slot field (a fixed array) is stored inline: slot
                // `k` at `offset + 8k`.
                let slots = self.known_value_slot_count(expr).unwrap_or(1);
                if slots > 1 {
                    let dst = self.reserve_reg_block(slots);
                    for slot in 0..slots {
                        self.chunk
                            .emit(field_load(dst + slot as u8, obj, byte_offset + 8 * slot as u16));
                    }
                    return dst;
                }
                let (width, signed, float32) = self.ffi_field_access(object, name);
                let dst = self.alloc_reg();
                self.chunk.emit(field_load_typed(
                    dst,
                    obj,
                    byte_offset,
                    width,
                    signed,
                    float32,
                ));
                dst
            }

            ExprKind::ArrayLit(elems) => {
                // Elements are laid out flat: a multi-slot element (a nested
                // fixed array) occupies consecutive registers.
                let element_slots = if elems.is_empty() {
                    1
                } else {
                    (self.known_value_slot_count(expr).unwrap_or(elems.len()) / elems.len()).max(1)
                };
                let base = self.reserve_reg_block(elems.len() * element_slots);
                // An owned element (a call result, a moved local) moves into
                // the array once the literal is complete: until then its
                // full-expression slot owns it, so a later element's early
                // exit (`[x, chk()?]`) destroys it (plan C20e).
                let mut owned_values = Vec::new();
                let element_mark = self.next_reg;
                for (i, elem) in elems.iter().enumerate() {
                    let owned = self
                        .type_of_expr(elem)
                        .is_some_and(|ty| self.drop_action_for_type(&ty).is_some());
                    if owned {
                        self.mark_consumed_expr(elem);
                    }
                    let val = self.compile_expr(elem);
                    if owned && let Some(place) = u8::try_from(i * element_slots).ok().and_then(|at| base.checked_add(at)) {
                        for temporary in &mut self.expression_temporaries {
                            if temporary.value_reg == Some(val) {
                                temporary.value_reg = Some(place);
                            }
                        }
                        owned_values.push(place);
                    }
                    for slot in 0..element_slots {
                        let dst = u8::try_from(i * element_slots + slot)
                            .ok()
                            .and_then(|offset| base.checked_add(offset));
                        let source = u8::try_from(slot).ok().and_then(|slot| val.checked_add(slot));
                        let (Some(dst), Some(source)) = (dst, source) else {
                            self.codegen_error.get_or_insert_with(|| {
                                format!(
                                    "array literal in `{}` exceeds the 256-register QZI limit",
                                    self.chunk.name
                                )
                            });
                            break;
                        };
                        if source != dst {
                            self.chunk.emit(rrr(Opcode::Mov, dst, source, 0));
                        }
                    }
                    self.release_part_registers(element_mark);
                }
                for val in owned_values {
                    self.transfer_expression_temporary(val);
                }
                base
            }

            ExprKind::Index { object, indices } => {
                // `r[i][j]`, `(*r)[i]`: read the referent (a nested read
                // through `r` indexed the wrong slots: plan C29).
                if let Some(address) = self.referenced_fixed_array_element(expr) {
                    return self.load_lvalue(&address);
                }
                // Named type that implements the Index trait → dispatch to Type.index.
                // Checks trait_impls registry — no accidental dispatch from any "index" method.
                if let Some(object_ty) = self.receiver_value_type(object) {
                    let type_name = type_kind_base_name(&object_ty);
                    let implements_index = self
                        .trait_impls
                        .get(type_name.as_str())
                        .map(|ts| ts.contains("Index"))
                        .unwrap_or(false);
                    if implements_index {
                        let base_target = format!("{}.index", type_name);
                        let index_target = match &object_ty {
                            TypeKind::Named { type_args, .. } if !type_args.is_empty() => {
                                let Some(target) =
                                    self.require_monomorphized_name(&base_target, type_args)
                                else {
                                    return self.alloc_reg();
                                };
                                target
                            }
                            _ => base_target,
                        };
                        if self.fn_index.contains_key(&index_target) {
                            let obj = self.compile_method_receiver(object, &index_target);
                            // `index` takes its operands as arguments: an owned
                            // one moves into it (plan C20fp).
                            let idx_regs = self.compile_consumed_arguments(indices);
                            let dst = self.alloc_result_block(&index_target);
                            let mut all_args = vec![obj];
                            all_args.extend_from_slice(&idx_regs);
                            self.emit_call_by_name(&index_target, &all_args, dst);
                            return dst;
                        }
                    }
                }
                let index = indices
                    .first()
                    .expect("index expr must have at least one index");
                let object_value_ty = self.receiver_value_type(object);
                if matches!(object_value_ty.as_ref(), Some(TypeKind::Bytes)) {
                    let bytes = self.compile_value(object);
                    let bytes = self.load_reference_value(bytes, self.type_of_expr(object));
                    let idx = self.compile_value(index);
                    let length = self.alloc_reg();
                    self.chunk.emit(mem_load(bytes, length, 0));
                    self.emit_bounds_guard(idx, length, index.span);
                    let eight = self.alloc_reg();
                    self.chunk.emit(ri16(Opcode::MovI, eight, 8));
                    let data = self.alloc_reg();
                    self.chunk.emit(rrr(Opcode::Add, data, bytes, eight));
                    let addr = self.alloc_reg();
                    self.chunk.emit(rrr(Opcode::Add, addr, data, idx));
                    let dst = self.alloc_reg();
                    self.chunk
                        .emit(mem_load_w(addr, dst, 0, MemWidth::Byte, false));
                    return dst;
                }
                if let Some(TypeKind::FlexibleArray { elem_ty }) = object_value_ty.as_ref() {
                    let base = self.compile_value(object);
                    let idx = self.compile_value(index);
                    let (width, signed, elem_size, float32) = self.c_memory_access(&elem_ty.node);
                    let address = self.emit_indexed_c_address(base, idx, elem_size);
                    return self.emit_c_load(address, width, signed, float32);
                }
                // Slice (variadic param): ptr register holds caller's stack address.
                if matches!(object_value_ty.as_ref(), Some(TypeKind::Slice { .. })) {
                    let ptr = self.compile_value(object);
                    let ptr = self.load_reference_value(ptr, self.type_of_expr(object));
                    let idx = self.compile_value(index);
                    let length = ptr + 1;
                    self.emit_bounds_guard(idx, length, index.span);
                    let slots = self.sequence_element_slots(object_value_ty.as_ref());
                    let dst = self.reserve_reg_block(slots);
                    self.emit_block_element_load(ptr, idx, slots, dst);
                    return dst;
                }
                // Fallback: raw static-array register arithmetic (single index only).
                let (array_length, element_slots) = match &object_value_ty {
                    Some(TypeKind::Array { len, elem_ty }) => {
                        let element = self.resolve_type(&elem_ty.node);
                        let slots = crate::runtime_layout::runtime_value_layout(&element)
                            .slot_count()
                            .unwrap_or(1)
                            .max(1);
                        (Some(*len), slots)
                    }
                    _ => (None, 1),
                };
                let base = self.compile_expr(object);
                // A fixed-array temporary (`mkarr()[0]`, `mkn()[i][j]`): the
                // selected element moves out (or is destroyed when discarded
                // or after the full expression) and the other ones are
                // destroyed here (plan item 43).
                let sibling_drop = match &object_value_ty {
                    Some(TypeKind::Array { len, elem_ty }) if self.is_fixed_array_temporary(object) => {
                        let element = self.resolve_type(&elem_ty.node);
                        self.drop_action_for_type(&element).map(|action| (*len, action))
                    }
                    _ => None,
                };
                let sibling = |k: u64| {
                    usize::try_from(k)
                        .ok()
                        .and_then(|k| k.checked_mul(element_slots))
                        .and_then(|offset| u8::try_from(offset).ok())
                        .and_then(|offset| base.checked_add(offset))
                };
                if let ExprKind::Literal(Literal::Int(n)) = &index.node
                    && let Some(offset) = usize::try_from(*n)
                        .ok()
                        .and_then(|n| n.checked_mul(element_slots))
                        .and_then(|offset| u8::try_from(offset).ok())
                {
                    if let Some((len, action)) = &sibling_drop {
                        for k in (0..*len).filter(|k| i128::from(*k) != i128::from(*n)) {
                            if let Some(reg) = sibling(k) {
                                self.emit_drop_action(reg, action.clone());
                            }
                        }
                    }
                    return base + offset;
                }
                // Dynamic index: Lea + scale + Sub + Load of each element slot.
                let idx = self.compile_value(index);
                if let Some((len, action)) = &sibling_drop {
                    for k in 0..*len {
                        let (Some(reg), Ok(k)) = (sibling(k), u16::try_from(k)) else { break };
                        let here = self.alloc_reg();
                        self.chunk.emit(ri16(Opcode::MovI, here, k));
                        self.chunk.emit(rrr(Opcode::Cmp, 0, idx, here));
                        let skip = self.chunk.emit(ri16(Opcode::Je, 0, 0));
                        self.emit_drop_action(reg, action.clone());
                        self.chunk.patch_jump(skip, self.chunk.len() as u16);
                    }
                }
                if let Some(length) = array_length {
                    let length_reg = self.emit_length_constant(length);
                    self.emit_bounds_guard(idx, length_reg, index.span);
                }
                let ptr = self.alloc_reg();
                if let Some(length) = array_length {
                    let block_length = self.fixed_array_block_length(length.saturating_mul(element_slots as u64));
                    self.chunk.emit(mem_lea_block(base, ptr, 0, block_length));
                } else {
                    self.chunk.emit(mem_lea_block(base, ptr, 0, 1));
                }
                let stride = self.alloc_reg();
                self.chunk
                    .emit(ri16(Opcode::MovI, stride, (8 * element_slots).min(u16::MAX as usize) as u16));
                let offset = self.alloc_reg();
                self.chunk.emit(rrr(Opcode::Mul, offset, idx, stride));
                self.chunk.emit(rrr(Opcode::Sub, ptr, ptr, offset));
                let dst = self.reserve_reg_block(element_slots);
                for slot in 0..element_slots {
                    // Register-block slot `k` sits 8*k bytes below slot 0.
                    let displacement = -((slot * 8).min(i16::MAX as usize) as i16);
                    self.chunk.emit(mem_load(ptr, dst + slot as u8, displacement));
                }
                dst
            }

            ExprKind::Match { scrutinee, arms } => {
                // A by-value match of an enum that owns payloads consumes it
                // (D-021 В10А): bindings own their payloads, the rest is
                // destroyed when the arm is chosen.
                let consumed_ty = self.consuming_match_type(scrutinee);
                if consumed_ty.is_some() {
                    self.mark_consumed_expr(scrutinee);
                }
                let evaluated = self.compile_value(scrutinee);
                if consumed_ty.is_some() {
                    self.mark_consumed_value(scrutinee, evaluated);
                }
                let scr = if self.match_scrutinee_needs_load(scrutinee) {
                    // The referenced value, all its slots (`&str!` points at
                    // a two-word str).
                    let scrutinee_ty = self.type_of_expr(scrutinee);
                    self.load_reference_value(evaluated, scrutinee_ty)
                } else {
                    evaluated
                };
                let result_slots = self.value_slot_count(expr);
                let dst = self.reserve_reg_block(result_slots);
                let mut end_jumps: Vec<usize> = Vec::new();
                let mut guard_fail_jumps: Vec<usize> = Vec::new();
                let outer_regs = self.regs.clone();
                let outer_types = self.local_types.clone();
                let arm_mark = self.next_reg;
                for arm in arms {
                    self.regs = outer_regs.clone();
                    self.local_types = outer_types.clone();
                    // Patch guard-fail jumps from the previous arm to this arm's start.
                    for j in &guard_fail_jumps {
                        self.chunk.patch_jump(*j, self.chunk.len() as u16);
                    }
                    guard_fail_jumps.clear();

                    // Compile pattern: collect jumps that skip to the next arm on mismatch.
                    let mut skip_patches: Vec<usize> = Vec::new();
                    let scrutinee_ty = self.referent_type_of(scrutinee);
                    let outer_exclusive = self.exclusive_ref_bindings;
                    self.exclusive_ref_bindings = matches!(
                        self.type_of_expr(scrutinee).map(|ty| self.resolve_type(&ty)),
                        Some(TypeKind::MutRef { .. })
                    );
                    if let PatternKind::RefBind(name) = &arm.pattern.node {
                        // `ref x` of the whole value is the scrutinee's own
                        // reference (D-047).
                        let slots = self.value_slot_count(scrutinee);
                        let bound = self.reserve_reg_block(slots.max(1));
                        self.regs.insert(name.clone(), bound);
                        for slot in 0..slots.max(1) {
                            self.chunk
                                .emit(rrr(Opcode::Mov, bound + slot as u8, evaluated + slot as u8, 0));
                        }
                    }
                    self.compile_pattern_match(&arm.pattern, scr, scrutinee_ty.as_ref(), &mut skip_patches);
                    self.exclusive_ref_bindings = outer_exclusive;
                    let copied = if consumed_ty.is_none() {
                        self.copy_arm_bindings(scrutinee, arm, scrutinee_ty.as_ref())
                    } else {
                        Vec::new()
                    };

                    // Optional guard: failed guard → try next arm.
                    if let Some(guard) = &arm.guard {
                        // A consumed scrutinee is owned by the `match` while
                        // the guard runs: a `?` (or a panic) in the guard
                        // destroys it (plan C20bf). The normal path leaves
                        // this scope without cleanup.
                        let guarded_owner = consumed_ty.as_ref().and_then(|ty| self.drop_action_for_type(ty));
                        if let Some(action) = guarded_owner.clone() {
                            self.drop_scopes.push(Vec::new());
                            let name = format!("$scrutinee{}", scrutinee.span.start);
                            self.register_drop_action(&name, scr, action, true);
                        }
                        let guard_val = self.compile_expr(guard);
                        if guarded_owner.is_some() {
                            self.drop_scopes.pop();
                            self.refresh_pad();
                        }
                        let zero = self.alloc_reg();
                        self.chunk.emit(ri16(Opcode::MovI, zero, 0));
                        self.chunk.emit(rrr(Opcode::Cmp, 0, guard_val, zero));
                        if copied.is_empty() {
                            guard_fail_jumps.push(self.chunk.emit(ri16(Opcode::Je, 0, 0)));
                        } else {
                            let pass = self.chunk.emit(ri16(Opcode::Jne, 0, 0));
                            self.release_arm_bindings(&copied);
                            guard_fail_jumps.push(self.chunk.emit(ri16(Opcode::Jmp, 0, 0)));
                            self.chunk.patch_jump(pass, self.chunk.len() as u16);
                        }
                    }

                    // Arm body. A consumed scrutinee hands its parts to the
                    // arm's bindings, which the arm scope destroys unless the
                    // body moves them on.
                    if let Some(ty) = &consumed_ty {
                        self.drop_scopes.push(Vec::new());
                        self.consume_pattern(&arm.pattern, scr, ty);
                    }
                    let val = self.compile_expr(&arm.expr);
                    let val = self.copy_dying_arm_value(&arm.expr, val);
                    if consumed_ty.is_some() {
                        if self
                            .type_of_expr(expr)
                            .is_some_and(|ty| self.drop_action_for_type(&ty).is_some())
                        {
                            self.mark_consumed_binding(&arm.expr, val);
                        }
                        self.emit_scope_cleanup();
                        self.drop_scopes.pop();
                        self.refresh_pad();
                    }
                    if val != dst {
                        self.emit_block_copy(dst, val, result_slots);
                    }

                    end_jumps.push(self.chunk.emit(ri16(Opcode::Jmp, 0, 0)));

                    // Patch all skip_patches to the start of the next arm.
                    let next_arm_start = self.chunk.len() as u16;
                    for p in skip_patches {
                        self.chunk.patch_jump(p, next_arm_start);
                    }
                    self.release_part_registers(arm_mark);
                }

                self.regs = outer_regs;
                self.local_types = outer_types;
                let unmatched = self.chunk.len() as u16;
                for j in guard_fail_jumps {
                    self.chunk.patch_jump(j, unmatched);
                }
                // Every normally produced value comes from an executed arm.
                // Unknown/legacy enum coverage must never expose an unwritten dst.
                if !matches!(self.type_of_expr(expr), Some(TypeKind::Void)) {
                    self.chunk.emit(rrr(Opcode::Trap, 0, 0, 0));
                }
                let end = self.chunk.len() as u16;
                for j in end_jumps {
                    self.chunk.patch_jump(j, end);
                }
                dst
            }

            ExprKind::Try { .. } => {
                let ExpressionControl::TryOperand(inner) = expression_control(expr) else {
                    unreachable!("try operand");
                };
                // An owned operand is consumed: its payload moves into the
                // result (or the returned failure) and its storage is released.
                let consumed = self.consuming_match_type(inner).is_some();
                if consumed {
                    self.mark_consumed_expr(inner);
                }
                let scr = self.compile_expr(inner);
                if consumed {
                    self.mark_consumed_value(inner, scr);
                }
                let key = (inner.span.start, inner.span.end);
                let enum_name = match self.type_of_span(key) {
                    Some(TypeKind::Named { name, .. }) if name == "Option" => "Option",
                    _ => "Result",
                };
                let (success_variant, failure_variant) = match enum_name {
                    "Option" => ("Some", "None"),
                    _ => ("Ok", "Err"),
                };
                let success_tag = *self
                    .enum_defs
                    .get(enum_name)
                    .and_then(|v| v.get(success_variant))
                    .expect("? operator: success variant not found in enum_defs");
                let failure_tag = *self
                    .enum_defs
                    .get(enum_name)
                    .and_then(|v| v.get(failure_variant))
                    .expect("? operator: failure variant not found in enum_defs");

                // Load discriminant and compare against success tag.
                let disc = self.alloc_reg();
                self.chunk
                    .emit(rrr(Opcode::FieldLoad, disc, scr, ENUM_DISCRIM_OFFSET));
                let tag_ok = self.alloc_reg();
                let encoded_success = self.qzi_u16(success_tag, "result success tag");
                self.chunk.emit(ri16(Opcode::MovI, tag_ok, encoded_success));
                self.chunk.emit(rrr(Opcode::Cmp, 0, disc, tag_ok));
                let jne = self.chunk.emit(ri16(Opcode::Jne, 0, 0));

                // Success path: extract the first payload (all its slots).
                let wrapper_ty = self.type_of_span(key);
                let success_slots = self.enum_payload_layout(wrapper_ty.as_ref(), success_tag, 1)[0].1;
                let mut val = self.emit_inline_load(scr, ENUM_PAYLOAD_OFFSET, success_slots);
                if consumed {
                    self.emit_drop_action(scr, DropAction::ReleaseStorage);
                } else if let Some(payload) = self.type_of_expr(expr).filter(|ty| self.is_copy_aggregate(ty)) {
                    // A `Copy` operand read in place keeps its payload: the
                    // result gets its own shell (`h.o?` through `h: &Hd!`
                    // gave the place's shell to `v`, plan C20gx).
                    val = self.emit_struct_copy(val, &payload);
                }
                let jmp_end = self.chunk.emit(ri16(Opcode::Jmp, 0, 0));

                // Failure path: build failure variant and early-return. Its
                // registers are dead after the return, so later code reuses them.
                // The failure value stays out of register 0 until cleanup has
                // run: register 0 holds the first parameter, which cleanup
                // may still destroy.
                self.chunk.patch_jump(jne, self.chunk.len() as u16);
                let failure_mark = self.next_reg;
                let failure = if enum_name == "Option" {
                    // Return None — zero-arg variant.
                    let none_ptr = self.alloc_reg();
                    self.chunk
                        .emit(ri16(Opcode::New, none_ptr, enum_variant_alloc_size(0)));
                    let tag_fail = self.alloc_reg();
                    let encoded_failure = self.qzi_u16(failure_tag, "result failure tag");
                    self.chunk
                        .emit(ri16(Opcode::MovI, tag_fail, encoded_failure));
                    self.chunk.emit(rrr(
                        Opcode::FieldStore,
                        tag_fail,
                        none_ptr,
                        ENUM_DISCRIM_OFFSET,
                    ));
                    none_ptr
                } else {
                    // Return Err(payload) — copy scrutinee payload into new Err object.
                    let failure_slots =
                        self.enum_payload_layout(wrapper_ty.as_ref(), failure_tag, 1)[0].1;
                    let mut err_payload = self.emit_inline_load(scr, ENUM_PAYLOAD_OFFSET, failure_slots);
                    if !consumed
                        && let Some(err_ty) = wrapper_ty
                            .as_ref()
                            .and_then(|ty| self.enum_variant_payload_types(ty, failure_tag))
                            .and_then(|types| types.into_iter().next())
                        && self.is_copy_aggregate(&err_ty)
                    {
                        // A `Copy` operand read in place keeps its Err payload:
                        // the returned `Err` gets its own shell before cleanup
                        // frees the operand (plan C20gx).
                        err_payload = self.emit_struct_copy(err_payload, &err_ty);
                    }
                    let err_ptr = self.alloc_reg();
                    self.chunk
                        .emit(ri16(Opcode::New, err_ptr, enum_variant_alloc_size(failure_slots)));
                    let tag_fail = self.alloc_reg();
                    let encoded_failure = self.qzi_u16(failure_tag, "result failure tag");
                    self.chunk
                        .emit(ri16(Opcode::MovI, tag_fail, encoded_failure));
                    self.chunk.emit(rrr(
                        Opcode::FieldStore,
                        tag_fail,
                        err_ptr,
                        ENUM_DISCRIM_OFFSET,
                    ));
                    for slot in 0..failure_slots {
                        self.chunk.emit(field_store(
                            err_payload + slot as u8,
                            err_ptr,
                            ENUM_PAYLOAD_OFFSET + 8 * slot as u16,
                        ));
                    }
                    err_ptr
                };
                if consumed {
                    self.emit_drop_action(scr, DropAction::ReleaseStorage);
                }
                self.emit_all_cleanup();
                self.chunk.emit(rrr(Opcode::Mov, 0, failure, 0));
                self.chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
                self.release_scratch_registers(failure_mark);

                self.chunk.patch_jump(jmp_end, self.chunk.len() as u16);
                val
            }

            ExprKind::Closure { params, body, .. } => {
                let site = expr.span.start;
                let occurrence = self.closure_occurrences.entry(site).or_default();
                let owner = &self.chunk.name;
                let anon_name = if owner.starts_with("__quazi_closure_") {
                    format!("{owner}_{site}_{occurrence}")
                } else {
                    format!(
                        "__quazi_closure_{}_{site}_{occurrence}",
                        encode_generated_callable_owner(owner)
                    )
                };
                *occurrence += 1;

                let captures = self.capture_ident_names(body, params);

                // Use a temporary output buffer for the sub-compiler
                // so we avoid borrowing conflicts with self.output_chunks.
                let mut temp_chunks = Vec::new();
                // All closures take hidden env_ptr as r0 for uniform dispatch.
                let parameter_types: Vec<TypeKind> = match self.type_of_expr(expr) {
                    Some(TypeKind::Fn { params: types, .. }) => {
                        types.iter().map(|ty| self.resolve_type(&ty.node)).collect()
                    }
                    _ => Vec::new(),
                };
                let result_slots = match self.type_of_expr(expr) {
                    Some(TypeKind::Fn { return_ty, .. }) => {
                        crate::runtime_layout::runtime_value_layout(&self.resolve_type(&return_ty.node))
                            .slot_count()
                            .unwrap_or(1)
                    }
                    _ => 1,
                };
                let sret = usize::from(result_slots > 1);
                let anon_param_count = 1 + sret + (0..params.len())
                    .map(|index| {
                        parameter_types
                            .get(index)
                            .and_then(|ty| crate::runtime_layout::runtime_value_layout(ty).slot_count())
                            .unwrap_or(1)
                            .max(1)
                    })
                    .sum::<usize>();
                let mut anon = FnCompiler::new(
                    &anon_name,
                    anon_param_count,
                    self.fn_index,
                    self.contiguous_element_containers,
                    self.const_map,
                    self.type_map,
                    self.autoderef_map,
                    self.import_names,
                    self.struct_defs,
                    self.struct_sizes,
                    self.struct_field_offsets,
                    self.struct_alignments,
                    self.bit_field_layouts,
                    self.repr_c_structs,
                    self.type_aliases,
                    self.foreign_imports,
                    self.foreign_globals,
                    self.trait_impls,
                    self.variadic_fn_info,
                    self.enum_defs,
                    self.enum_payloads,
                    self.explicit_shared_receiver_methods,
                    self.explicit_exclusive_receiver_methods,
                    self.consuming_receiver_methods,
                    self.str_variadic_fns,
                    self.variadic_intrinsic_fns,
                    self.layout_intrinsics,
                    self.runtime_panic,
                    self.monomorphizations,
                    self.fn_value_layouts,
                    self.trait_method_slots,
                    self.trait_method_signatures,
                    &mut temp_chunks,
                    self.type_subst.clone(),
                    self.named_call_slots,
                    self.source_files,
                    self.annotated_exprs,
                    self.annotation_positions,
                    self.terminal_statements,
                    self.match_pattern_tags,
                    Rc::clone(&self.resolution_errors),
                    self.bound_names.clone(),
                    self.format_result_type.clone(),
                    self.symbol_table,
                    self.impl_generic_params,
                    self.checked_string_abi,
                    self.type_name_bindings,
                    self.struct_generic_params,
                );
                // Reserve the complete incoming ABI frame before allocating
                // capture locals or expression temporaries. r0 is the hidden
                // environment pointer and user parameters occupy r1+, each
                // with its runtime slot count (`str` and slices take two,
                // plan item 48).
                let _ = anon.alloc_reg();
                // A multi-slot result (`str`, a slice) is written through the
                // hidden sret pointer that follows the environment.
                let sret_reg = (sret == 1).then(|| anon.alloc_reg());
                for (index, parameter) in params.iter().enumerate() {
                    let ty = parameter_types.get(index).cloned();
                    let slots = ty
                        .as_ref()
                        .and_then(|ty| crate::runtime_layout::runtime_value_layout(ty).slot_count())
                        .unwrap_or(1)
                        .max(1);
                    let base = if slots > 1 {
                        let base = anon.reserve_reg_block(slots);
                        anon.binding_slots.insert(base, slots);
                        base
                    } else {
                        anon.alloc_reg()
                    };
                    anon.regs.insert(parameter.clone(), base);
                    if let Some(ty) = ty {
                        anon.local_types.insert(parameter.clone(), ty);
                    }
                }
                let capture_layout = self.closure_capture_layout(&captures);
                for (cap_name, (ty, slots, off)) in captures.iter().zip(&capture_layout) {
                    let cap_reg = anon.reserve_reg_block(*slots);
                    for slot in 0..*slots {
                        anon.chunk.emit(field_load(cap_reg + slot as u8, 0, off + (slot as u16) * 8));
                    }
                    anon.regs.insert(cap_name.clone(), cap_reg);
                    let length = format!("__len_{cap_name}");
                    if self.regs.contains_key(&length) {
                        anon.regs.insert(length, cap_reg + 1);
                        if let Some(ty) = ty {
                            anon.local_types.insert(cap_name.clone(), ty.clone());
                        }
                    } else if let Some(ty) = ty
                        && (*slots > 1 || self.is_copy_aggregate(ty))
                    {
                        // A `Copy` aggregate capture is typed too, so a closure
                        // nested in this body copies its shell instead of
                        // sharing this environment's copy, which the outer
                        // closure's drop glue frees (review of C20dy).
                        anon.local_types.insert(cap_name.clone(), ty.clone());
                    }
                }
                // Owned by-value parameters (`|t: Tok|`) belong to the call,
                // like a named function's: destroyed at exit unless the body
                // moves them (plan item 48).
                let mut parameter_drops: Vec<(String, u8, DropAction)> = params
                    .iter()
                    .enumerate()
                    .filter_map(|(index, parameter)| {
                        let action = anon.drop_action_for_type(parameter_types.get(index)?)?;
                        Some((parameter.clone(), *anon.regs.get(parameter)?, action))
                    })
                    .collect();
                // A `once` closure (a `qo` call) has no drop glue: its body
                // owns every owned capture like a by-value parameter. A
                // capture the body only reads (`qo two(t.id, u.id)`) was
                // never destroyed (plan C23), nor the body's copy of a
                // captured `Copy` aggregate (C25).
                if matches!(expr.node, ExprKind::Closure { once: true, .. }) {
                    for (cap_name, (ty, _, _)) in captures.iter().zip(&capture_layout) {
                        if let Some(ty) = ty
                            && let Some(action) = anon.drop_action_for_type(ty)
                            && let Some(reg) = anon.regs.get(cap_name).copied()
                        {
                            parameter_drops.push((cap_name.clone(), reg, action));
                        }
                    }
                }
                let owns_parameters = !parameter_drops.is_empty();
                // Cleanup pads cover every closure body: a panic in a later
                // call operand destroys the values already produced for the
                // call (`qo work(make(2), boom(1))` leaked them: plan C23).
                anon.drop_scopes.push(Vec::new());
                anon.chunk.pad_tracking = Some(crate::bytecode::chunk::PadTracking::default());
                if owns_parameters {
                    for (parameter, reg, action) in parameter_drops {
                        anon.register_drop_action(&parameter, reg, action, true);
                    }
                    anon.mark_consumed_expr(body);
                } else if anon.type_of_expr(body).is_some_and(|ty| anon.is_copy_aggregate(&ty)) {
                    // The result leaves the closure like a `ret` value: a
                    // `Copy` aggregate place (`|i| v[i]`, `|| p`) needs its
                    // own storage, or the caller and the captured value share
                    // one shell (review 2026-12-13: double free).
                    anon.mark_consumed_expr(body);
                }
                let mut body_reg = anon.compile_expr(body);
                if owns_parameters {
                    // Keep the result out of reach of the parameter cleanup.
                    let block = anon.reserve_reg_block(result_slots.max(1));
                    anon.emit_block_copy(block, body_reg, result_slots.max(1));
                    anon.emit_all_cleanup();
                    body_reg = block;
                }
                if let Some(sret_reg) = sret_reg {
                    // The direct-call return convention: the sret pointer in
                    // r0 (the environment is no longer needed) and the
                    // result block in r1.. (plan item 48).
                    let block = anon.reserve_reg_block(result_slots);
                    anon.emit_block_copy(block, body_reg, result_slots);
                    anon.chunk.emit(rrr(Opcode::Mov, 0, sret_reg, 0));
                    anon.emit_block_copy(1, block, result_slots);
                    let mut ret = rrr(Opcode::Ret, 0, 0, 0);
                    ret.flags = result_slots as u8;
                    anon.chunk.emit(ret);
                } else {
                    if body_reg != 0 {
                        anon.chunk.emit(rrr(Opcode::Mov, 0, body_reg, 0));
                    }
                    anon.chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
                }
                anon.emit_cleanup_pads();
                anon.drop_scopes.pop();
                if let Some(error) = anon.codegen_error.take() {
                    self.codegen_error.get_or_insert(error);
                }
                anon.chunk.reg_count = anon.next_reg.max(anon.reg_high_water).min(u8::MAX as u16) as u8;

                // Push the closure chunk and any nested closures into
                // the parent's output queue.
                self.output_chunks.push(anon.chunk);
                for chunk in temp_chunks {
                    if !self
                        .output_chunks
                        .iter()
                        .any(|existing| existing.name == chunk.name)
                    {
                        self.output_chunks.push(chunk);
                    }
                }

                if captures.is_empty() {
                    // No-capture: wrap in env struct {fn_ptr} for uniform dispatch.
                    let env_ptr = self.alloc_reg();
                    self.chunk.emit(ri16(Opcode::New, env_ptr, 16));
                    let fn_addr_reg = self.alloc_reg();
                    let cidx = self.chunk.add_constant(ConstPoolEntry::FnAddr(anon_name));
                    self.chunk.emit(ri16(Opcode::MovConst, fn_addr_reg, cidx));
                    self.chunk.emit(rrr(
                        Opcode::FieldStore,
                        fn_addr_reg,
                        env_ptr,
                        ENUM_DISCRIM_OFFSET,
                    ));
                    self.closure_env_regs.insert(env_ptr);
                    env_ptr
                } else {
                    // With captures: allocate an environment struct, store fn ptr + captures.
                    let env_ptr = self.alloc_reg();
                    let capture_slots: usize = capture_layout.iter().map(|(_, slots, _)| slots).sum();
                    let env_size = ((capture_slots + 2) * 8) as u16;
                    self.chunk.emit(ri16(Opcode::New, env_ptr, env_size));

                    let fn_addr_reg = self.alloc_reg();
                    let cidx = self.chunk.add_constant(ConstPoolEntry::FnAddr(anon_name.clone()));
                    self.chunk.emit(ri16(Opcode::MovConst, fn_addr_reg, cidx));
                    self.chunk.emit(rrr(
                        Opcode::FieldStore,
                        fn_addr_reg,
                        env_ptr,
                        ENUM_DISCRIM_OFFSET,
                    ));

                    let once = matches!(expr.node, ExprKind::Closure { once: true, .. });
                    // Owned captures move into the environment (D-023 В14Г).
                    // A closure that can run more than once only borrows
                    // them, so destroying the closure destroys them through
                    // its generated drop function in env[8].
                    let owned: Vec<(usize, DropAction)> = captures
                        .iter()
                        .enumerate()
                        .filter_map(|(index, name)| {
                            let ty = self.local_types.get(name).cloned()?;
                            self.drop_action_for_type(&ty).map(|action| (index, action))
                        })
                        .collect();
                    if !once && !owned.is_empty() {
                        let glue_name = format!("{anon_name}__drop");
                        let mut glue_chunks = Vec::new();
                        let mut glue = FnCompiler::new(
                    &glue_name,
                    1,
                    self.fn_index,
                    self.contiguous_element_containers,
                    self.const_map,
                    self.type_map,
                    self.autoderef_map,
                    self.import_names,
                    self.struct_defs,
                    self.struct_sizes,
                    self.struct_field_offsets,
                    self.struct_alignments,
                    self.bit_field_layouts,
                    self.repr_c_structs,
                    self.type_aliases,
                    self.foreign_imports,
                    self.foreign_globals,
                    self.trait_impls,
                    self.variadic_fn_info,
                    self.enum_defs,
                    self.enum_payloads,
                    self.explicit_shared_receiver_methods,
                    self.explicit_exclusive_receiver_methods,
                    self.consuming_receiver_methods,
                    self.str_variadic_fns,
                    self.variadic_intrinsic_fns,
                    self.layout_intrinsics,
                    self.runtime_panic,
                    self.monomorphizations,
                    self.fn_value_layouts,
                    self.trait_method_slots,
                    self.trait_method_signatures,
                    &mut glue_chunks,
                    self.type_subst.clone(),
                    self.named_call_slots,
                    self.source_files,
                    self.annotated_exprs,
                    self.annotation_positions,
                    self.terminal_statements,
                    self.match_pattern_tags,
                    Rc::clone(&self.resolution_errors),
                    self.bound_names.clone(),
                    self.format_result_type.clone(),
                    self.symbol_table,
                    self.impl_generic_params,
                    self.checked_string_abi,
                    self.type_name_bindings,
                    self.struct_generic_params,
                );
                        let _ = glue.alloc_reg();
                        for (index, action) in &owned {
                            let (_, slots, off) = capture_layout[*index];
                            let value = glue.reserve_reg_block(slots);
                            for slot in 0..slots {
                                glue.chunk.emit(field_load(value + slot as u8, 0, off + (slot as u16) * 8));
                            }
                            glue.emit_drop_action(value, action.clone());
                        }
                        glue.chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
                        if let Some(error) = glue.codegen_error.take() {
                            self.codegen_error.get_or_insert(error);
                        }
                        glue.chunk.reg_count =
                            glue.next_reg.max(glue.reg_high_water).min(u8::MAX as u16) as u8;
                        self.output_chunks.push(glue.chunk);
                        for chunk in glue_chunks {
                            if !self.output_chunks.iter().any(|existing| existing.name == chunk.name) {
                                self.output_chunks.push(chunk);
                            }
                        }
                        let glue_reg = self.alloc_reg();
                        let gidx = self.chunk.add_constant(ConstPoolEntry::FnAddr(glue_name));
                        self.chunk.emit(ri16(Opcode::MovConst, glue_reg, gidx));
                        self.chunk.emit(field_store(glue_reg, env_ptr, CLOSURE_DROP_OFFSET));
                    }
                    for (i, cap_name) in captures.iter().enumerate() {
                        let mut cap_reg = self.reg_of(cap_name);
                        let (_, slots, off) = capture_layout[i];
                        // A `Copy` aggregate stays usable outside, so the
                        // environment owns a copy of its storage shell (it
                        // shared the outer shell and freed it when the
                        // closure died first: review 2026-12-14).
                        let copied = self
                            .local_types
                            .get(cap_name)
                            .cloned()
                            .filter(|ty| self.is_copy_aggregate(ty));
                        if let Some(ty) = &copied {
                            cap_reg = self.emit_struct_copy(cap_reg, ty);
                        }
                        let length = format!("__len_{cap_name}");
                        if self.regs.contains_key(&length) {
                            let length_reg = self.reg_of(&length);
                            self.chunk.emit(field_store(cap_reg, env_ptr, off));
                            self.chunk.emit(field_store(length_reg, env_ptr, off + 8));
                        } else {
                            for slot in 0..slots {
                                self.chunk.emit(field_store(cap_reg + slot as u8, env_ptr, off + (slot as u16) * 8));
                            }
                        }
                        // The outer owner no longer cleans up a moved capture.
                        if copied.is_none()
                            && owned.iter().any(|(index, _)| *index == i)
                            && let Some(local) = self.drop_local(cap_name).cloned()
                        {
                            self.chunk.emit(ri16(Opcode::MovI, local.initialized, 0));
                        }
                    }

                    self.closure_env_regs.insert(env_ptr);
                    env_ptr
                }
            }
        }
    }

    // ── Literal / const-value emitters ────────────────────────────────────────

    /// D-020: analysis typed an interpolating literal as `String` and recorded
    /// the brace-unescaped text of a plain one; format templates keep theirs.
    fn emit_string_literal(&mut self, expr: &Expr, text: &str) -> u8 {
        let annotation = self
            .annotated_exprs
            .iter()
            .rev()
            .find(|annotation| annotation.span == expr.span);
        if annotation.is_some_and(|annotation| {
            matches!(annotation.ty, Some(TypeKind::Named { .. }))
        }) {
            return self.compile_variadic_call("fmt.format", std::slice::from_ref(expr));
        }
        let plain = annotation
            .and_then(|annotation| match &annotation.const_value {
                Some(crate::semantic::types::ConstValue::String(plain)) => Some(plain.clone()),
                _ => None,
            })
            .unwrap_or_else(|| text.to_string());
        self.emit_literal(&Literal::String(plain))
    }

    /// Register slots of a `str` value (D-030: `{ptr, len}` once flipped).
    fn str_slots(&self) -> usize {
        crate::runtime_layout::runtime_value_layout(&TypeKind::Str)
            .slot_count()
            .unwrap_or(1)
            .max(1)
    }

    /// A `str` value for constant `text`: its address and, when `str` is
    /// fat, its byte length (D-030).
    fn emit_str_constant(&mut self, text: String) -> u8 {
        let length = text.len() as u64;
        let dst = self.reserve_reg_block(self.str_slots());
        let idx = self.chunk.add_constant(ConstPoolEntry::Str(text));
        self.chunk.emit(ri16(Opcode::MovConst, dst, idx));
        if self.str_slots() > 1 {
            self.emit_u64_into(dst + 1, length);
        }
        dst
    }

    /// The byte length of the `str` value in `value`: its length slot when
    /// `str` is fat (D-030), a scan otherwise.
    fn emit_str_len(&mut self, value: u8) -> u8 {
        let length = self.alloc_reg();
        if self.str_slots() > 1 {
            self.chunk.emit(rrr(Opcode::Mov, length, value + 1, 0));
        } else {
            self.chunk.emit(rrr(Opcode::StrLen, length, value, 0));
        }
        length
    }

    /// Rewrite an `Array[str]` header whose elements are C string pointers
    /// into fat `{ptr, len}` elements (see the `main` prologue).
    fn emit_fat_main_args(&mut self, header: u8) {
        const MALLOC: u16 = 3;
        const FREE: u16 = 4;
        const STRLEN: u16 = 10;
        let old = self.alloc_reg();
        self.chunk.emit(field_load(old, header, 0));
        let len = self.alloc_reg();
        self.chunk.emit(field_load(len, header, 8));
        let sixteen = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, sixteen, 16));
        let fresh = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mul, fresh, len, sixteen));
        let mut allocate = ri16(Opcode::Intrinsic, fresh, MALLOC);
        allocate.flags = 1;
        self.chunk.emit(allocate);
        let index = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, index, 0));
        let eight = self.alloc_reg();
        self.chunk.emit(ri16(Opcode::MovI, eight, 8));
        let top = self.chunk.len() as u16;
        self.chunk.emit(rrr(Opcode::Cmp, 0, index, len));
        let exit = self.chunk.emit(ri16(Opcode::Jge, 0, 0));
        let source = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mul, source, index, eight));
        self.chunk.emit(rrr(Opcode::Add, source, source, old));
        let pointer = self.alloc_reg();
        self.chunk.emit(mem_load(source, pointer, 0));
        let target = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mul, target, index, sixteen));
        self.chunk.emit(rrr(Opcode::Add, target, target, fresh));
        self.chunk.emit(mem_store(target, pointer, 0));
        let measure = self.alloc_reg();
        self.chunk.emit(rrr(Opcode::Mov, measure, pointer, 0));
        let mut strlen = ri16(Opcode::Intrinsic, measure, STRLEN);
        strlen.flags = 1;
        self.chunk.emit(strlen);
        self.chunk.emit(mem_store(target, measure, 8));
        self.chunk.emit(rrr(Opcode::Inc, index, index, 0));
        self.chunk.emit(ri16(Opcode::Jmp, 0, top));
        self.chunk.patch_jump(exit, self.chunk.len() as u16);
        let mut release = ri16(Opcode::Intrinsic, old, FREE);
        release.flags = 1;
        self.chunk.emit(release);
        self.chunk.emit(field_store(fresh, header, 0));
        self.chunk.emit(field_store(len, header, 16));
    }

    /// Load constant `value` into `dst`.
    fn emit_u64_into(&mut self, dst: u8, value: u64) {
        if value <= u16::MAX as u64 {
            self.chunk.emit(ri16(Opcode::MovI, dst, value as u16));
        } else {
            let idx = self.chunk.add_constant(ConstPoolEntry::Int(value as i64));
            self.chunk.emit(ri16(Opcode::MovConst, dst, idx));
        }
    }

    fn emit_literal(&mut self, lit: &Literal) -> u8 {
        let dst = self.alloc_reg();
        match lit {
            Literal::Int(n) if *n <= 0xFFFF => {
                self.chunk.emit(ri16(Opcode::MovI, dst, *n as u16));
            }
            Literal::Int(n) => {
                let idx = self.chunk.add_constant(ConstPoolEntry::Int(*n as i64));
                self.chunk.emit(ri16(Opcode::MovConst, dst, idx));
            }
            Literal::Float(f) => {
                let idx = self.chunk.add_constant(ConstPoolEntry::Float(*f));
                self.chunk.emit(ri16(Opcode::MovConst, dst, idx));
            }
            Literal::String(s) => {
                // A `str` may be wider than the slot allocated above.
                return self.emit_str_constant(s.clone());
            }
            Literal::Bytes(bytes) => {
                let idx = self
                    .chunk
                    .add_constant(ConstPoolEntry::Bytes(bytes.clone()));
                self.chunk.emit(ri16(Opcode::MovConst, dst, idx));
            }
            Literal::Bool(b) => {
                self.chunk.emit(ri16(Opcode::MovI, dst, *b as u16));
            }
        }
        dst
    }

    fn emit_const_value(&mut self, cv: ConstValue) -> u8 {
        let dst = self.alloc_reg();
        match cv {
            ConstValue::Int(n) if (0..=0xFFFF).contains(&n) => {
                self.chunk.emit(ri16(Opcode::MovI, dst, n as u16));
            }
            ConstValue::Int(n) => {
                let idx = self.chunk.add_constant(ConstPoolEntry::Int(n));
                self.chunk.emit(ri16(Opcode::MovConst, dst, idx));
            }
            ConstValue::Float(f) => {
                let idx = self.chunk.add_constant(ConstPoolEntry::Float(f));
                self.chunk.emit(ri16(Opcode::MovConst, dst, idx));
            }
            ConstValue::String(s) => {
                return self.emit_str_constant(s);
            }
            ConstValue::Bool(b) => {
                self.chunk.emit(ri16(Opcode::MovI, dst, b as u16));
            }
        }
        dst
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

pub(crate) fn remap_instr_regs(
    instr: &mut crate::bytecode::instruction::Instruction,
    remap: impl Fn(u8) -> u8,
) {
    use crate::bytecode::opcode::Opcode;
    let Some(op) = Opcode::from_u8(instr.opcode) else {
        return;
    };
    match op {
        // No-op / no regs
        Opcode::Nop
        | Opcode::MemFence
        | Opcode::Trap
        | Opcode::SetPad
        | Opcode::PadBegin
        | Opcode::PadEnd
        | Opcode::Jmp
        | Opcode::Je
        | Opcode::Jne
        | Opcode::Jg
        | Opcode::Jge
        | Opcode::Jl
        | Opcode::Jle
        | Opcode::Ja
        | Opcode::Jb => {}

        // Ret reads its return-value register from ops[0].
        Opcode::Ret => {
            instr.ops[0] = remap(instr.ops[0]);
        }

        // RI16 — ops[0]=dst only; ops[1..2] are an immediate (id/index), not registers
        Opcode::MovI
        | Opcode::MovConst
        | Opcode::CallIdx
        | Opcode::CallExt
        | Opcode::Syscall
        | Opcode::Intrinsic
        | Opcode::New
        | Opcode::NewObj => {
            instr.ops[0] = remap(instr.ops[0]);
        }

        // Jz/Jnz always test the register in ops[0], including r0; there is
        // no flag-only form (the backend compares slot(ops[0]) with zero).
        Opcode::Jz | Opcode::Jnz => {
            instr.ops[0] = remap(instr.ops[0]);
        }

        // CallArg / Drop — single reg
        Opcode::CallArg | Opcode::Drop => {
            instr.ops[0] = remap(instr.ops[0]);
        }

        Opcode::CallCReg => {
            instr.ops[0] = remap(instr.ops[0]);
            instr.ops[1] = remap(instr.ops[1]);
        }

        // MEM — ops[0]=val/dst, ops[1]=base
        Opcode::Load | Opcode::Store | Opcode::Lea => {
            instr.ops[0] = remap(instr.ops[0]);
            instr.ops[1] = remap(instr.ops[1]);
        }

        // FieldLoad/FieldStore — ops[2] is a byte offset, NOT a register.
        Opcode::FieldLoad | Opcode::FieldStore => {
            instr.ops[0] = remap(instr.ops[0]);
            instr.ops[1] = remap(instr.ops[1]);
            // ops[2] = byte_off — leave unchanged
        }

        // VtblLoad — ops[2] is a method slot index, NOT a register.
        Opcode::VtblLoad => {
            instr.ops[0] = remap(instr.ops[0]);
            instr.ops[1] = remap(instr.ops[1]);
            // ops[2] = method_slot — leave unchanged
        }

        // PrimToStr — ops[2] is a type tag, NOT a register.
        Opcode::PrimToStr => {
            instr.ops[0] = remap(instr.ops[0]);
            instr.ops[1] = remap(instr.ops[1]);
            // ops[2] = type tag — leave unchanged; ops[3] is a buffer register
            // only with the caller-buffer flag.
            if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                instr.ops[3] = remap(instr.ops[3]);
            }
        }

        // StrLen, StrToInt, StrToFloat, StrAsStr, StrConcat — ops[2] unused or not a reg.
        Opcode::StrLen | Opcode::StrToInt | Opcode::StrToFloat | Opcode::StrAsStr => {
            instr.ops[0] = remap(instr.ops[0]);
            instr.ops[1] = remap(instr.ops[1]);
            // ops[2] unused — leave unchanged
        }

        // Checked dense element addresses have four register operands; the
        // stride is carried in flags rather than an operand byte.
        Opcode::ContiguousElementAddr => {
            instr.ops[0] = remap(instr.ops[0]);
            instr.ops[1] = remap(instr.ops[1]);
            instr.ops[2] = remap(instr.ops[2]);
            instr.ops[3] = remap(instr.ops[3]);
        }

        // Pow — RRR
        Opcode::Pow => {
            instr.ops[0] = remap(instr.ops[0]);
            instr.ops[1] = remap(instr.ops[1]);
            instr.ops[2] = remap(instr.ops[2]);
        }

        // RRR and all others — remap ops[0], ops[1], ops[2]
        _ => {
            instr.ops[0] = remap(instr.ops[0]);
            instr.ops[1] = remap(instr.ops[1]);
            instr.ops[2] = remap(instr.ops[2]);
        }
    }
}

fn type_contains_unrepresentable_runtime_type(ty: &TypeKind) -> bool {
    match ty {
        TypeKind::Error => true,
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } | TypeKind::RawPtr { inner, .. } => {
            type_contains_unrepresentable_runtime_type(&inner.node)
        }
        TypeKind::Array { elem_ty, .. }
        | TypeKind::FlexibleArray { elem_ty }
        | TypeKind::Slice { elem_ty } => type_contains_unrepresentable_runtime_type(&elem_ty.node),
        TypeKind::Named { type_args, .. } => type_args
            .iter()
            .any(|arg| type_contains_unrepresentable_runtime_type(&arg.node)),
        TypeKind::Fn { params, return_ty } | TypeKind::CFn { params, return_ty } => {
            params
                .iter()
                .any(|param| type_contains_unrepresentable_runtime_type(&param.node))
                || type_contains_unrepresentable_runtime_type(&return_ty.node)
        }
        _ => false,
    }
}

fn layout_intrinsic_declared_by(attributes: &[Attribute]) -> Option<&'static str> {
    let attr = attributes.iter().find(|attr| attr.name == "intrinsic")?;
    match attr.args.first()? {
        AttrArg::Positional(AttrVal::Str(value)) => match value.as_str() {
            "quazi.size_of" => Some("quazi.size_of"),
            "quazi.align_of" => Some("quazi.align_of"),
            _ => None,
        },
        _ => None,
    }
}

fn is_unresolved_layout_intrinsic_mono(
    mono: &crate::semantic::MonomorphizationInfo,
    layout_intrinsics: &HashMap<String, &'static str>,
    report: &SemanticReport,
) -> bool {
    let declared = |name: &str| {
        report.struct_defs.contains_key(name)
            || report.enum_defs.contains_key(name)
            || report.type_aliases.contains_key(name)
    };
    layout_intrinsics.contains_key(&mono.fn_name)
        && mono
            .type_args
            .iter()
            .any(|ty| type_kind_mentions_unresolved_param_with(ty, &declared))
}

/// An expression whose value nothing else owns: a call result or a value
/// selected by `match`/`?`. Places (locals, fields, elements) are owned by
/// their binding.
fn strip_codegen_groups(expr: &Expr) -> &Expr {
    match &expr.node {
        ExprKind::Group(inner) => strip_codegen_groups(inner),
        _ => expr,
    }
}

fn is_owned_temporary_expr(expr: &Expr) -> bool {
    match &expr.node {
        ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::Match { .. } => true,
        ExprKind::Try { .. } => true,
        ExprKind::Group(inner) => is_owned_temporary_expr(inner),
        _ => false,
    }
}

/// Whether `ty` still names a generic parameter. A parameter looks like one
/// (`T`, `K2`, `OUT`) and is not a declared type: a user `struct R` or
/// `struct ID` is concrete (its values were skipped by cleanup before).
fn type_kind_mentions_unresolved_param_with(ty: &TypeKind, declared: &dyn Fn(&str) -> bool) -> bool {
    let recurse = |ty: &TypeKind| type_kind_mentions_unresolved_param_with(ty, declared);
    match ty {
        TypeKind::Named { name, type_args } => {
            (type_args.is_empty() && is_generic_param_name(name) && !declared(name))
                || type_args.iter().any(|arg| recurse(&arg.node))
        }
        TypeKind::Ref { inner }
        | TypeKind::MutRef { inner }
        | TypeKind::RawPtr { inner, .. }
        | TypeKind::FlexibleArray { elem_ty: inner }
        | TypeKind::Slice { elem_ty: inner } => recurse(&inner.node),
        TypeKind::Array { elem_ty, .. } => recurse(&elem_ty.node),
        TypeKind::Fn { params, return_ty } | TypeKind::CFn { params, return_ty } => {
            params.iter().any(|param| recurse(&param.node)) || recurse(&return_ty.node)
        }
        _ => false,
    }
}

/// A local of this type occupies a register block (fixed arrays, slices
/// and, with D-030, `str`).
fn is_multi_slot_value(ty: &TypeKind) -> bool {
    matches!(ty, TypeKind::Array { .. } | TypeKind::Slice { .. })
        || crate::runtime_layout::runtime_value_layout(ty)
            .slot_count()
            .is_some_and(|slots| slots > 1)
}

fn is_dynamic_display(ty: &TypeKind) -> bool {
    matches!(ty, TypeKind::Dyn { trait_name } if trait_name == "Display")
}

fn is_generic_param_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_uppercase())
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Resolve a method call on a primitive/built-in receiver to a `PrimitiveMethod` operation.
/// Returns `None` if the method is not a known built-in (falls through to vtable dispatch).

fn extract_field_chain(expr: &Expr) -> Option<(String, Vec<String>)> {
    match &expr.node {
        ExprKind::Ident(name) => Some((name.clone(), vec![])),
        ExprKind::Field { object, name } => {
            let (base, mut path) = extract_field_chain(object)?;
            path.push(name.clone());
            Some((base, path))
        }
        _ => None,
    }
}

/// D-030: C and the OS read strings up to a NUL, but a `str` view need not
/// end with one. For each `(pointer, length)` register pair, emit code that
/// yields a NUL-terminated pointer: the view itself when the byte after it is
/// already NUL (every string the implementation creates, and every view that
/// reaches the end of one), otherwise a fresh copy. Returns, per pair, the
/// register to pass and the register holding the copy to release (0 when
/// none). Uses registers from `next` upwards.
fn emit_c_string_arguments(chunk: &mut Chunk, pairs: &[(u8, u8)], next: &mut usize) -> Result<Vec<(u8, u8)>, String> {
    const MALLOC_CASE: u16 = 3;
    const MEMCPY_CASE: u16 = 6;
    let mut result = Vec::new();
    for &(pointer, length) in pairs {
        u8::try_from(*next + 8).map_err(|_| "too many registers for C string arguments".to_string())?;
        let base = *next as u8;
        let (argument, owned, end, byte, zero, size, call) =
            (base, base + 1, base + 2, base + 3, base + 4, base + 5, base + 6);
        *next += 9;
        chunk.emit(rrr(Opcode::Mov, argument, pointer, 0));
        chunk.emit(ri16(Opcode::MovI, owned, 0));
        chunk.emit(rrr(Opcode::Add, end, pointer, length));
        chunk.emit(mem_load_w(end, byte, 0, MemWidth::Byte, false));
        chunk.emit(ri16(Opcode::MovI, zero, 0));
        chunk.emit(rrr(Opcode::Cmp, 0, byte, zero));
        let terminated = chunk.emit(ri16(Opcode::Je, 0, 0));
        chunk.emit(ri16(Opcode::MovI, size, 1));
        chunk.emit(rrr(Opcode::Add, size, length, size));
        let mut allocate = ri16(Opcode::Intrinsic, size, MALLOC_CASE);
        allocate.flags = 1;
        chunk.emit(allocate);
        chunk.emit(rrr(Opcode::Mov, owned, size, 0));
        chunk.emit(rrr(Opcode::Mov, call, owned, 0));
        chunk.emit(rrr(Opcode::Mov, call + 1, pointer, 0));
        chunk.emit(rrr(Opcode::Mov, call + 2, length, 0));
        let mut duplicate = ri16(Opcode::Intrinsic, call, MEMCPY_CASE);
        duplicate.flags = 3;
        chunk.emit(duplicate);
        chunk.emit(rrr(Opcode::Add, end, owned, length));
        chunk.emit(mem_store_w(end, zero, 0, MemWidth::Byte));
        chunk.emit(rrr(Opcode::Mov, argument, owned, 0));
        let after = chunk.len() as u16;
        chunk.patch_jump(terminated, after);
        result.push((argument, owned));
    }
    Ok(result)
}

/// Release the copies made by [`emit_c_string_arguments`], keeping r0.
fn emit_release_c_strings(chunk: &mut Chunk, owned: &[u8], next: &mut usize) -> Result<(), String> {
    const FREE_CASE: u16 = 4;
    if owned.is_empty() {
        return Ok(());
    }
    u8::try_from(*next + 3).map_err(|_| "too many registers for C string arguments".to_string())?;
    let (saved, argument, zero) = (*next as u8, *next as u8 + 1, *next as u8 + 2);
    *next += 3;
    chunk.emit(rrr(Opcode::Mov, saved, 0, 0));
    chunk.emit(ri16(Opcode::MovI, zero, 0));
    for &copy in owned {
        chunk.emit(rrr(Opcode::Cmp, 0, copy, zero));
        let none = chunk.emit(ri16(Opcode::Je, 0, 0));
        chunk.emit(rrr(Opcode::Mov, argument, copy, 0));
        let mut release = ri16(Opcode::Intrinsic, argument, FREE_CASE);
        release.flags = 1;
        chunk.emit(release);
        let after = chunk.len() as u16;
        chunk.patch_jump(none, after);
    }
    chunk.emit(rrr(Opcode::Mov, 0, saved, 0));
    Ok(())
}

/// Intrinsics that pass a `str` argument to C or the OS as a NUL-terminated
/// string: the adapter hands them a temporary NUL-terminated copy (D-030).
const NUL_TERMINATED_STR_INTRINSICS: &[&str] = &["quazi.getenv", "quazi.net.connect_tcp", "quazi.process.spawn"];

/// Intrinsics whose backend implementation reads the length of each `str`
/// argument (pointer and length words) instead of scanning for a NUL.
const LENGTH_AWARE_STR_INTRINSICS: &[&str] = &["quazi.str_concat", "quazi.str.cmp"];

/// Maps `@intrinsic("quazi.X")` attribute strings to case IDs for the `Intrinsic` opcode.
fn intrinsic_id_by_name(name: &str) -> Option<u16> {
    static INTRINSIC_MAP: LazyLock<HashMap<&'static str, u16>> = LazyLock::new(|| {
        let mut m = HashMap::new();
        m.insert("quazi.write", 0);
        m.insert("quazi.read", 1);
        m.insert("quazi.exit", 2);
        m.insert("quazi.malloc", 3);
        m.insert("quazi.free", 4);
        m.insert("quazi.realloc", 5);
        m.insert("quazi.memcpy", 6);
        m.insert("quazi.memset", 7);
        m.insert("quazi.memmove", 8);
        m.insert("quazi.memcmp", 9);
        m.insert("quazi.strlen", 10);
        m.insert("quazi.stderr_write", 11);
        m.insert("quazi.sleep_ms", 12);
        m.insert("quazi.getenv", 13);
        m.insert("quazi.str_concat", 14);
        m.insert("quazi.int_to_str", 15);
        m.insert("quazi.float_to_str", 16);
        m.insert("quazi.size_of", 17);
        // Threading: malloc+pthread_create/CreateThread; pthread_join+free/WaitForSingleObject
        m.insert("quazi.thread.spawn", 18);
        m.insert("quazi.thread.join", 19);
        // Net: only the ops that need sockaddr_in construction (accept uses 0 directly now)
        m.insert("quazi.net.bind_tcp", 20);
        m.insert("quazi.net.connect_tcp", 21);
        m.insert("quazi.align_of", 22);
        // String primitives needed to implement format in void
        m.insert("quazi.str.byte_at", 23);
        m.insert("quazi.str.from_byte", 24);
        m.insert("quazi.print_backtrace", 25);
        m.insert("quazi.os.memory_total", 26);
        m.insert("quazi.os.memory_available", 27);
        m.insert("quazi.os.hostname", 28);
        m.insert("quazi.str.as_ptr", 29);
        m.insert("quazi.os.cpu_name", 30);
        m.insert("quazi.os.windows_build", 31);
        m.insert("quazi.os.windows_product", 32);
        m.insert("quazi.str.cmp", 33);
        m.insert("quazi.str.rune_len", 34);
        m.insert("quazi.random.system_u64", 35);
        m.insert("quazi.random.system_f64", 36);
        m.insert("quazi.process.spawn", 37);
        m.insert("quazi.process.wait", 38);
        m.insert("quazi.process.try_wait", 39);
        m.insert("quazi.process.terminate", 40);
        m.insert("quazi.process.close", 41);
        m.insert("quazi.context.switch", 42);
        m.insert("quazi.thread.spawn_arg", 43);
        m.insert("quazi.runtime.state", 44);
        m.insert("quazi.stack.pointer", 45);
        m.insert("quazi.ptr.offset_from", 46);
        m.insert("quazi.signal.install", 47);
        m.insert("quazi.f64.sqrt", 48);
        m.insert("quazi.f64.to_bits", 49);
        m.insert("quazi.f64.from_bits", 50);
        m.insert("quazi.int.wrapping_add", 66);
        m.insert("quazi.int.wrapping_sub", 67);
        m.insert("quazi.int.wrapping_mul", 68);
        m.insert("quazi.thread.current", 69);
        m.insert("quazi.panic.unwind", 70);
        m
    });
    INTRINSIC_MAP.get(name).copied()
}

fn intrinsic_id(attr: &crate::parser::ast::Attribute) -> Option<u16> {
    let name = attr
        .args
        .first()
        .and_then(|a| match a {
            crate::parser::ast::AttrArg::Positional(crate::parser::ast::AttrVal::Str(s)) => {
                Some(s.as_str())
            }
            _ => None,
        })
        .unwrap_or("");
    intrinsic_id_by_name(name)
}

fn api_symbol(attr: &crate::parser::ast::Attribute) -> Option<String> {
    attr.args.first().and_then(|a| match a {
        crate::parser::ast::AttrArg::Positional(crate::parser::ast::AttrVal::Str(s)) => {
            Some(s.clone())
        }
        _ => None,
    })
}

fn cfg_condition_matches(attr: &crate::parser::ast::Attribute) -> bool {
    use crate::parser::ast::{AttrArg, AttrVal};
    for arg in &attr.args {
        match arg {
            AttrArg::KeyValue(key, AttrVal::Str(val)) if key == "target_os" => {
                return val.as_str() == std::env::consts::OS;
            }
            AttrArg::KeyValue(key, AttrVal::Str(val)) if key == "target_arch" => {
                return val.as_str() == std::env::consts::ARCH;
            }
            AttrArg::KeyValue(key, AttrVal::Str(val)) if key == "target_family" => {
                return Some(val.as_str())
                    == crate::semantic::target_family(std::env::consts::OS);
            }
            AttrArg::KeyValue(key, AttrVal::Str(val)) if key == "target_abi" => {
                #[cfg(target_os = "windows")]
                let host_abi = "win64";
                #[cfg(not(target_os = "windows"))]
                let host_abi = "sysv";
                return val.as_str() == host_abi;
            }
            _ => {}
        }
    }
    true // unknown condition — include unconditionally
}

/// Check whether an item's @cfg attributes (if any) evaluate to true on this host.
fn item_cfg_active(attributes: &[crate::parser::ast::Attribute]) -> bool {
    for attr in attributes {
        if attr.name == "cfg" && !cfg_condition_matches(attr) {
            return false;
        }
    }
    true
}

fn encode_generated_callable_owner(name: &str) -> String {
    use std::fmt::Write;

    let mut encoded = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() {
            encoded.push(char::from(byte));
        } else {
            write!(&mut encoded, "_{byte:02x}").expect("writing to a String cannot fail");
        }
    }
    encoded
}

fn export_adapter_name(function_name: &str) -> String {
    format!(
        "__quazi_export_adapter_{}_abi",
        encode_generated_callable_owner(function_name)
    )
}

fn last_path_segment(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Insert the last path segment of every named type `ty` mentions.
fn collect_type_name_segments(ty: &TypeKind, names: &mut HashSet<String>) {
    match ty {
        TypeKind::Named { name, type_args } => {
            names.insert(last_path_segment(name).to_string());
            for argument in type_args {
                collect_type_name_segments(&argument.node, names);
            }
        }
        TypeKind::Array { elem_ty: inner, .. }
        | TypeKind::FlexibleArray { elem_ty: inner }
        | TypeKind::Slice { elem_ty: inner }
        | TypeKind::Ref { inner }
        | TypeKind::MutRef { inner }
        | TypeKind::RawPtr { inner, .. } => collect_type_name_segments(&inner.node, names),
        TypeKind::Fn { params, return_ty } | TypeKind::CFn { params, return_ty } => {
            for param in params {
                collect_type_name_segments(&param.node, names);
            }
            collect_type_name_segments(&return_ty.node, names);
        }
        _ => {}
    }
}

fn collect_destructor_roots(program: &Program) -> HashSet<String> {
    let mut roots = HashSet::new();
    for item in &program.items {
        match &item.node {
            ItemKind::Fn { name, .. } if name == "free" => {
                roots.insert(name.clone());
            }
            ItemKind::Impl {
                for_ty, methods, ..
            } => {
                let type_name = type_kind_base_name(&for_ty.node);
                for method in methods {
                    if let ItemKind::Fn { name, .. } = &method.node
                        && name == "free"
                    {
                        roots.insert(format!("{}.{}", type_name, name));
                    }
                }
            }
            _ => {}
        }
    }
    roots
}

/// Recursively collect all `ExprKind::Ident` names from an expression tree.
fn collect_idents(expr: &Expr, names: &mut Vec<String>) {
    match &expr.node {
        ExprKind::Ident(name) => names.push(name.clone()),
        // Placeholders of a string literal read values too (D-020).
        ExprKind::Literal(Literal::String(_)) => {
            if let Some(expanded) =
                crate::parser::format::expand_format_call_args(std::slice::from_ref(expr))
            {
                for argument in &expanded.args {
                    collect_idents(argument, names);
                }
            }
        }
        ExprKind::Literal(_) => {}
        ExprKind::Group(inner) | ExprKind::Spread(inner) => collect_idents(inner, names),
        ExprKind::Unary { expr: inner, .. } => collect_idents(inner, names),
        ExprKind::Cast { expr: inner, .. } => collect_idents(inner, names),
        ExprKind::Binary { left, right, .. } => {
            collect_idents(left, names);
            collect_idents(right, names);
        }
        ExprKind::Assign { target, value, .. } => {
            collect_idents(target, names);
            collect_idents(value, names);
        }
        ExprKind::Call {
            callee,
            args,
            named_args,
            ..
        } => {
            collect_idents(callee, names);
            for a in args {
                collect_idents(a, names);
            }
            for (_, a) in named_args {
                collect_idents(a, names);
            }
        }
        ExprKind::Field { object, .. } => collect_idents(object, names),
        ExprKind::StructInit { fields, .. } => {
            for (_, f) in fields {
                collect_idents(f, names);
            }
        }
        ExprKind::MethodCall {
            object,
            args,
            named_args,
            ..
        } => {
            collect_idents(object, names);
            for a in args {
                collect_idents(a, names);
            }
            for (_, a) in named_args {
                collect_idents(a, names);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_idents(scrutinee, names);
            for arm in arms {
                let mut arm_names = Vec::new();
                collect_idents(&arm.expr, &mut arm_names);
                if let Some(g) = &arm.guard {
                    collect_idents(g, &mut arm_names);
                }
                let bindings = crate::parser::ast::pattern_all_bindings(&arm.pattern);
                arm_names.retain(|name| !bindings.contains(name));
                names.extend(arm_names);
            }
        }
        ExprKind::CompoundAssign { target, value, .. } => {
            collect_idents(target, names);
            collect_idents(value, names);
        }
        ExprKind::IncDec { expr: inner, .. } => collect_idents(inner, names),
        ExprKind::ArrayLit(elems) => {
            for e in elems {
                collect_idents(e, names);
            }
        }
        ExprKind::Index { object, indices } => {
            collect_idents(object, names);
            for i in indices {
                collect_idents(i, names);
            }
        }
        ExprKind::Try { expr: inner } => collect_idents(inner, names),
        ExprKind::Closure { params, body, .. } => {
            let mut nested_names = Vec::new();
            collect_idents(body, &mut nested_names);
            nested_names.retain(|name| !params.contains(name));
            names.extend(nested_names);
        }
    }
}

fn is_comparison(op: &BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::Lt
            | BinOpKind::LtEq
            | BinOpKind::Gt
            | BinOpKind::GtEq
            | BinOpKind::EqEq
            | BinOpKind::NotEq
    )
}

fn is_ordered_comparison(op: &BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::Lt | BinOpKind::LtEq | BinOpKind::Gt | BinOpKind::GtEq
    )
}

/// Conditional jump opcode that fires when the comparison is TRUE.
fn direct_cmp(op: &BinOpKind) -> Opcode {
    match op {
        BinOpKind::Lt => Opcode::Jl,
        BinOpKind::LtEq => Opcode::Jle,
        BinOpKind::Gt => Opcode::Jg,
        BinOpKind::GtEq => Opcode::Jge,
        BinOpKind::EqEq => Opcode::Je,
        BinOpKind::NotEq => Opcode::Jne,
        _ => Opcode::Jnz,
    }
}

/// Conditional jump opcode that fires when the comparison is FALSE (negated).
fn negate_cmp(op: &BinOpKind) -> Opcode {
    match op {
        BinOpKind::Lt => Opcode::Jge,
        BinOpKind::LtEq => Opcode::Jg,
        BinOpKind::Gt => Opcode::Jle,
        BinOpKind::GtEq => Opcode::Jl,
        BinOpKind::EqEq => Opcode::Jne,
        BinOpKind::NotEq => Opcode::Je,
        _ => Opcode::Jz,
    }
}

fn type_kind_base_name(ty: &TypeKind) -> String {
    match ty {
        TypeKind::Named { name, .. } => name.clone(),
        TypeKind::Int8 => "i8".to_string(),
        TypeKind::Int16 => "i16".to_string(),
        TypeKind::Int32 => "i32".to_string(),
        TypeKind::Int64 => "i64".to_string(),
        TypeKind::Uint8 => "u8".to_string(),
        TypeKind::Uint16 => "u16".to_string(),
        TypeKind::Uint32 => "u32".to_string(),
        TypeKind::Uint64 => "u64".to_string(),
        TypeKind::Isize => "isize".to_string(),
        TypeKind::Usize => "usize".to_string(),
        TypeKind::Float16 => "f16".to_string(),
        TypeKind::Float32 => "f32".to_string(),
        TypeKind::Float64 => "f64".to_string(),
        TypeKind::Bool => "bool".to_string(),
        TypeKind::Str => "str".to_string(),
        TypeKind::Bytes => "bytes".to_string(),
        TypeKind::CFn { .. } => "C fn".to_string(),
        TypeKind::Ref { inner } | TypeKind::MutRef { inner } => type_kind_base_name(&inner.node),
        TypeKind::RawPtr { inner, .. } => type_kind_base_name(&inner.node),
        other => format!("{}", other),
    }
}

/// Checked integer operations (`emit_overflow_checked`).
#[derive(Clone, Copy)]
enum OverflowOp {
    Add,
    Sub,
    Mul,
    /// `0 - value`.
    Negate,
}

/// The numeric representation classes that `as` converts between.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NumericKind {
    Integer { bits: u32, signed: bool },
    /// f32 values are carried in f64 slots; `single` marks the f32 target.
    Float { single: bool },
}

impl NumericKind {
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
            TypeKind::Float32 => return Some(Self::Float { single: true }),
            TypeKind::Float64 => return Some(Self::Float { single: false }),
            _ => return None,
        };
        Some(Self::Integer { bits, signed })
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

/// Structural equality comparison for TypeKind (no PartialEq derive available).
fn types_equal(a: &TypeKind, b: &TypeKind) -> bool {
    use TypeKind::*;
    match (a, b) {
        (Int8, Int8) | (Int16, Int16) | (Int32, Int32) | (Int64, Int64) => true,
        (Uint8, Uint8) | (Uint16, Uint16) | (Uint32, Uint32) | (Uint64, Uint64) => true,
        (Isize, Isize) | (Usize, Usize) => true,
        (Float16, Float16) | (Float32, Float32) | (Float64, Float64) => true,
        (Bool, Bool) | (Str, Str) | (Bytes, Bytes) | (Void, Void) | (Never, Never) => {
            true
        }
        (
            Named {
                name: n1,
                type_args: a1,
            },
            Named {
                name: n2,
                type_args: a2,
            },
        ) => {
            n1 == n2
                && a1.len() == a2.len()
                && a1
                    .iter()
                    .zip(a2)
                    .all(|(t1, t2)| types_equal(&t1.node, &t2.node))
        }
        (Ref { inner: i1 }, Ref { inner: i2 }) | (MutRef { inner: i1 }, MutRef { inner: i2 }) => {
            types_equal(&i1.node, &i2.node)
        }
        (Dyn { trait_name: t1 }, Dyn { trait_name: t2 }) => t1 == t2,
        (RawPtr { inner: i1, .. }, RawPtr { inner: i2, .. }) => types_equal(&i1.node, &i2.node),
        (
            Array {
                elem_ty: e1,
                len: l1,
            },
            Array {
                elem_ty: e2,
                len: l2,
            },
        ) => l1 == l2 && types_equal(&e1.node, &e2.node),
        (Slice { elem_ty: e1 }, Slice { elem_ty: e2 }) => types_equal(&e1.node, &e2.node),
        (
            Fn {
                params: p1,
                return_ty: r1,
            },
            Fn {
                params: p2,
                return_ty: r2,
            },
        )
        | (
            CFn {
                params: p1,
                return_ty: r1,
            },
            CFn {
                params: p2,
                return_ty: r2,
            },
        ) => {
            p1.len() == p2.len()
                && p1
                    .iter()
                    .zip(p2)
                    .all(|(t1, t2)| types_equal(&t1.node, &t2.node))
                && types_equal(&r1.node, &r2.node)
        }
        _ => false,
    }
}

fn types_equal_slice(a: &[TypeKind], b: &[TypeKind]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(t1, t2)| types_equal(t1, t2))
}

/// Unlike declared generic capabilities, actual ownership needs a concrete
/// nominal identity. Fixed arrays inherit this proof from their element type.
fn actual_type_owns(
    ty: &TypeKind,
    bound_names: &HashSet<String>,
    substitution: &HashMap<String, TypeKind>,
    nominal_exists: &impl Fn(&str) -> bool,
) -> bool {
    match ty {
        TypeKind::Named { name, type_args } => {
            let unresolved_binder = type_args.is_empty()
                && (matches!(substitution.get(name), Some(TypeKind::Named { name: replacement, type_args })
                    if replacement == name && type_args.is_empty())
                    || (bound_names.contains(name) && !substitution.contains_key(name)));
            !unresolved_binder && nominal_exists(name)
        }
        TypeKind::Array { elem_ty, .. } => {
            actual_type_owns(&elem_ty.node, bound_names, substitution, nominal_exists)
        }
        _ => crate::runtime_layout::runtime_move_kind(ty) == crate::runtime_layout::MoveKind::Owned,
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Lexer;
    use crate::parser::Parser;
    use crate::semantic::{Analyzer, SourceFile};

    fn parsed_named_arguments(source: &str) -> (Vec<Expr>, Vec<(String, Expr)>) {
        let program = Parser::new(Lexer::new(source).tokenize()).parse().unwrap();
        let ItemKind::Fn {
            body: Some(body), ..
        } = &program.items[0].node
        else {
            panic!("function");
        };
        let StmtKind::Return(Some(expression)) = &body.stmts[0].node else {
            panic!("return call");
        };
        let ExprKind::Call {
            args, named_args, ..
        } = &expression.node
        else {
            panic!("call");
        };
        (args.clone(), named_args.clone())
    }

    /// Shared destruction called only from cleanup pads (D-041).
    fn is_pad_glue(chunk: &Chunk) -> bool {
        super::is_pad_drop_glue(&chunk.name)
    }

    /// A chunk's code without its cleanup pads (D-041), which repeat drops
    /// that run only during an isolated panic.
    fn body_code(chunk: &Chunk) -> &[crate::bytecode::Instruction] {
        let end = chunk
            .code
            .iter()
            .position(|instruction| instruction.opcode == Opcode::PadBegin as u8)
            .unwrap_or(chunk.code.len());
        &chunk.code[..end]
    }

    #[test]
    fn named_arguments_keep_all_variadic_actuals_in_slot_order() {
        let (positional, named) =
            parsed_named_arguments("fn main() i32 { ret target(10, 20, 30, tail = 40); }");
        let slots = Some(vec![
            (OwnershipArgumentRole::Positional(0), Some(0)),
            (OwnershipArgumentRole::Positional(1), Some(1)),
            (OwnershipArgumentRole::Positional(2), Some(1)),
            (OwnershipArgumentRole::Named("tail".into()), Some(1)),
        ]);
        let ordered = order_named_arguments(Some(&slots), &positional, &named).unwrap();
        let values = ordered
            .iter()
            .map(|expression| match expression.node {
                ExprKind::Literal(Literal::Int(value)) => value,
                _ => panic!("integer actual"),
            })
            .collect::<Vec<_>>();
        assert_eq!(values, [10, 20, 30, 40]);
    }

    #[test]
    fn named_arguments_skip_receiver_slot_without_short_name_lookup() {
        let (positional, named) =
            parsed_named_arguments("fn main() i32 { ret target(second = 2, first = 1); }");
        let slots = Some(vec![
            (OwnershipArgumentRole::Receiver, Some(0)),
            (OwnershipArgumentRole::Named("second".into()), Some(2)),
            (OwnershipArgumentRole::Named("first".into()), Some(1)),
        ]);
        let ordered = order_named_arguments(Some(&slots), &positional, &named).unwrap();
        assert!(matches!(
            ordered[0].node,
            ExprKind::Literal(Literal::Int(1))
        ));
        assert!(matches!(
            ordered[1].node,
            ExprKind::Literal(Literal::Int(2))
        ));
    }

    #[test]
    fn named_arguments_reject_missing_ambiguous_and_incomplete_slot_evidence() {
        let (positional, named) =
            parsed_named_arguments("fn main() i32 { ret target(value = 1); }");
        for slots in [
            None,
            Some(vec![]),
            Some(vec![(OwnershipArgumentRole::Named("value".into()), None)]),
            Some(vec![(
                OwnershipArgumentRole::Named("other".into()),
                Some(0),
            )]),
        ] {
            assert!(order_named_arguments(Some(&slots), &positional, &named).is_err());
        }
        assert!(order_named_arguments(None, &positional, &named).is_err());
        let source =
            "fn target(value: i32) i32 { ret value; } fn main() i32 { ret target(value = 1); }";
        let program = Parser::new(Lexer::new(source).tokenize()).parse().unwrap();
        let mut report = Analyzer::new().analyze_program(&program);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let mut conflicting = report
            .ownership_call_graph
            .iter()
            .find(|node| node.id.callable == "main")
            .unwrap()
            .clone();
        let site = &mut conflicting.calls[0];
        let key = (site.span.start, site.span.end);
        site.arguments.as_mut().unwrap().actuals[0].parameter_slot = Some(1);
        report.ownership_call_graph.push(conflicting);
        assert_eq!(named_call_slots(&report).get(&key), Some(&None));
        let error = Codegen::new(&report)
            .compile_program(&program, &[])
            .unwrap_err();
        assert!(
            error.contains("unambiguous resolved declaration-slot mapping"),
            "{error}"
        );
    }

    fn compile(src: &str) -> Vec<Chunk> {
        let tokens = Lexer::new(src).tokenize();
        let program = Parser::new(tokens).parse().expect("parse failed");
        let report = Analyzer::new().analyze_program(&program);
        assert!(
            report.errors.is_empty(),
            "semantic errors: {:?}",
            report.errors
        );
        Codegen::new(&report)
            .compile_program(&program, &[])
            .expect("code generation should succeed")
    }

    #[test]
    fn register_remapping_moves_a_jump_condition_in_r0() {
        let mut jump = ri16(Opcode::Jz, 0, 7);
        remap_instr_regs(&mut jump, |register| register + 5);
        assert_eq!(jump.ops[0], 5, "Jz r0 must follow its register when remapped");
        assert_eq!(jump.ri16().1, 7, "the jump target is not a register");
    }

    #[test]
    fn atomic_intrinsics_lower_to_dedicated_opcodes() {
        let chunks = compile(
            r#"
@intrinsic("quazi.atomic.add")
unsafe fn atomic_add(target: *i64, delta: i64) i64;
@intrinsic("quazi.atomic.cas")
unsafe fn atomic_cas(target: *i64, expected: i64, desired: i64) i64;
unsafe fn bump(target: *i64) i64 { ret atomic_add(target, 1) + atomic_cas(target, 1, 2); }
fn main() i32 { unsafe { bump(0); } ret 0; }
"#,
        );
        let opcodes = |name: &str| -> Vec<Option<Opcode>> {
            chunks
                .iter()
                .find(|chunk| chunk.name == name)
                .unwrap_or_else(|| panic!("missing chunk {name}"))
                .code
                .iter()
                .map(|instruction| instruction.opcode())
                .collect()
        };
        assert!(opcodes("atomic_add").contains(&Some(Opcode::AtomicAdd)));
        assert!(opcodes("atomic_cas").contains(&Some(Opcode::AtomicCas)));
    }

    // Constant propagation folds guards but deliberately leaves unreachable
    // instructions in the chunk. Count cleanup on reachable paths only.
    fn reachable_instructions(chunk: &Chunk) -> Vec<&crate::bytecode::instruction::Instruction> {
        let mut seen = vec![false; chunk.code.len()];
        let mut pending = vec![0];
        while let Some(index) = pending.pop() {
            if index >= chunk.code.len() || seen[index] {
                continue;
            }
            seen[index] = true;
            let instruction = &chunk.code[index];
            match instruction.opcode() {
                Some(Opcode::Ret | Opcode::Trap) => {}
                Some(Opcode::Jmp) => pending.push(instruction.ri16().1 as usize),
                Some(
                    Opcode::Je
                    | Opcode::Jne
                    | Opcode::Jl
                    | Opcode::Jle
                    | Opcode::Jg
                    | Opcode::Jge
                    | Opcode::Ja
                    | Opcode::Jb
                    | Opcode::Jz
                    | Opcode::Jnz,
                ) => {
                    pending.push(instruction.ri16().1 as usize);
                    pending.push(index + 1);
                }
                _ => pending.push(index + 1),
            }
        }
        chunk
            .code
            .iter()
            .zip(seen)
            .filter_map(|(instruction, reachable)| reachable.then_some(instruction))
            .collect()
    }

    fn compile_namespaced_module(module_src: &str, main_src: &str) -> Vec<Chunk> {
        let (program, source_files, report) = analyze_namespaced_module(module_src, main_src);
        assert!(
            report.errors.is_empty(),
            "semantic errors: {:?}",
            report.errors
        );
        Codegen::new(&report)
            .compile_program(&program, &source_files)
            .expect("code generation should succeed")
    }

    /// `main_src` importing `module_src` as the namespaced module `helpers`.
    fn analyze_namespaced_module(module_src: &str, main_src: &str) -> (Program, Vec<SourceFile>, SemanticReport) {
        let merged = format!("{module_src}\n{main_src}");
        let module_len = module_src.chars().count();
        let module_program = Parser::new(Lexer::new(module_src).tokenize())
            .parse()
            .unwrap();
        let type_imports: Vec<_> = module_program
            .items
            .iter()
            .filter_map(|item| {
                let name = match &item.node {
                    ItemKind::Struct {
                        name, public: true, ..
                    }
                    | ItemKind::Enum {
                        name, public: true, ..
                    }
                    | ItemKind::Trait {
                        name, public: true, ..
                    }
                    | ItemKind::TypeAlias {
                        name, public: true, ..
                    } => name,
                    _ => return None,
                };
                Some(crate::semantic::SourceTypeImport {
                    selector_span: Span::new(1, 1, module_len + 1, module_len + 1),
                    source_name: format!("helpers.{name}"),
                    target_path: "helpers.qz".into(),
                    target_name: name.clone(),
                })
            })
            .collect();
        let source_files = vec![
            SourceFile {
                path: "helpers.qz".to_string(),
                module_name: Some("helpers".to_string()),
                implicit_prelude: false,
                runtime_string: None,
                runtime_panic: None,
                type_imports: Vec::new(),
                start: 0,
                end: module_len,
                line_start: 1,
            },
            SourceFile {
                path: "main.qz".to_string(),
                module_name: None,
                implicit_prelude: false,
                runtime_string: None,
                runtime_panic: None,
                type_imports,
                start: module_len + 1,
                end: merged.chars().count(),
                line_start: module_src.lines().count() + 1,
            },
        ];
        let tokens = Lexer::new(&merged).tokenize();
        let program = Parser::new_with_source_files(tokens, &merged, source_files.clone())
            .parse()
            .expect("parse failed");
        let mut analyzer = Analyzer::new();
        analyzer.set_source_files(source_files.clone());
        analyzer.set_namespaced_paths(std::collections::HashSet::from(["helpers.qz".to_string()]));
        let report = analyzer.analyze_program(&program);
        (program, source_files, report)
    }

    const FOREIGN_DESTRUCTOR: &str = "@api(\"release_handle\") unsafe fn release_handle(handle: usize) void; struct Handle { raw: usize } impl Handle { fn free(self: Handle) void { unsafe { release_handle(self.raw); } } } struct Owner { inner: Handle } fn make() Owner { ret Owner { inner: Handle { raw: 1 } }; }";

    #[test]
    fn destructors_of_types_no_reachable_code_holds_are_not_compiled() {
        // An unused library type's destructor must not drag its foreign
        // symbols into every program.
        let chunks = compile(&format!("{FOREIGN_DESTRUCTOR} fn main() i32 {{ ret 0; }}"));
        assert!(!chunks.iter().any(|chunk| chunk.name == "Handle.free"));
    }

    #[test]
    fn destructors_of_specialization_type_arguments_are_compiled() {
        // The generic body only mentions `T`; the call site's value is void.
        let chunks = compile(&format!(
            "{FOREIGN_DESTRUCTOR} unsafe fn take[T](p: *u8) void {{ const q: *T = p as *T; const v: T = *q; }} @api(\"raw_source\") unsafe fn raw_source() *u8; fn main() i32 {{ unsafe {{ take[Handle](raw_source()); }} ret 0; }}"
        ));
        assert!(chunks.iter().any(|chunk| chunk.name == "Handle.free"));
    }

    #[test]
    fn destructors_of_fields_of_held_types_are_compiled() {
        let chunks = compile(&format!(
            "{FOREIGN_DESTRUCTOR} fn main() i32 {{ const owner: Owner = make(); ret 0; }}"
        ));
        assert!(chunks.iter().any(|chunk| chunk.name == "Handle.free"));
    }

    #[test]
    fn method_call_on_unit_variant_passes_the_variant_as_receiver() {
        // `Color.Red.name()` once lowered as a module call `Color.name()`
        // without its receiver and panicked while emitting arguments.
        let chunks = compile(
            "enum Color { Red, Green(i32) } impl Color { fn name(self: Color) i32 { ret match self { Color.Red: 1, Color.Green(_): 2 }; } } fn main() i32 { ret Color.Red.name(); }",
        );
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert!(
            main.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::CallArg as u8),
            "the receiver must be passed"
        );
    }

    #[test]
    fn explicit_custom_parse_method_keeps_its_receiver_capability() {
        let chunks = compile(
            "struct Parser {} impl Parser { fn parse[T](self: &Parser, value: i32) i32 { ret value; } } fn main() i32 { var parser = Parser {}; const view = &parser; ret view.parse[i32](7); }",
        );
        assert!(chunks.iter().any(|chunk| chunk.name == "main"));
    }

    #[test]
    fn consuming_custom_parse_cannot_borrow_a_shared_suffix_capability() {
        let source = "struct Parser { value: i32 } impl Parser { fn parse[T](self: Parser) i32 { ret self.value; } fn parse_i32(self: &Parser) i32 { ret self.value; } } fn borrowed(value: &Parser) i32 { ret value.parse[i32](); }";
        let program = Parser::new(Lexer::new(source).tokenize()).parse().unwrap();
        let report = Analyzer::new().analyze_program(&program);
        assert!(
            report.errors.iter().any(|error| error.code == "S07"),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn dynamic_root_discovery_preserves_lexical_generic_binders() {
        let source =
            "fn identity[T](value: T) T { ret value; } fn main() i32 { ret identity[i32](7); }";
        let program = Parser::new(Lexer::new(source).tokenize()).parse().unwrap();
        let mut report = Analyzer::new().analyze_program(&program);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        // Supply global alias metadata independently of declaration checking:
        // symbolic expression T belongs to identity's binder, not this alias.
        report.type_aliases.insert(
            "T".into(),
            (
                vec!["U".into()],
                TypeKind::Named {
                    name: "U".into(),
                    type_args: vec![],
                },
            ),
        );
        let chunks = Codegen::new(&report)
            .compile_program(&program, &[])
            .unwrap();
        assert!(chunks.iter().any(|chunk| chunk.name == "main"));
    }

    #[test]
    fn actual_owner_proof_rejects_symbolic_atoms_and_array_elements() {
        let binder = TypeKind::Named {
            name: "T".into(),
            type_args: Vec::new(),
        };
        let array = TypeKind::Array {
            elem_ty: Box::new(crate::parser::ast::Spanned {
                node: binder.clone(),
                span: Span::new(1, 1, 0, 0),
            }),
            len: 2,
        };
        // Even a real nominal type with this spelling cannot supply proof for
        // the protected binder or a retained T -> T symbolic specialization.
        for bound in [HashSet::new(), HashSet::from(["T".to_string()])] {
            let identity = HashMap::from([("T".to_string(), binder.clone())]);
            for ty in [&binder, &array] {
                assert!(!actual_type_owns(ty, &bound, &identity, &|_| true));
                assert!(!actual_type_owns(ty, &bound, &HashMap::new(), &|_| false));
            }
        }
        assert!(!actual_type_owns(
            &array,
            &HashSet::from(["T".into()]),
            &HashMap::new(),
            &|_| true
        ));
        let token = TypeKind::Named {
            name: "Token".into(),
            type_args: Vec::new(),
        };
        assert!(actual_type_owns(
            &token,
            &HashSet::new(),
            &HashMap::new(),
            &|name| name == "Token"
        ));
    }

    #[test]
    fn free_generic_calls_infer_arguments_including_closure_results() {
        let chunks = compile(
            r#"
fn id[T](x: T) T { x }
fn apply[T](f: fn() T) T { f() }
fn square(n: i64) i64 { n * n }
fn total() i64 {
    const n: i64 = 7;
    id(n) + apply(|| square(n))
}
fn main() i32 { ret total() as i32; }
"#,
        );
        let names: Vec<&str> = chunks.iter().map(|chunk| chunk.name.as_str()).collect();
        assert!(names.contains(&"id<i64>"), "{names:?}");
        assert!(names.contains(&"apply<i64>"), "{names:?}");
    }

    #[test]
    fn generic_storage_calls_transfer_actual_owned_arguments() {
        let chunks = compile(
            r#"
type T = *u8;
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }
@intrinsic("quazi.array.store")
unsafe fn store[T](base: *u8, index: usize, value: T) void;
unsafe fn insert[A](base: *u8, value: A) void { store(base, 0, value); }
unsafe fn invoke(base: *u8) void { insert[Token](base, Token { value: 7 }); }
"#,
        );
        let insert = chunks
            .iter()
            .find(|chunk| chunk.name == "insert<Token>")
            .unwrap();
        assert!(
            reachable_instructions(insert)
                .into_iter()
                .any(|instruction| {
                    instruction.opcode() == Some(Opcode::CallIdx)
                        && chunks[instruction.ri16().1 as usize].name == "store"
                })
        );
        assert!(
            !reachable_instructions(insert)
                .into_iter()
                .any(|instruction| {
                    instruction.opcode() == Some(Opcode::CallIdx)
                        && chunks[instruction.ri16().1 as usize].name == "Token.free"
                }),
            "the stored argument must not receive caller cleanup: {:?}",
            insert.code
        );
    }

    #[test]
    fn generic_scalar_and_borrow_calls_preserve_pending_owner_cleanup() {
        for invocation in [
            "scalar[i32](7)",
            "borrow[i32](&value)",
            "variadic[i32](7, 8, 9)",
            "fixed[i32]([7, 8])",
        ] {
            let source = format!(
                r#"
struct Token {{ value: i32 }}
impl Token {{
    fn free(self: Token) void {{}}
    fn observe(self: &Token, value: i32) i32 {{ ret self.value + value; }}
}}
fn make() Token {{ ret Token {{ value: 1 }}; }}
fn scalar[T](value: T) T {{ ret value; }}
fn borrow[T](value: &T) i32 {{ ret 7; }}
fn variadic[T](value: T, ...rest: T) T {{ ret value; }}
fn fixed[T](value: [T; 2]) i32 {{ ret 7; }}
fn main() void {{ const value: i32 = 7; make().observe({invocation}); }}
"#
            );
            let tokens = Lexer::new(&source).tokenize();
            let program = Parser::new(tokens).parse().unwrap();
            let mut report = Analyzer::new().analyze_program(&program);
            assert!(report.errors.is_empty(), "{:?}", report.errors);
            // Exercise source-call transfer without a concrete layout, as with
            // retained symbolic storage wrappers in enclosing specializations.
            report.fn_value_layouts.retain(|name, _| {
                !["scalar", "borrow", "variadic", "fixed"]
                    .iter()
                    .any(|base| name.starts_with(base))
            });
            let chunks = Codegen::new(&report)
                .compile_program(&program, &[])
                .unwrap();
            let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
            let observe = main
                .code
                .iter()
                .position(|instruction| {
                    instruction.opcode() == Some(Opcode::CallIdx)
                        && chunks[instruction.ri16().1 as usize].name == "Token.observe"
                })
                .unwrap();
            assert!(
                !main.code[..observe]
                    .iter()
                    .any(|instruction| { instruction.opcode() == Some(Opcode::Cmp) }),
                "{invocation} must not compare a plain argument against owner guards: {:?}",
                main.code
            );
            assert_eq!(
                body_code(main)
                    .iter()
                    .filter(|instruction| {
                        instruction.opcode() == Some(Opcode::CallIdx)
                            && chunks[instruction.ri16().1 as usize].name == "Token.free"
                    })
                    .count(),
                1,
                "{invocation} must retain the temporary receiver's cleanup"
            );
        }
    }

    #[test]
    fn borrowed_temporary_receiver_has_guarded_full_expression_cleanup() {
        let chunks = compile(
            r#"
struct Token { value: i32 }
impl Token {
    fn free(self: Token) void {}
    fn get(self: &Token) i32 { ret self.value; }
}
fn main() i32 { ret Token { value: 7 }.get(); }
"#,
        );
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert!(
            main.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::CallIdx as u8
                    && chunks
                        .get(instruction.ri16().1 as usize)
                        .is_some_and(|target| target.name == "Token.free")),
            "borrowed temporary receiver must call its consuming cleanup hook"
        );
        assert!(
            main.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::Je as u8),
            "temporary cleanup must be guarded by the initialized owner slot"
        );
    }

    #[test]
    fn skipped_and_selected_temporary_producers_compile_with_cleanup_guards() {
        let chunks = compile(
            r#"
struct Token { value: i32 }
impl Token {
    fn free(self: Token) void {}
    fn get(self: &Token) i32 { ret self.value; }
}
fn probe(flag: bool) i32 {
    if (flag && Token { value: 7 }.get() == 7) { ret 1; }
    ret (match flag { true: Token { value: 2 }, _: Token { value: 3 } }).get();
}
fn main() i32 { ret probe(false); }
"#,
        );
        let probe = chunks.iter().find(|chunk| chunk.name == "probe").unwrap();
        assert!(
            probe
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8
                    && chunks
                        .get(instruction.ri16().1 as usize)
                        .is_some_and(|target| target.name == "Token.free"))
                .count()
                >= 3,
            "every possible owned producer needs a guarded release path"
        );
        assert!(
            probe
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::Je as u8)
                .count()
                >= 3
        );
    }

    #[test]
    fn consuming_manual_hook_releases_storage_on_each_return_path() {
        let chunks = compile(
            r#"
struct Token { value: i32 }
impl Token {
    fn free(self: Token) void { if (self.value == 0) { ret; } }
}
fn main() void { const token = Token { value: 1 }; }
"#,
        );
        let hook = chunks
            .iter()
            .find(|chunk| chunk.name == "Token.free")
            .unwrap();
        assert_eq!(
            hook.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::Intrinsic as u8
                    && instruction.ri16().1 == 4)
                .count(),
            2,
            "each consuming hook return must release the aggregate storage once"
        );
    }

    #[test]
    fn sole_structural_field_return_releases_only_parent_storage() {
        let chunks = compile(
            r#"
struct Item { value: i32 }
impl Item { fn free(self: Item) void {} }
struct Parent { child: Item }
impl Parent { fn take(self: Parent) Item { ret self.child; } }
fn main() void { const parent = Parent { child: Item { value: 1 } }; const item = parent.take(); }
"#,
        );
        let take = chunks
            .iter()
            .find(|chunk| chunk.name == "Parent.take")
            .unwrap();
        assert_eq!(
            take.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::Intrinsic as u8
                    && instruction.ri16().1 == 4)
                .count(),
            1,
            "returning the sole child must still release the parent header"
        );
        assert!(
            take.code
                .iter()
                .all(|instruction| instruction.opcode != Opcode::CallIdx as u8),
            "the transferred child must not be destroyed by the parent"
        );
    }

    #[test]
    fn failed_later_argument_has_pending_owner_cleanup_before_return() {
        let chunks = compile(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }
fn make() Token { ret Token { value: 1 }; }
fn failure() Result[i32, i32] { ret Err(0); }
fn take(value: Token, number: i32) void {}
fn pending() Result[i32, i32] { take(make(), failure()?); ret Ok(1); }
fn main() void { pending(); }
"#,
        );
        let pending = chunks.iter().find(|chunk| chunk.name == "pending").unwrap();
        let failure_return = pending
            .code
            .iter()
            .position(|instruction| instruction.opcode == Opcode::Ret as u8)
            .unwrap();
        assert!(
            pending.code[..failure_return]
                .iter()
                .any(|instruction| instruction.opcode == Opcode::CallIdx as u8
                    && chunks
                        .get(instruction.ri16().1 as usize)
                        .is_some_and(|target| target.name == "Token.free")),
            "an earlier owned argument must be destroyed when a later argument returns through ?"
        );
    }

    #[test]
    fn display_argument_owner_is_destroyed_once_after_the_call() {
        let module = "pub fn format(template: str, ...args: str) String { ret String.wrap(template); }";
        let main = r#"
import fmt;
pub struct String { prefix: i32, data: str }
impl String {
    fn free(self: String) void {}
    pub fn wrap(data: str) String { ret String { prefix: 7, data: data }; }
}
fn make_text() String { ret String { prefix: 9, data: "owned" }; }
fn show(template: str, ...args: Display) void {}
fn main() void { show("{}", make_text()); }
"#;
        let merged = format!("{module}\n{main}");
        let files = vec![
            SourceFile {
                path: "fmt.qz".to_string(),
                module_name: Some("fmt".to_string()),
                implicit_prelude: false,
                runtime_string: None,
                runtime_panic: None,
                type_imports: Vec::new(),
                start: 0,
                end: module.len(),
                line_start: 1,
            },
            // Both files form the prelude package, so fmt.qz may spell the
            // public runtime String declared beside it.
            SourceFile {
                path: "main.qz".to_string(),
                module_name: None,
                implicit_prelude: true,
                runtime_string: Some("String".to_string()),
                runtime_panic: None,
                type_imports: Vec::new(),
                start: module.len() + 1,
                end: merged.len(),
                line_start: 2,
            },
        ];
        let program =
            Parser::new_with_source_files(Lexer::new(&merged).tokenize(), &merged, files.clone())
                .parse()
                .unwrap();
        let mut analyzer = Analyzer::new();
        analyzer.set_source_files(files.clone());
        analyzer.set_namespaced_paths(HashSet::from(["fmt.qz".to_string()]));
        let mut report = analyzer.analyze_program(&program);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let proof = report
            .checked_string_abi
            .take()
            .expect("selected runtime String proof");
        assert_eq!(proof.data_offset, 8);
        let error = Codegen::new(&report)
            .compile_program(&program, &files)
            .unwrap_err();
        assert!(
            error.contains("checked runtime String representation")
                || error.contains("unsupported implicit display"),
            "{error}"
        );
        report.checked_string_abi = Some(proof);
        let chunks = Codegen::new(&report)
            .compile_program(&program, &files)
            .unwrap();
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert_eq!(
            body_code(main)
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8
                    && chunks
                        .get(instruction.ri16().1 as usize)
                        .is_some_and(|target| target.name == "String.free"))
                .count(),
            1,
            "the source argument owner is destroyed once; the callee formats, so no formatter owner is injected (D-024)"
        );
    }

    #[test]
    fn implicit_display_rejects_unproved_pointer_representations() {
        let source = r#"struct Owner { value: i32 }
fn show(template: str, ...args: Display) void {}
fn main() void { show("{}", 1); }"#;
        let program = Parser::new(Lexer::new(source).tokenize()).parse().unwrap();
        let report = Analyzer::new().analyze_program(&program);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let start = source.rfind('1').unwrap();
        let span = Span::new(3, 27, start, start + 1);
        let owner = TypeKind::Named {
            name: "Owner".to_string(),
            type_args: vec![],
        };
        let view = |ty| Box::new(Spanned::new(ty, span));
        for ty in [
            owner.clone(),
            TypeKind::Named {
                name: "Unknown".to_string(),
                type_args: vec![],
            },
            TypeKind::Ref {
                inner: view(owner.clone()),
            },
            TypeKind::MutRef { inner: view(owner) },
            TypeKind::RawPtr {
                inner: view(TypeKind::Uint8),
                exclusive: false,
            },
            TypeKind::Ref {
                inner: view(TypeKind::Ref {
                    inner: view(TypeKind::Int32),
                }),
            },
        ] {
            // Deliberately challenge the consumer with a bad annotation even
            // when source semantic checks would already reject the operand.
            let mut generator = Codegen::new(&report);
            generator.type_map.insert((start, start + 1), ty.clone());
            let error = generator.compile_program(&program, &[]).unwrap_err();
            assert!(
                error.contains("unsupported implicit display"),
                "{ty:?}: {error}"
            );
        }
    }

    #[test]
    fn implicit_display_rejects_slice_views() {
        let source = r#"fn show(template: str, ...args: Display) void {}
fn main() void { show("{}", [1, 2]); }"#;
        let program = Parser::new(Lexer::new(source).tokenize()).parse().unwrap();
        let report = Analyzer::new().analyze_program(&program);
        let start = source.rfind("[1, 2]").unwrap();
        let mut generator = Codegen::new(&report);
        generator.type_map.insert(
            (start, start + 6),
            TypeKind::Slice {
                elem_ty: Box::new(Spanned::new(
                    TypeKind::Int32,
                    Span::new(2, 27, start, start + 6),
                )),
            },
        );
        let error = generator.compile_program(&program, &[]).unwrap_err();
        assert!(error.contains("unsupported implicit display"), "{error}");
    }

    #[test]
    fn simple_add_function_emits_add_and_ret() {
        let chunks = compile("fn add(a: i32, b: i32) i32 { ret a + b; }");
        assert_eq!(chunks.len(), 1);
        let chunk = &chunks[0];
        assert_eq!(chunk.name, "add");
        assert!(
            chunk.code.iter().any(|i| i.opcode == Opcode::Add as u8),
            "expected Add instruction"
        );
        assert_eq!(chunk.code.last().unwrap().opcode, Opcode::Ret as u8);
    }

    #[test]
    fn fixed_array_arguments_and_results_use_the_register_block_abi() {
        let chunks = compile(
            r#"
fn identity(values: [i64; 3]) [i64; 3] {
    ret values;
}

fn main() i32 {
    const values = identity([1, 2, 3]);
    ret values[1] as i32;
}
"#,
        );
        let identity = chunks
            .iter()
            .find(|chunk| chunk.name == "identity")
            .expect("identity chunk");
        assert_eq!(
            identity.param_count, 4,
            "sret pointer plus three value slots"
        );
        assert_eq!(identity.code.last().map(|instr| instr.flags), Some(3));

        let main = chunks
            .iter()
            .find(|chunk| chunk.name == "main")
            .expect("main chunk");
        assert!(
            main.code
                .iter()
                .any(|instr| { instr.opcode == Opcode::CallIdx as u8 && instr.flags == 3 })
        );
    }

    #[test]
    fn reference_type_argument_does_not_become_an_owned_trait_object() {
        // Batch 1 review: `[x, a]` of `a: T` with `T = &K` built the `&dyn`
        // layout of a borrowed argument as an owned trait object (SIGILL).
        let source = r#"
trait Run { fn run(self: &Self) i64; }
struct K { a: i64 }
impl Run for K { fn run(self: &K) i64 { ret self.a; } }
fn both[T: Run](a: T, x: dyn Run) [dyn Run; 2] { ret [x, a]; }
fn one[T: Run](a: T) dyn Run { ret a; }
fn main() i32 {
    const k = K { a: 32 };
    const x: dyn Run = K { a: 1 };
    const d = both(&k, x);
    const e = one(&k);
    ret 0;
}
"#;
        let program = Parser::new(Lexer::new(source).tokenize())
            .parse()
            .expect("parse failed");
        let report = Analyzer::new().analyze_program(&program);
        for specialization in ["both<_K>", "one<_K>"] {
            assert!(
                report.errors.iter().any(|error| error.code == "S01"
                    && error
                        .message
                        .contains(&format!("specialization `{specialization}`: expected `dyn Run`, got `&K`"))),
                "unexpected semantic errors: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn missing_generic_specialization_is_a_codegen_error() {
        let source = r#"
fn identity[T](value: T) T {
    ret value;
}

fn main() i32 {
    ret identity[i32](7);
}
"#;
        let program = Parser::new(Lexer::new(source).tokenize())
            .parse()
            .expect("parse failed");
        let mut report = Analyzer::new().analyze_program(&program);
        assert!(
            report.errors.is_empty(),
            "semantic errors: {:?}",
            report.errors
        );
        report.monomorphizations.clear();

        let error = Codegen::new(&report)
            .compile_program(&program, &[])
            .expect_err("missing specialization must not fall back to its template");
        assert!(
            error.contains("required specialization `identity<i32>` is missing"),
            "unexpected codegen error: {error}"
        );
    }

    #[test]
    fn generic_impl_specializations_include_transitive_method_calls() {
        let chunks = compile(
            r#"
struct Wrapper[T] { value: T, }

impl Wrapper[T] {
    fn inner(self: Wrapper[T]) T { ret self.value; }
    fn outer(self: Wrapper[T]) T { ret self.inner(); }
}

fn main() i32 {
    const value: Wrapper[i32] = Wrapper { value: 7 };
    ret value.outer();
}
"#,
        );
        assert!(
            chunks
                .iter()
                .any(|chunk| chunk.name == "Wrapper.outer<i32>"),
            "outer specialization was not emitted"
        );
        assert!(
            chunks
                .iter()
                .any(|chunk| chunk.name == "Wrapper.inner<i32>"),
            "transitive inner specialization was not emitted"
        );
    }

    #[test]
    fn bounded_struct_specializations_call_concrete_sibling_constructors() {
        let chunks = compile(
            r#"
trait Source { fn pull(self: &Self!) i32; }
struct Counter { n: i32, }
impl Source for Counter { fn pull(self: &Counter!) i32 { self.n = self.n + 1; ret self.n; } }
struct Wrap[R: Source] { inner: R, calls: i32, }
impl Wrap[R] {
    fn new(inner: R) Wrap[R] { ret Wrap.with(inner, 0); }
    fn with(inner: R, calls: i32) Wrap[R] { ret Wrap { inner: inner, calls: calls }; }
    fn pull_twice(self: &Wrap[R]!) i32 { ret self.inner.pull() + self.inner.pull(); }
}
fn main() i32 {
    var wrap = Wrap.new(Counter { n: 0 });
    ret wrap.pull_twice();
}
"#,
        );
        let constructor = chunks
            .iter()
            .find(|chunk| chunk.name == "Wrap.new<Counter>")
            .expect("concrete constructor");
        assert!(
            reachable_instructions(constructor).into_iter().any(|instruction| {
                instruction.opcode() == Some(Opcode::CallIdx)
                    && chunks[instruction.ri16().1 as usize].name == "Wrap.with<Counter>"
            }),
            "the specialized constructor must call its concrete sibling: {:?}",
            constructor.code
        );
        assert!(
            !chunks.iter().any(|chunk| chunk.name.ends_with("<R>")),
            "symbolic specializations of a bounded struct must not be compiled"
        );
    }

    #[test]
    fn codegen_rejects_invalid_aliases_in_raw_reports() {
        let program = Parser::new(Lexer::new("fn main() void {}").tokenize())
            .parse()
            .unwrap();
        for target in [
            TypeKind::Named {
                name: "Bad".to_string(),
                type_args: vec![],
            },
            TypeKind::Named {
                name: "Id".to_string(),
                type_args: vec![],
            },
        ] {
            let mut report = Analyzer::new().analyze_program(&program);
            report.type_aliases.insert(
                "Id".to_string(),
                (
                    vec!["T".to_string()],
                    TypeKind::Named {
                        name: "T".to_string(),
                        type_args: vec![],
                    },
                ),
            );
            report
                .type_aliases
                .insert("Bad".to_string(), (vec![], target));
            let error = Codegen::new(&report)
                .compile_program(&program, &[])
                .expect_err("raw report must not bypass checked aliases");
            assert!(
                error.contains("cyclic type alias") || error.contains("expects 1 type argument"),
                "{error}"
            );
        }
    }

    #[test]
    fn codegen_resolves_nested_aliases_under_generic_binders() {
        let chunks = compile(
            "type T = u32; type Id[T] = T; fn identity[T](value: Id[T]) T { ret value; } fn main() i32 { ret identity[i32](7); }",
        );
        assert!(chunks.iter().any(|chunk| chunk.name == "identity<i32>"));
    }

    #[test]
    fn generic_specializations_match_resolved_type_aliases() {
        let chunks = compile(
            r#"
type Word = u32;

fn inner[T](value: T) T { ret value; }
fn outer[T](value: T) T { ret inner[T](value); }

fn main() void { outer[Word](7); }
"#,
        );
        assert!(
            chunks.iter().any(|chunk| chunk.name == "inner<u32>"),
            "transitive specialization must use the resolved concrete alias type"
        );
    }

    #[test]
    fn dynamic_vtable_units_survive_disk_cache_and_reenter_optimization() {
        let source = include_str!("../../prelude/tests/dynamic-vtable-layout.qz");
        let root = std::env::temp_dir().join(format!(
            "quazi-vtable-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let input = root.join("main.qz");
        std::fs::write(&input, source).unwrap();
        let path = input.to_string_lossy().into_owned();
        let source_files = vec![SourceFile {
            path: path.clone(),
            module_name: None,
            implicit_prelude: false,
            runtime_string: None,
            runtime_panic: None,
            type_imports: Vec::new(),
            start: 0,
            end: source.chars().count(),
            line_start: 1,
        }];
        let program = Parser::new(Lexer::new(source).tokenize()).parse().unwrap();
        let mut analyzer = Analyzer::new();
        analyzer.set_source_files(source_files.clone());
        let report = analyzer.analyze_program(&program);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        use sha2::Digest;
        let hashes = HashMap::from([(path, sha2::Sha256::digest(source.as_bytes()).into())]);
        let mut cold = Codegen::new(&report);
        cold.set_incremental_codegen(Vec::new(), hashes.clone());
        let chunks = cold.compile_program(&program, &source_files).unwrap();
        let snapshot = cold.incremental_codegen_snapshot();
        assert!(snapshot.iter().any(|unit| {
            unit.chunk
                .constants
                .iter()
                .any(|constant| matches!(constant, ConstPoolEntry::Vtable(_)))
        }));
        assert!(
            chunks
                .iter()
                .any(|chunk| chunk.name == "PortableCounter.z_read"),
            "inline candidate must remain addressable"
        );
        let qzi = crate::bytecode::serialize_qzi(&chunks).unwrap();
        let cache = root.join("incremental.qzc");
        crate::incremental::store(&cache, &[input], &hashes, &qzi, false, [9; 32], snapshot)
            .unwrap();
        assert!(crate::incremental::load(&cache).unwrap().is_some());
        let restored = crate::incremental::load_codegen_units(&cache, [9; 32], &hashes).unwrap();
        let mut warm = Codegen::new(&report);
        warm.set_incremental_codegen(restored, hashes);
        let warmed = warm.compile_program(&program, &source_files).unwrap();
        assert_eq!(warmed, chunks);
        assert!(warm.incremental_codegen_stats().restored > 0);
        super::super::vtable::validate_vtable_targets(&warmed).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reusable_units_reenter_whole_program_optimization() {
        let source =
            "fn helper(value: i32) i32 { ret value + 1; } fn main() i32 { ret helper(4); }";
        let program = Parser::new(Lexer::new(source).tokenize()).parse().unwrap();
        let mut analyzer = Analyzer::new();
        let source_files = vec![SourceFile {
            path: "cache-test.qz".to_string(),
            module_name: None,
            implicit_prelude: false,
            runtime_string: None,
            runtime_panic: None,
            type_imports: Vec::new(),
            start: 0,
            end: source.chars().count(),
            line_start: 1,
        }];
        analyzer.set_source_files(source_files.clone());
        let report = analyzer.analyze_program(&program);
        assert!(report.errors.is_empty());
        let hashes = HashMap::from([("cache-test.qz".to_string(), [3; 32])]);
        let mut cold = Codegen::new(&report);
        cold.set_incremental_codegen(Vec::new(), hashes.clone());
        let cold_chunks = cold.compile_program(&program, &source_files).unwrap();
        let snapshot = cold.incremental_codegen_snapshot().to_vec();
        assert!(!snapshot.is_empty());

        let mut warm = Codegen::new(&report);
        warm.set_incremental_codegen(snapshot, hashes);
        let warm_chunks = warm.compile_program(&program, &source_files).unwrap();
        assert_eq!(cold_chunks, warm_chunks);
        assert!(warm.incremental_codegen_stats().restored >= 1);
    }

    #[test]
    fn library_mode_keeps_public_api_closure_only() {
        let src = "pub fn api() i32 { ret helper(); } fn helper() i32 { ret 7; } fn unused() i32 { ret 9; }";
        let program = Parser::new(Lexer::new(src).tokenize())
            .parse()
            .expect("parse library");
        let report = Analyzer::new().analyze_program(&program);
        assert!(report.errors.is_empty());
        let mut codegen = Codegen::new(&report);
        codegen.retain_public_library_api(HashSet::new());
        let chunks = codegen
            .compile_program(&program, &[])
            .expect("compile library");
        let names: HashSet<&str> = chunks.iter().map(|chunk| chunk.name.as_str()).collect();
        assert_eq!(names, HashSet::from(["api"]));
    }

    #[test]
    fn layout_intrinsics_compile_to_specialized_constants() {
        let chunks = compile(
            r#"
@intrinsic("quazi.size_of")
unsafe fn size_of[T]() usize;

@intrinsic("quazi.align_of")
unsafe fn align_of[T]() usize;

fn main() i32 {
    unsafe {
        const byte_count: usize = size_of[[i32; 3]]();
        const alignment: usize = align_of[i32]();
        ret (byte_count + alignment) as i32;
    }
}
"#,
        );
        let size_of = chunks
            .iter()
            .find(|chunk| chunk.name.starts_with("size_of<"))
            .expect("size_of specialization");
        assert!(
            size_of
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::MovI as u8
                    && instruction.ri16() == (0, 24)),
            "size_of[[i32; 3]] must compile to 24 bytes: {:?}",
            size_of.code
        );
        let align_of = chunks
            .iter()
            .find(|chunk| chunk.name.starts_with("align_of<"))
            .expect("align_of specialization");
        assert!(
            align_of
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::MovI as u8
                    && instruction.ri16() == (0, 8)),
            "align_of[i32] must compile to 8 bytes: {:?}",
            align_of.code
        );
    }

    #[test]
    fn programs_without_main_compile_only_concrete_callables() {
        let chunks = compile(
            r#"
@intrinsic("quazi.malloc")
unsafe fn malloc(size: usize) *u8;

@intrinsic("quazi.size_of")
unsafe fn size_of[T]() usize;

struct Buffer[T] {
    ptr: *u8,
}

impl Buffer[T] {
    fn new() Buffer[T] {
        var buffer: Buffer[T] = Buffer { ptr: 0 };
        buffer.allocate();
        ret buffer;
    }
    fn allocate(self: &Buffer[T]!) void {
        var ptr: *u8;
        unsafe { ptr = malloc(size_of[T]()); }
        self.ptr = ptr;
    }
}

fn unused_buffer[T]() Buffer[T] { ret Buffer.new(); }

pub fn word_buffer() Buffer[i64] { ret Buffer.new(); }
"#,
        );
        let names: Vec<&str> = chunks.iter().map(|chunk| chunk.name.as_str()).collect();
        assert!(names.contains(&"word_buffer"), "{names:?}");
        assert!(
            names
                .iter()
                .any(|name| name.starts_with("Buffer.allocate<")),
            "a concrete caller instantiates the generic method: {names:?}"
        );
        assert!(
            !names
                .iter()
                .any(|name| name.ends_with("<T>") || *name == "unused_buffer"),
            "templates and symbolic specializations have no layout: {names:?}"
        );
    }

    #[test]
    fn layout_intrinsics_in_generic_methods_lower_at_concrete_call_sites() {
        let chunks = compile(
            r#"
@intrinsic("quazi.malloc")
unsafe fn malloc(size: usize) *u8;

@intrinsic("quazi.size_of")
unsafe fn size_of[T]() usize;

struct Buffer[T] {
    ptr: *u8,
}

impl Buffer[T] {
    fn new() Buffer[T] {
        var buffer: Buffer[T] = Buffer { ptr: 0 };
        buffer.allocate();
        ret buffer;
    }
    fn allocate(self: &Buffer[T]!) void {
        var ptr: *u8;
        unsafe { ptr = malloc(size_of[T]()); }
        self.ptr = ptr;
    }
}

fn main() i32 {
    var buffer: Buffer[i32] = Buffer.new();
    ret 0;
}
"#,
        );
        let allocate = chunks
            .iter()
            .find(|chunk| chunk.name == "Buffer.allocate<i32>")
            .expect("Buffer.allocate[i32] specialization");
        assert!(
            allocate.code.iter().any(|instruction| {
                instruction.opcode == Opcode::MovI as u8 && instruction.ri16().1 == 8
            }),
            "size_of[T] inside Buffer.allocate[i32] must lower to the concrete i32 size: {:?}",
            allocate.code
        );
        assert!(
            chunks.iter().all(|chunk| {
                !["size_of<T>", "layout.size_of<T>", "Buffer.allocate<T>"]
                    .contains(&chunk.name.as_str())
            }),
            "template-only layout-dependent chunks must not be emitted: {:?}",
            chunks.iter().map(|chunk| &chunk.name).collect::<Vec<_>>()
        );
    }

    /// Compile one source file, optionally marking `runtime_panic` as the
    /// prelude-selected panic declared in that file.
    fn compile_with_runtime_panic(source: &str, runtime_panic: Option<&str>) -> Vec<Chunk> {
        let source_files = vec![SourceFile {
            path: "runtime-panic.qz".to_string(),
            module_name: None,
            implicit_prelude: false,
            runtime_string: None,
            runtime_panic: runtime_panic.map(str::to_owned),
            type_imports: Vec::new(),
            start: 0,
            end: source.chars().count(),
            line_start: 1,
        }];
        let program = Parser::new(Lexer::new(source).tokenize()).parse().unwrap();
        let mut analyzer = Analyzer::new();
        analyzer.set_source_files(source_files.clone());
        let report = analyzer.analyze_program(&program);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        Codegen::new(&report)
            .compile_program(&program, &source_files)
            .expect("code generation should succeed")
    }

    fn carries_location_constant(chunk: &Chunk) -> bool {
        chunk.constants.iter().any(
            |constant| matches!(constant, ConstPoolEntry::Str(path) if path == "runtime-panic.qz"),
        )
    }

    #[test]
    fn only_the_selected_runtime_panic_receives_location_arguments() {
        let ordinary = "fn panic(first: i32, second: i32) i32 { ret second; }
                        fn main() i32 { ret panic(1, 7); }";
        let chunks = compile_with_runtime_panic(ordinary, None);
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert!(
            !carries_location_constant(main),
            "an ordinary function spelled `panic` must use normal dispatch"
        );

        let selected = "fn halt(msg: str, file: str, line: usize, ...args: str) void {}
                        fn panic(first: i32, second: i32) i32 { ret second; }
                        fn main() i32 { if panic(1, 7) != 7 { halt(\"bad\"); } ret 0; }";
        let chunks = compile_with_runtime_panic(selected, Some("halt"));
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert!(
            carries_location_constant(main),
            "the selected runtime panic receives the call-site file"
        );
        assert!(
            main.code
                .iter()
                .all(|instruction| instruction.opcode != Opcode::Trap as u8),
            "only language panics fall back to a trap"
        );
    }

    #[test]
    fn language_panics_reach_a_runtime_panic_selected_under_another_name() {
        let chunks = compile_with_runtime_panic(
            "fn halt(msg: str, file: str, line: usize, ...args: str) void {}
             fn divide(divisor: i32) i32 { ret 42 / divisor; }
             fn main() i32 { ret divide(2); }",
            Some("halt"),
        );
        assert!(
            chunks.iter().any(|chunk| chunk.name == "halt"),
            "a language panic keeps the selected runtime panic reachable"
        );
        let divide = chunks.iter().find(|chunk| chunk.name == "divide").unwrap();
        assert!(carries_location_constant(divide));
    }

    #[test]
    fn integer_division_emits_language_panic_guard() {
        let chunks = compile_with_runtime_panic(
            r#"fn panic(msg: str, file: str, line: usize, args: str, count: usize) void {
                   var first: i32 = 1;
                   var second: i32 = 2;
                   var third: i32 = first + second;
               }
               fn divide(divisor: i32) i32 { ret 42 / divisor; }
               fn main() i32 { ret divide(2); }"#,
            Some("panic"),
        );
        let main = chunks.iter().find(|chunk| chunk.name == "divide").unwrap();
        assert!(
            main.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::Jnz as u8),
            "integer division must branch around its zero panic path"
        );
        assert!(
            main.constants.iter().any(
                |constant| matches!(constant, ConstPoolEntry::Str(message) if message == "integer division by zero")
            ),
            "integer division must carry a useful panic message"
        );
    }

    #[test]
    fn floating_division_keeps_ieee_754_behavior() {
        let chunks = compile("fn divide(divisor: f64) f64 { ret 42.0 / divisor; }");
        let main = chunks.iter().find(|chunk| chunk.name == "divide").unwrap();
        let division = main
            .code
            .iter()
            .find(|instruction| instruction.opcode == Opcode::Div as u8)
            .expect("floating division instruction");
        assert_ne!(division.flags & FLOAT_FLAG, 0);
        assert!(
            main.code
                .iter()
                .all(|instruction| instruction.opcode != Opcode::Jnz as u8),
            "floating division must not receive an integer zero guard"
        );
    }

    #[test]
    fn floating_compound_division_keeps_float_lowering() {
        let chunks = compile(
            "fn divide(divisor: f64) f64 { var value: f64 = 42.0; value /= divisor; ret value; }",
        );
        let function = chunks.iter().find(|chunk| chunk.name == "divide").unwrap();
        let division = function
            .code
            .iter()
            .find(|instruction| instruction.opcode == Opcode::Div as u8)
            .expect("floating compound division instruction");
        assert_ne!(division.flags & FLOAT_FLAG, 0);
    }

    #[test]
    fn integer_division_without_prelude_keeps_hardware_trap() {
        let chunks = compile("fn divide(divisor: i32) i32 { ret 42 / divisor; }");
        let function = chunks.iter().find(|chunk| chunk.name == "divide").unwrap();
        assert!(
            function
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::Div as u8)
        );
    }

    #[test]
    fn owned_parameter_is_destroyed_on_fallthrough() {
        let chunks = compile(
            r#"struct Owned { value: i32 }
               impl Owned { fn free(self: Owned) void {} }
               fn take(value: Owned) void {}"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        assert_eq!(
            take.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "a by-value parameter must be destroyed at function fallthrough"
        );
    }

    #[test]
    fn structural_drop_cleans_acyclic_fields_in_reverse_declaration_order() {
        let chunks = compile(
            r#"
struct First { value: i32 }
struct Second { value: i32 }
struct Outer { first: First, second: Second }
impl First { fn free(self: First) void {} }
impl Second { fn free(self: Second) void {} }
fn take(value: Outer) void {}
"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        let field_offsets = take
            .code
            .iter()
            .filter(|instruction| instruction.opcode == Opcode::FieldLoad as u8)
            .map(|instruction| u16::from_le_bytes([instruction.ops[2], instruction.ops[3]]))
            .collect::<Vec<_>>();
        assert_eq!(
            field_offsets,
            vec![8, 0],
            "structural cleanup must load owned fields in reverse declaration order: {:?}",
            take.code
        );
        assert_eq!(
            take.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            2,
            "each owned field must receive exactly one terminal destructor call: {:?}",
            take.code
        );
    }

    #[test]
    fn consumed_receiver_return_preserves_only_the_returned_structural_field() {
        let chunks = compile(
            r#"
struct First { value: i32 }
struct Second { value: i32 }
struct Outer { first: First, second: Second }
impl First { fn free(self: First) void {} }
impl Second { fn free(self: Second) void {} }
impl Outer {
    fn take_second(self: Outer) Second { ret self.second; }
}
"#,
        );
        let take_second = chunks
            .iter()
            .find(|chunk| chunk.name == "Outer.take_second")
            .unwrap();
        let field_offsets = take_second
            .code
            .iter()
            .filter(|instruction| instruction.opcode == Opcode::FieldLoad as u8)
            .map(|instruction| u16::from_le_bytes([instruction.ops[2], instruction.ops[3]]))
            .collect::<Vec<_>>();
        assert_eq!(
            field_offsets,
            vec![8, 0],
            "the returned second field must not also be destroyed: {:?}",
            take_second.code
        );
        assert_eq!(
            take_second
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "only the retained first field should receive cleanup: {:?}",
            take_second.code
        );
    }

    #[test]
    fn consumed_receiver_return_filter_is_local_to_each_return_branch() {
        let chunks = compile(
            r#"
struct Item { value: i32 }
struct Outer { first: Item, second: Item }
impl Item { fn free(self: Item) void {} }
impl Outer {
    fn choose(self: Outer, first: bool) Item {
        if first { ret self.first; }
        ret self.second;
    }
}
"#,
        );
        let choose = chunks
            .iter()
            .find(|chunk| chunk.name == "Outer.choose")
            .unwrap();
        assert_eq!(
            choose
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            2,
            "each return must preserve only its own field: {:?}",
            choose.code
        );
    }

    #[test]
    fn receiver_field_return_keeps_generated_destructor_hooks_reachable() {
        let chunks = compile(
            r#"
struct Item { value: i32 }
struct Outer { item: Item, other: Item }
impl Item { fn free(self: Item) void {} }
impl Outer { fn take(self: Outer) Item { ret self.item; } }
fn main() void {
    var outer = Outer { item: Item { value: 1 }, other: Item { value: 2 } };
    const item = outer.take();
}
"#,
        );
        assert!(
            chunks.iter().any(|chunk| chunk.name == "Item.free"),
            "the structural cleanup hook must survive tree shaking"
        );
        let take = chunks
            .iter()
            .find(|chunk| chunk.name == "Outer.take")
            .unwrap();
        assert_eq!(
            take.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "receiver cleanup must retain the non-returned Item field: {:?}",
            take.code
        );
    }

    #[test]
    fn structural_drop_does_not_traverse_manual_destructor_fields() {
        let chunks = compile(
            r#"
struct Inner { value: i32 }
struct Outer { inner: Inner }
impl Inner { fn free(self: Inner) void {} }
impl Outer { fn free(self: Outer) void { self.inner.free(); } }
fn take(value: Outer) void {}
"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        assert_eq!(
            take.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "manual Outer.free must remain the sole cleanup route for its fields: {:?}",
            take.code
        );
        assert!(
            take.code
                .iter()
                .all(|instruction| instruction.opcode != Opcode::FieldLoad as u8),
            "automatic field traversal must be excluded when a manual hook exists: {:?}",
            take.code
        );
    }

    #[test]
    fn structural_drop_defers_generic_fields_until_specialized_glue_exists() {
        let chunks = compile(
            r#"
struct Holder[T] { value: T }
fn take(value: Holder[i32]) void {}
"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        assert!(
            take.code
                .iter()
                .all(|instruction| instruction.opcode != Opcode::FieldLoad as u8
                    && instruction.opcode != Opcode::CallIdx as u8),
            "generic fields require later specialization-aware drop glue: {:?}",
            take.code
        );
    }

    #[test]
    fn contiguous_element_contract_drops_owned_elements_before_releasing_storage() {
        let chunks = compile(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] { fn free(self: Buffer[T]) void {} }

fn take(value: Buffer[Token]) void {}
"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        assert!(
            take.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::ArrayLoad as u8),
            "owned elements must be loaded only into generated destruction glue: {:?}",
            take.code
        );
        assert!(
            take.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::Jle as u8),
            "generated glue must guard the reverse element loop: {:?}",
            take.code
        );
        assert_eq!(
            take.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            2,
            "each cleanup must call the element hook and the storage release hook: {:?}",
            take.code
        );
    }

    #[test]
    fn contiguous_element_contract_uses_the_declared_element_parameter() {
        let chunks = compile(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[Marker, T] { storage: *u8, count: usize }
impl Buffer[Marker, T] { fn free(self: Buffer[Marker, T]) void {} }

fn take(value: Buffer[i32, Token]) void {}
"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        assert!(
            take.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::ArrayLoad as u8),
            "the declared second type parameter must drive element cleanup: {:?}",
            take.code
        );
        assert_eq!(
            take.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            2,
            "cleanup must call the Token hook and Buffer release exactly once: {:?}",
            take.code
        );
    }

    #[test]
    fn contiguous_replacement_drops_the_previous_owned_element_before_store() {
        let chunks = compile(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] {
    fn free(self: Buffer[T]) void {}
    @contiguous_element_replace fn set(self: &Buffer[T]!, index: usize, value: T) void {}
}
fn update(buffer: &Buffer[Token]!, token: Token) void { buffer.set(0, token); }
"#,
        );
        let set = chunks
            .iter()
            .find(|chunk| chunk.name == "Buffer.set<Token>")
            .unwrap();
        let load = set
            .code
            .iter()
            .position(|instruction| instruction.opcode == Opcode::ArrayLoad as u8)
            .unwrap();
        let store = set
            .code
            .iter()
            .position(|instruction| instruction.opcode == Opcode::ArrayStore as u8)
            .unwrap();
        let drop = set
            .code
            .iter()
            .position(|instruction| instruction.opcode == Opcode::CallIdx as u8)
            .unwrap();
        assert!(
            load < drop && drop < store,
            "replacement must load, destroy, then store: {:?}",
            set.code
        );
        assert!(
            set.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::Jb as u8),
            "replacement must bounds-check before touching storage: {:?}",
            set.code
        );
    }

    #[test]
    fn contiguous_removal_transfers_the_element_and_shifts_without_destroying() {
        let chunks = compile(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }

@intrinsic("quazi.array.load")
unsafe fn raw_load[T](base: *u8, index: usize) T;

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] {
    fn free(self: Buffer[T]) void {}
    @contiguous_element_remove fn remove(self: &Buffer[T]!, index: usize) T { unsafe { ret raw_load(self.storage, index); } }
}
fn update(buffer: &Buffer[Token]!) Token { ret buffer.remove(0); }
"#,
        );
        let remove = chunks
            .iter()
            .find(|chunk| chunk.name == "Buffer.remove<Token>")
            .unwrap();
        let load = remove
            .code
            .iter()
            .position(|instruction| instruction.opcode == Opcode::ArrayLoad as u8)
            .unwrap();
        let store = remove
            .code
            .iter()
            .position(|instruction| instruction.opcode == Opcode::ArrayStore as u8)
            .unwrap();
        let length_store = remove
            .code
            .iter()
            .position(|instruction| instruction.opcode == Opcode::FieldStore as u8)
            .unwrap();
        assert!(
            load < store && store < length_store,
            "removal must load, shift, then shorten: {:?}",
            remove.code
        );
        assert!(
            remove
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::Jb as u8),
            "removal must bounds-check before touching storage: {:?}",
            remove.code
        );
        assert!(
            !remove
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::CallIdx as u8),
            "removal transfers the returned owner and must not destroy shifted slots: {:?}",
            remove.code
        );
        assert_ne!(
            remove.code[load].ops[0], 0,
            "the removed value must not overwrite the single-slot receiver before the length update: {:?}",
            remove.code
        );
        assert!(
            remove.code[length_store + 1..].iter().any(|instruction| {
                instruction.opcode == Opcode::Mov as u8
                    && instruction.ops[0] == 0
                    && instruction.ops[1] == remove.code[load].ops[0]
            }),
            "the removed value must enter r0 only after the length update: {:?}",
            remove.code
        );
    }

    #[test]
    fn contiguous_removal_preserves_multi_slot_element_layout() {
        let chunks = compile(
            r#"
@intrinsic("quazi.array.load")
unsafe fn raw_load[T](base: *u8, index: usize) T;

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] {
    fn free(self: Buffer[T]) void {}
    @contiguous_element_remove fn remove(self: &Buffer[T]!, index: usize) T { unsafe { ret raw_load(self.storage, index); } }
}
fn update(buffer: &Buffer[[i32; 3]]!) [i32; 3] { ret buffer.remove(0); }
"#,
        );
        let remove = chunks
            .iter()
            .find(|chunk| chunk.name.starts_with("Buffer.remove<"))
            .unwrap_or_else(|| {
                panic!(
                    "missing multi-slot removal specialization: {:?}",
                    chunks.iter().map(|chunk| &chunk.name).collect::<Vec<_>>()
                )
            });
        let loads = remove
            .code
            .iter()
            .filter(|instruction| instruction.opcode == Opcode::ArrayLoad as u8)
            .collect::<Vec<_>>();
        assert!(
            loads.iter().all(|instruction| instruction.flags == 3),
            "every load must preserve the three-slot element layout: {:?}",
            remove.code
        );
        assert!(
            remove
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::ArrayStore as u8)
                .all(|instruction| instruction.flags == 3),
            "every shift store must preserve the three-slot element layout: {:?}",
            remove.code
        );
        let length_store = remove
            .code
            .iter()
            .position(|instruction| instruction.opcode == Opcode::FieldStore as u8)
            .unwrap();
        let moves_after_length = remove.code[length_store + 1..]
            .iter()
            .filter(|instruction| instruction.opcode == Opcode::Mov as u8)
            .collect::<Vec<_>>();
        assert_eq!(
            moves_after_length.len(),
            3,
            "the three-slot result must be copied into r1..r3 after mutation: {:?}",
            remove.code
        );
        assert!(
            moves_after_length
                .iter()
                .enumerate()
                .all(|(offset, instruction)| instruction.ops[0] == offset as u8 + 1),
            "multi-slot removal must populate the ABI result block r1..r3: {:?}",
            remove.code
        );
    }

    #[test]
    fn contiguous_element_cleanup_keeps_nested_release_specializations_reachable() {
        let chunks = compile(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] { fn free(self: Buffer[T]) void {} }

fn take(value: Buffer[Buffer[Token]]) void {}
"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        assert!(
            take.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::ArrayLoad as u8),
            "nested owned elements must enter generated destruction glue: {:?}",
            take.code
        );
        assert!(
            chunks
                .iter()
                .any(|chunk| chunk.name == "Buffer.free<Token>"),
            "the nested storage release specialization must survive tree shaking: {:?}",
            chunks.iter().map(|chunk| &chunk.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn generic_contiguous_cleanup_specializes_the_release_root() {
        let chunks = compile(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] { fn free(self: Buffer[T]) void {} }

fn pass_through[T](value: Buffer[T]) void {}
fn call(value: Buffer[Token]) void { pass_through[Token](value); }
"#,
        );
        assert!(
            chunks
                .iter()
                .any(|chunk| chunk.name == "Buffer.free<Token>"),
            "a reachable generic cleanup must retain its concrete release: {:?}",
            chunks.iter().map(|chunk| &chunk.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn contiguous_element_contract_routes_direct_free_through_the_same_cleanup() {
        let chunks = compile(
            r#"
struct Token { value: i32 }
impl Token { fn free(self: Token) void {} }

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] { fn free(self: Buffer[T]) void {} }

fn dispose(value: Buffer[Token]) void { value.free(); }
"#,
        );
        let dispose = chunks.iter().find(|chunk| chunk.name == "dispose").unwrap();
        assert!(
            reachable_instructions(dispose)
                .into_iter()
                .any(|instruction| instruction.opcode == Opcode::ArrayLoad as u8),
            "direct free must not bypass generated element cleanup: {:?}",
            dispose.code
        );
        assert_eq!(
            reachable_instructions(dispose)
                .into_iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            2,
            "direct free must call each stage exactly once: {:?}",
            dispose.code
        );
    }

    #[test]
    fn contiguous_element_contract_rejects_owned_shapes_without_destruction_glue() {
        // C-layout aggregates have no structural destruction yet (enums
        // release their storage shell, so they no longer serve here).
        let source = r#"
@repr(C)
struct State { ready: i32 }

@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] { fn free(self: Buffer[T]) void {} }

fn take(value: Buffer[State]) void {}
"#;
        let tokens = Lexer::new(source).tokenize();
        let program = Parser::new(tokens).parse().expect("parse failed");
        let report = Analyzer::new().analyze_program(&program);
        assert!(
            report.errors.is_empty(),
            "semantic errors: {:?}",
            report.errors
        );
        let error = Codegen::new(&report)
            .compile_program(&program, &[])
            .expect_err("a non-droppable owned element must fail closed");
        assert!(
            error.contains("no supported recursive destruction action"),
            "unexpected codegen error: {error}"
        );
    }

    #[test]
    fn contiguous_element_contract_skips_plain_element_loop() {
        let chunks = compile(
            r#"
@contiguous_elements(element=T, pointer=storage, length=count)
struct Buffer[T] { storage: *u8, count: usize }
impl Buffer[T] { fn free(self: Buffer[T]) void {} }

fn take(value: Buffer[i32]) void {}
"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        assert!(
            take.code
                .iter()
                .all(|instruction| instruction.opcode != Opcode::ArrayLoad as u8),
            "plain elements need no generated load loop: {:?}",
            take.code
        );
        assert_eq!(
            take.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "plain elements still release the storage exactly once: {:?}",
            take.code
        );
    }

    #[test]
    fn structural_drop_traverses_nested_fields_in_postorder() {
        let chunks = compile(
            r#"
struct Leaf { value: i32 }
struct Middle { leaf: Leaf }
struct Outer { middle: Middle }
impl Leaf { fn free(self: Leaf) void {} }
fn take(value: Outer) void {}
"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        assert_eq!(
            take.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::FieldLoad as u8)
                .count(),
            2,
            "nested structural cleanup must load the outer field then its owned child: {:?}",
            take.code
        );
        assert_eq!(
            take.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "nested structural cleanup must call the terminal hook exactly once: {:?}",
            take.code
        );
    }

    #[test]
    fn structural_drop_defers_c_layout_children_even_with_manual_hooks() {
        let chunks = compile(
            r#"
@repr(C) struct Child { first: i32, second: i32 }
struct Outer { child: Child }
impl Child { fn free(self: Child) void {} }
fn take(value: Outer) void {}
"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        assert!(
            take.code
                .iter()
                .all(|instruction| instruction.opcode != Opcode::FieldLoad as u8
                    && instruction.opcode != Opcode::CallIdx as u8),
            "C-layout fields must stay outside structural cleanup: {:?}",
            take.code
        );
    }

    #[test]
    fn structural_drop_keeps_manual_c_layout_destructors() {
        let chunks = compile(
            r#"
@repr(C) struct Handle { raw: *u8 }
impl Handle { fn free(self: Handle) void {} }
fn take(value: Handle) void {}
"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        assert_eq!(
            take.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "a direct C-layout owner must retain its source destructor: {:?}",
            take.code
        );
        assert!(
            take.code
                .iter()
                .all(|instruction| instruction.opcode != Opcode::FieldLoad as u8),
            "a source C-layout destructor must not receive automatic field traversal: {:?}",
            take.code
        );
    }

    #[test]
    fn structural_drop_ignores_non_consuming_free_methods() {
        let chunks = compile(
            r#"
struct Child { value: i32 }
struct Outer { child: Child }
impl Child { fn free(self: &Child!) void {} }
fn take(value: Outer) void {}
"#,
        );
        let take = chunks.iter().find(|chunk| chunk.name == "take").unwrap();
        // Structural cleanup releases both storage shells, but never calls
        // the non-consuming `Child.free`.
        assert!(
            take.code
                .iter()
                .all(|instruction| instruction.opcode != Opcode::CallIdx as u8),
            "a reusable free(&T!) method is not a structural destructor: {:?}",
            take.code
        );
        let releases = take
            .code
            .iter()
            .filter(|instruction| {
                instruction.opcode == Opcode::Intrinsic as u8 && instruction.ri16().1 == 4
            })
            .count();
        assert_eq!(releases, 2, "the child and outer shells are released: {:?}", take.code);
    }

    #[test]
    fn returning_owned_parameter_transfers_ownership() {
        let chunks = compile(
            r#"struct Owned { value: i32 }
               impl Owned { fn free(self: Owned) void {} }
               fn pass(value: Owned) Owned { ret value; }"#,
        );
        let pass = chunks.iter().find(|chunk| chunk.name == "pass").unwrap();
        assert!(
            reachable_instructions(pass)
                .into_iter()
                .all(|instruction| instruction.opcode != Opcode::CallIdx as u8),
            "a returned parameter must not be destroyed by its former owner"
        );
    }

    #[test]
    fn assigning_uninitialized_owned_local_does_not_drop_garbage() {
        let chunks = compile(
            r#"struct Owned { value: i32 }
               impl Owned { fn free(self: Owned) void {} }
               fn make() Owned { ret Owned { value: 1 }; }
               fn assign() void {
                   var value: Owned;
                   value = make();
               }"#,
        );
        let assign = chunks.iter().find(|chunk| chunk.name == "assign").unwrap();
        assert_eq!(
            reachable_instructions(assign)
                .into_iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "only the initialized value should be destroyed"
        );
    }

    #[test]
    fn loop_break_cleanup_preserves_the_alternate_exit() {
        let chunks = compile(
            r#"struct Owner { value: i32 }
            impl Owner { fn free(self: Owner) void {} }
            fn branch(stop: bool) void {
                for { var item = Owner { value: 1 }; if stop { break; } break; }
            }"#,
        );
        let branch = chunks.iter().find(|chunk| chunk.name == "branch").unwrap();
        assert_eq!(
            branch
                .code
                .iter()
                .filter(|op| op.opcode == Opcode::CallIdx as u8)
                .count(),
            2,
            "both break edges must destroy the body local"
        );
    }

    #[test]
    fn loop_continue_cleanup_preserves_the_later_break() {
        let chunks = compile(
            r#"struct Owner { value: i32 }
            impl Owner { fn free(self: Owner) void {} }
            fn branch(skip: bool) void {
                for { var item = Owner { value: 1 }; if skip { continue; } break; }
            }"#,
        );
        let branch = chunks.iter().find(|chunk| chunk.name == "branch").unwrap();
        assert_eq!(
            branch
                .code
                .iter()
                .filter(|op| op.opcode == Opcode::CallIdx as u8)
                .count(),
            2,
            "continue and break need independent body cleanup"
        );
    }

    #[test]
    fn loop_initializer_cleanup_precedes_the_following_statement() {
        let chunks = compile(
            r#"struct Owner { value: i32 }
            impl Owner { fn free(self: Owner) void {} }
            @api("after") unsafe fn after() void;
            unsafe fn test() void { for var item = Owner { value: 1 }; false; {} after(); }"#,
        );
        let free = chunks
            .iter()
            .position(|chunk| chunk.name == "Owner.free")
            .unwrap() as u16;
        let after = chunks
            .iter()
            .position(|chunk| chunk.name == "after")
            .unwrap() as u16;
        let test = chunks.iter().find(|chunk| chunk.name == "test").unwrap();
        let calls = test
            .code
            .iter()
            .filter(|op| op.opcode == Opcode::CallIdx as u8)
            .map(|op| op.ri16().1)
            .collect::<Vec<_>>();
        assert_eq!(
            calls,
            [free, after],
            "the initializer's lexical scope ends with the loop"
        );
    }

    #[test]
    fn loop_return_transfer_does_not_disable_zero_iteration_cleanup() {
        let chunks = compile(
            r#"struct Owner { value: i32 }
            impl Owner { fn free(self: Owner) void {} }
            fn choose(enter: bool) Owner {
                for var item = Owner { value: 1 }; enter; { ret item; }
                ret Owner { value: 2 };
            }"#,
        );
        let choose = chunks.iter().find(|chunk| chunk.name == "choose").unwrap();
        assert_eq!(
            reachable_instructions(choose)
                .into_iter()
                .filter(|op| op.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "the non-returning loop path must destroy its initializer"
        );
    }

    #[test]
    fn cleanup_for_early_return_does_not_disable_later_path() {
        let chunks = compile(
            r#"struct Owned { value: i32 }
               impl Owned { fn free(self: Owned) void {} }
               fn branch(value: Owned, early: bool) void {
                   if (early) { ret; }
               }"#,
        );
        let branch = chunks.iter().find(|chunk| chunk.name == "branch").unwrap();
        assert_eq!(
            branch
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            2,
            "both the early-return and fallthrough paths need cleanup"
        );
    }

    #[test]
    fn conditional_assignment_does_not_become_unconditional_constant() {
        let chunks = compile(
            r#"fn choose(run: bool) i32 {
                   var enabled: bool = false;
                   if (run) { enabled = true; }
                   if (enabled) { ret 11; }
                   ret 22;
               }"#,
        );
        let choose = chunks.iter().find(|chunk| chunk.name == "choose").unwrap();
        assert!(
            choose
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::MovI as u8
                    && instruction.ri16().1 == 11)
        );
        assert!(
            choose
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::MovI as u8
                    && instruction.ri16().1 == 22),
            "the path where the conditional assignment does not run must remain"
        );
    }

    #[test]
    fn const_fold_reduces_instruction_count() {
        // Without folding: MovI, MovI, Add, Mov, Ret = 5
        // With folding:    MovI(3), Mov, Ret = 3
        let chunks = compile("fn foo() i32 { const x: i32 = 1 + 2; ret x; }");
        assert_eq!(chunks.len(), 1);
        let count = chunks[0].code.len();
        assert!(
            count <= 3,
            "expected ≤3 instructions (const-folded), got {}",
            count
        );
        // Must not contain Add — the folded path emits only MovI
        assert!(
            !chunks[0].code.iter().any(|i| i.opcode == Opcode::Add as u8),
            "Add should be eliminated by const folding"
        );
    }

    #[test]
    fn while_loop_jump_points_back_to_condition() {
        let chunks = compile(
            r#"fn countdown(x: i32) void {
                for x > 0 { x = x + 1; }
            }"#,
        );
        assert_eq!(chunks.len(), 1);
        let code = &chunks[0].code;

        // Find the trailing Jmp (back-edge of loop).
        let back_jmp = code
            .iter()
            .rposition(|i| i.opcode == Opcode::Jmp as u8)
            .expect("expected Jmp back-edge");

        // Its target must be instruction 0 (loop_top = 0).
        let (_, target) = code[back_jmp].ri16();
        assert_eq!(
            target, 0,
            "back-edge Jmp must target instruction 0 (loop top)"
        );
    }

    #[test]
    fn if_else_jump_targets_are_patched() {
        let chunks = compile(
            r#"fn sign(x: i32) i32 {
                if (x > 0) { ret 1; } else { ret 0; }
            }"#,
        );
        let code = &chunks[0].code;
        let len = code.len() as u16;

        // All jump targets must be valid instruction indices.
        for instr in code {
            let op = instr.opcode;
            let is_jump = matches!(
                Opcode::from_u8(op),
                Some(
                    Opcode::Jmp
                        | Opcode::Je
                        | Opcode::Jne
                        | Opcode::Jl
                        | Opcode::Jle
                        | Opcode::Jg
                        | Opcode::Jge
                        | Opcode::Jz
                        | Opcode::Jnz
                )
            );
            if is_jump {
                let (_, target) = instr.ri16();
                assert!(
                    target <= len,
                    "jump target {} out of bounds (chunk has {} instructions)",
                    target,
                    len
                );
            }
        }
    }

    #[test]
    fn function_call_emits_call_idx() {
        // Use a function with more than 2 statements so it won't be inlined.
        let chunks = compile(
            r#"fn helper(x: i32) i32 { const a: i32 = 1; const b: i32 = 2; ret x; }
               fn main() void { helper(1); }"#,
        );
        let main_chunk = chunks
            .iter()
            .find(|c| c.name == "main")
            .expect("no main chunk");
        assert!(
            main_chunk
                .code
                .iter()
                .any(|i| i.opcode == Opcode::CallIdx as u8),
            "expected CallIdx in main"
        );
    }

    #[test]
    fn ret_always_last_in_every_chunk() {
        let chunks = compile(
            r#"fn a() void {}
               fn b(x: i32) i32 { ret x; }"#,
        );
        for chunk in &chunks {
            assert_eq!(
                chunk.code.last().map(|i| i.opcode),
                Some(Opcode::Ret as u8),
                "chunk '{}' does not end with Ret",
                chunk.name
            );
        }
    }

    #[test]
    fn generic_function_produces_monomorphized_chunks() {
        let chunks = compile(
            r#"fn id[T](x: T) T { ret x; }
               fn main() void { id[i32](5); }"#,
        );
        // Should have chunks: id<i32> and main
        let id_i32 = "id<i32>";
        assert!(
            chunks.iter().any(|c| c.name == id_i32),
            "expected monomorphized chunk {}",
            id_i32
        );
        let main_chunk = chunks.iter().find(|c| c.name == "main");
        assert!(main_chunk.is_some(), "expected main chunk");
        // main should call the monomorphized function
        assert!(
            main_chunk
                .unwrap()
                .code
                .iter()
                .any(|i| i.opcode == Opcode::CallIdx as u8),
            "expected CallIdx in main"
        );
    }

    #[test]
    fn compound_assign_emits_arithmetic_op_in_place() {
        let chunks = compile(
            r#"fn inc(x: i32) i32 {
                x += 1;
                ret x;
            }"#,
        );
        assert!(
            chunks[0].code.iter().any(|i| i.opcode == Opcode::Add as u8),
            "x += 1 should emit Add"
        );
    }

    #[test]
    fn inc_dec_emits_inc_dec_opcode() {
        let chunks = compile(
            r#"fn bump(x: i32) i32 {
                x++;
                ret x;
            }"#,
        );
        assert!(
            chunks[0].code.iter().any(|i| i.opcode == Opcode::Inc as u8),
            "x++ should emit Inc"
        );
    }

    #[test]
    fn compound_assign_on_index_loads_modifies_stores() {
        // `n` is a parameter — constprop cannot fold arr[0] + n to a constant.
        // This exercises the load-modify-store path for index compound assignment.
        let chunks = compile(
            r#"fn test(n: i32) i32 {
                var arr = [1, 2, 3];
                arr[0] += n;
                ret arr[0];
            }"#,
        );
        assert!(
            chunks[0].code.iter().any(|i| i.opcode == Opcode::Add as u8),
            "arr[0] += n should emit Add when n is not constant"
        );
    }

    #[test]
    fn raw_f32_converts_but_safe_float_references_keep_vm_slots() {
        let chunks = compile(
            r#"
type Scalar = f32;
unsafe fn read(pointer: *Scalar) f32 { ret *(pointer as *Scalar); }
unsafe fn write(pointer: *Scalar!, value: f32) void { *pointer = value; }
fn reference(pointer: &f32!) f32 { (*pointer)++; ret *pointer; }
"#,
        );
        for (name, opcode) in [("read", Opcode::Load), ("write", Opcode::Store)] {
            let chunk = chunks.iter().find(|chunk| chunk.name == name).unwrap();
            let access = chunk
                .code
                .iter()
                .find(|instruction| instruction.opcode() == Some(opcode))
                .unwrap();
            assert_eq!(access.mem_width(), MemWidth::Dword);
            assert_ne!(access.flags & FLOAT_FLAG, 0);
        }
        let reference = chunks
            .iter()
            .find(|chunk| chunk.name == "reference")
            .unwrap();
        for access in reference.code.iter().filter(|instruction| {
            matches!(instruction.opcode(), Some(Opcode::Load | Opcode::Store))
        }) {
            assert_eq!(access.mem_width(), MemWidth::Qword);
            assert_eq!(access.flags & FLOAT_FLAG, 0);
        }
        assert!(
            reference
                .code
                .iter()
                .any(|instruction| instruction.opcode() == Some(Opcode::Add)
                    && instruction.flags & FLOAT_FLAG != 0)
        );
    }

    #[test]
    fn floating_increment_uses_float_arithmetic_for_each_storage_kind() {
        let chunks = compile(
            r#"
@api("native_value") var external: f32;
@repr(C) struct Cell { value: f32 }
fn local(input: f64) f64 { var value = input; var old = value++; ret old + value; }
unsafe fn raw(pointer: *f32!) f32 { ret --(*pointer); }
unsafe fn global() f32 { ret ++external; }
fn field(cell: Cell) f32 { ret cell.value--; }
"#,
        );
        for name in ["local", "raw", "global", "field"] {
            let chunk = chunks.iter().find(|chunk| chunk.name == name).unwrap();
            assert!(
                chunk.code.iter().any(|instruction| matches!(
                    instruction.opcode(),
                    Some(Opcode::Add | Opcode::Sub)
                ) && instruction.flags & FLOAT_FLAG != 0),
                "{name}: {:?}",
                chunk.code
            );
            assert!(
                chunk.constants.iter().any(
                    |constant| matches!(constant, ConstPoolEntry::Float(value) if *value == 1.0)
                )
            );
            assert!(!chunk.code.iter().any(|instruction| matches!(
                instruction.opcode(),
                Some(Opcode::Inc | Opcode::Dec)
            )));
        }
    }

    #[test]
    fn zero_sized_raw_pointees_move_no_word() {
        // Plan C20ea: `qo` of a `void` function stored its result through a
        // `*void` into a task record with no room for it.
        let chunks = compile(
            r#"unsafe fn write(p: *void!, value: void) void { *p = value; }
               unsafe fn read(p: *void) void { const v: void = *p; }"#,
        );
        for name in ["write", "read"] {
            let chunk = chunks.iter().find(|chunk| chunk.name == name).unwrap();
            assert!(
                !chunk.code.iter().any(|instr| {
                    [Opcode::Load, Opcode::Store, Opcode::FieldLoad, Opcode::FieldStore]
                        .iter()
                        .any(|opcode| instr.opcode == *opcode as u8)
                }),
                "{name}: {:?}",
                chunk.code
            );
        }
    }

    #[test]
    fn raw_pointer_dereferences_use_pointee_width() {
        let chunks = compile(
            r#"unsafe fn read(p: *i8) i8 { ret *p; }
               unsafe fn write(p: *u16!, value: u16) void { *p = value; }
               unsafe fn add(p: *i32!, value: i32) void { *p += value; }"#,
        );

        let read = chunks.iter().find(|chunk| chunk.name == "read").unwrap();
        let load = read
            .code
            .iter()
            .find(|instr| instr.opcode == Opcode::Load as u8)
            .expect("dereference read should emit Load");
        assert_eq!(load.mem_width(), MemWidth::Byte);
        assert!(load.mem_signed());

        let write = chunks.iter().find(|chunk| chunk.name == "write").unwrap();
        let store = write
            .code
            .iter()
            .find(|instr| instr.opcode == Opcode::Store as u8)
            .expect("dereference write should emit Store");
        assert_eq!(store.mem_width(), MemWidth::Word);

        let add = chunks.iter().find(|chunk| chunk.name == "add").unwrap();
        let load = add
            .code
            .iter()
            .find(|instr| instr.opcode == Opcode::Load as u8)
            .expect("compound dereference should load");
        let store = add
            .code
            .iter()
            .find(|instr| instr.opcode == Opcode::Store as u8)
            .expect("compound dereference should store");
        assert_eq!(load.mem_width(), MemWidth::Dword);
        assert!(load.mem_signed());
        assert_eq!(store.mem_width(), MemWidth::Dword);
    }

    #[test]
    fn large_int_goes_to_constant_pool() {
        let chunks = compile("fn big() i32 { ret 100000; }");
        assert!(
            !chunks[0].constants.is_empty(),
            "100000 should be in constant pool"
        );
        assert!(
            chunks[0]
                .code
                .iter()
                .any(|i| i.opcode == Opcode::MovConst as u8),
            "expected MovConst for large literal"
        );
    }

    #[test]
    fn string_literal_goes_to_constant_pool() {
        let chunks = compile(r#"fn greeting() str { ret "hello"; }"#);
        assert!(
            matches!(chunks[0].constants.first(), Some(ConstPoolEntry::Str(s)) if s == "hello"),
            "string literal should be in constant pool"
        );
    }

    #[test]
    fn to_bytes_produces_six_bytes_per_instruction() {
        let chunks = compile("fn f(a: i32, b: i32) i32 { ret a + b; }");
        let bytes = chunks[0].to_bytes();
        assert_eq!(bytes.len(), chunks[0].code.len() * 6);
    }

    #[test]
    fn negative_const_value_goes_to_constant_pool() {
        // const-folded 0 - 1 produces ConstValue::Int(-1) which must use MovConst not MovI
        let chunks = compile("fn neg() i32 { const x: i32 = 0 - 1; ret x; }");
        assert!(
            chunks[0]
                .code
                .iter()
                .any(|i| i.opcode == Opcode::MovConst as u8),
            "negative constant should be in constant pool"
        );
    }

    #[test]
    fn syscall_attribute_emits_syscall_opcode() {
        let chunks =
            compile(r#"@syscall("write") fn write(fd: i32, buf: str, len: usize) isize { }"#);
        assert_eq!(chunks[0].name, "write");
        assert!(
            chunks[0]
                .code
                .iter()
                .any(|i| i.opcode == Opcode::Syscall as u8),
            "expected Syscall instruction for @syscall fn"
        );
        assert_eq!(chunks[0].code.last().unwrap().opcode, Opcode::Ret as u8);
    }

    #[test]
    fn syscall_attribute_accepts_numeric_id() {
        let chunks = compile(r#"@syscall(60) fn exit(code: i32) isize { }"#);
        let instr = chunks[0]
            .code
            .iter()
            .find(|i| i.opcode == Opcode::Syscall as u8)
            .expect("expected Syscall instruction");
        // Numeric syscall id is stored in the const pool, ri16 gives the pool index.
        let (_, idx) = instr.ri16();
        assert!(
            matches!(
                chunks[0].constants.get(idx as usize),
                Some(ConstPoolEntry::Int(60))
            ),
            "expected Int(60) in const pool at index {idx}"
        );
        assert_eq!(instr.flags, 1);
    }

    #[test]
    fn api_attribute_emits_call_ext_opcode() {
        let chunks = compile(
            r#"@api("WriteFile") unsafe fn win_write(h: usize, buf: *u8, len: usize, out: *u8, ovl: *u8) usize;"#,
        );
        let chunk = &chunks[0];
        assert!(
            chunk.code.iter().any(|i| i.opcode == Opcode::CallExt as u8),
            "expected CallExt instruction for @api fn"
        );
        assert!(
            chunk
                .constants
                .iter()
                .any(|c| matches!(c, ConstPoolEntry::ForeignSymbol(s) if s.symbol == "WriteFile")),
            "expected WriteFile in constant pool"
        );
    }

    #[test]
    fn c_variadic_call_records_promoted_actual_signature() {
        let chunks = compile(
            r#"
@api("printf") unsafe fn printf(format: *u8, ...) i32;
fn main() void { unsafe { printf(0, 1.5, 7 as i8); } }
"#,
        );
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        let foreign = main
            .constants
            .iter()
            .find_map(|constant| match constant {
                ConstPoolEntry::ForeignSymbol(symbol) if symbol.symbol == "printf" => Some(symbol),
                _ => None,
            })
            .expect("direct C-variadic call should carry ABI metadata");
        assert!(foreign.signature.variadic);
        assert_eq!(foreign.signature.params.len(), 3);
        assert_eq!(foreign.signature.params[0], AbiType::Pointer);
        assert_eq!(foreign.signature.params[1], AbiType::Float64);
        assert_eq!(
            foreign.signature.params[2],
            AbiType::Integer {
                bytes: 4,
                signed: true
            }
        );
    }

    #[test]
    fn export_uses_c_adapter_and_keeps_internal_function_abi() {
        let chunks = compile(
            r#"
@repr(C) struct Pair { x: f64, y: f64, }
@export("quazi_identity_pair") pub fn identity_pair(pair: Pair) Pair { ret pair; }
"#,
        );
        let original = chunks
            .iter()
            .find(|chunk| chunk.name == "identity_pair")
            .expect("exported Quazi function should remain present");
        assert!(original.export.is_none());

        let adapter = chunks
            .iter()
            .find(|chunk| chunk.export.is_some())
            .expect("export should have a C ABI adapter");
        let export = adapter.export.as_ref().unwrap();
        assert_eq!(export.symbol, "quazi_identity_pair");
        assert!(matches!(
            export.signature.params.as_slice(),
            [AbiType::Aggregate { size: 16, .. }]
        ));
        assert!(
            adapter
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::CallIdx as u8)
        );
    }

    #[test]
    fn export_roots_keep_their_quazi_dependencies() {
        let chunks = compile(
            r#"
fn helper(value: i32) i32 {
    var one = 1;
    var two = 2;
    ret value + one + two;
}
@export("quazi_entry") pub fn entry(value: i32) i32 { ret helper(value); }
fn main() void { }
"#,
        );
        assert!(
            chunks.iter().any(|chunk| chunk.name == "helper"),
            "dependencies reachable only from a C export must not be tree-shaken"
        );
    }

    #[test]
    fn repr_c_fields_use_c_offsets_and_widths() {
        let chunks = compile(
            r#"
@repr(C) struct Record { tag: i8, value: i32, next: *Record, }
fn read(record: Record) i32 { ret record.value; }
"#,
        );
        let load = chunks
            .iter()
            .flat_map(|chunk| chunk.code.iter())
            .find(|instr| instr.opcode == Opcode::FieldLoad as u8)
            .expect("C field access should emit FieldLoad");
        let (_, _, offset) = load.rrr();
        assert_eq!(offset, 4);
        assert_eq!(load.mem_width(), MemWidth::Dword);
        assert!(load.mem_signed());
    }

    #[test]
    fn explicit_reference_receiver_uses_aggregate_field_offset() {
        let chunks = compile(
            r#"
struct Record { padding: i64, value: isize, }

impl Record {
    fn read(self: &Record) i32 { ret self.value as i32; }
}

fn main() i32 {
    var record = Record { padding: 0, value: 7 };
    ret record.read();
}
"#,
        );
        let method = chunks
            .iter()
            .find(|chunk| chunk.name == "Record.read")
            .expect("explicit receiver method should be compiled");
        let load = method
            .code
            .iter()
            .find(|instruction| instruction.opcode == Opcode::FieldLoad as u8)
            .expect("field access through &Record should emit FieldLoad");
        let (_, _, offset) = load.rrr();
        assert_eq!(offset, 8, "value must not fall back to field offset zero");
    }

    #[test]
    fn repr_c_f32_fields_convert_at_the_memory_boundary() {
        let chunks = compile(
            r#"
@repr(C) struct Sample { value: f32, }
fn update(sample: Sample, value: f32) f32 {
    sample.value = value;
    ret sample.value;
}
"#,
        );
        let fields: Vec<_> = chunks
            .iter()
            .flat_map(|chunk| chunk.code.iter())
            .filter(|instruction| {
                matches!(
                    Opcode::from_u8(instruction.opcode),
                    Some(Opcode::FieldLoad | Opcode::FieldStore)
                )
            })
            .collect();
        assert!(!fields.is_empty());
        assert!(fields.iter().all(|instruction| {
            instruction.mem_width() == MemWidth::Dword
                && instruction.flags & crate::bytecode::instruction::FLOAT_FLAG != 0
        }));
    }

    #[test]
    fn repr_c_bitfields_emit_masked_storage_loads_and_stores() {
        let chunks = compile(
            r#"
@repr(C) struct Flags { low: u32:3, high: u32:5 }
fn main() u32 {
    var flags = Flags { low: 1, high: 2 };
    flags.high += 3;
    ret flags.low + flags.high;
}
"#,
        );
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert!(main.code.iter().any(|instruction| {
            instruction.opcode == Opcode::FieldLoad as u8
                && instruction.mem_width() == MemWidth::Dword
        }));
        assert!(
            main.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::And as u8)
        );
        assert!(
            main.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::Shl as u8)
        );
    }

    #[test]
    fn repr_c_flexible_array_index_uses_c_element_width() {
        let chunks = compile(
            r#"
@repr(C) struct Packet { length: u32, data: [u8; ..] }
unsafe fn first(packet: *Packet) u8 { ret (*packet).data[0]; }
"#,
        );
        let first = chunks.iter().find(|chunk| chunk.name == "first").unwrap();
        assert!(first.code.iter().any(|instruction| {
            instruction.opcode == Opcode::Load as u8 && instruction.mem_width() == MemWidth::Byte
        }));
    }

    #[test]
    fn flexible_float_places_preserve_c_conversion_during_store_and_update() {
        let chunks = compile(
            r#"
@repr(C) struct Packet { length: u32, data: [f32; ..] }
unsafe fn update(packet: *Packet!) void {
    (*packet).data[0] = 1.5;
    (*packet).data[0] += 2.5;
}
"#,
        );
        let update = chunks.iter().find(|chunk| chunk.name == "update").unwrap();
        assert!(
            update.code.iter().all(|instruction| {
                instruction.opcode() != Some(Opcode::Load)
                    || instruction.mem_width() != MemWidth::Qword
            }),
            "raw C aggregate dereference must retain its inline storage address"
        );
        for opcode in [Opcode::Store, Opcode::Load] {
            assert!(
                update.code.iter().any(|instruction| {
                    instruction.opcode() == Some(opcode)
                        && instruction.mem_width() == MemWidth::Dword
                        && instruction.flags & FLOAT_FLAG != 0
                }),
                "C f32 place must convert at the memory boundary: {:?}",
                update.code
            );
        }
    }

    #[test]
    fn c_function_pointers_use_export_adapters_and_c_indirect_calls() {
        let chunks = compile(
            r#"
@repr(C) type Callback = fn(i32) i32;
@export("increment") pub fn increment(value: i32) i32 { ret value + 1; }
@api("get_callback") unsafe fn get_callback() Callback;

fn main() i32 {
    var result: i32 = 0;
    unsafe {
        var local: Callback = increment;
        var foreign: Callback = get_callback();
        result = local(1) + foreign(2);
    }

    ret result;
}
"#,
        );
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert!(main
            .constants
            .iter()
            .any(|constant| matches!(constant, ConstPoolEntry::FnAddr(name) if name.starts_with("__quazi_export_adapter_increment_"))));
        assert_eq!(
            main.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallCReg as u8)
                .count(),
            2
        );
        assert!(main.constants.iter().any(|constant| {
            matches!(
                constant,
                ConstPoolEntry::ForeignSymbol(symbol)
                    if symbol.symbol == "<function-pointer>"
                        && symbol.signature.params.len() == 1
            )
        }));
    }

    #[test]
    fn namespaced_exported_callback_uses_its_bare_semantic_identity() {
        let chunks = compile_namespaced_module(
            r#"
@repr(C) type Callback = fn(i32) i32;
@export("increment") pub fn increment(value: i32) i32 { ret value + 1; }
pub unsafe fn start() void {
    var callback: Callback = increment;
    const ignored = callback(1);
    ret;
}
"#,
            "import helpers;\nfn main() void { unsafe { helpers.start(); } }",
        );
        let start = chunks
            .iter()
            .find(|chunk| chunk.name == "helpers.start")
            .expect("namespaced caller chunk");
        assert!(start.constants.iter().any(|constant| {
            matches!(
                constant,
                ConstPoolEntry::FnAddr(name)
                    if name.starts_with("__quazi_export_adapter_increment_")
            )
        }));
    }

    #[test]
    fn imported_named_type_method_uses_the_declared_impl_chunk() {
        let chunks = compile_namespaced_module(
            r#"
pub struct File { state: i32, }

impl File {
    pub fn close(self: File) i32 { ret self.state; }
}

pub fn open() File { ret File { state: 7 }; }
"#,
            r#"
import helpers;

fn main() i32 {
    const file: helpers.File = helpers.open();
    ret file.close();
}
"#,
        );
        assert!(
            chunks.iter().any(|chunk| chunk.name == "File.close"),
            "the imported type's inherent method must be emitted"
        );
        let main = chunks
            .iter()
            .find(|chunk| chunk.name == "main")
            .expect("main chunk");
        assert!(
            main.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::CallIdx as u8),
            "the imported inherent method must compile as a direct call"
        );
        assert!(
            !main.code.iter().any(|instruction| {
                instruction.opcode == Opcode::VtblLoad as u8
                    || instruction.opcode == Opcode::CallReg as u8
            }),
            "an inherent method must not fall back to vtable dispatch"
        );
    }

    #[test]
    fn imported_generic_named_type_method_uses_the_declared_impl_chunk() {
        let chunks = compile_namespaced_module(
            r#"
pub struct Wrapper[T] { value: T, }

impl Wrapper[T] {
    pub fn value(self: Wrapper[T]) T { ret self.value; }
}

pub fn make() Wrapper[i32] { ret Wrapper { value: 7 }; }
"#,
            r#"
import helpers;

fn main() i32 {
    const wrapper: helpers.Wrapper[i32] = helpers.make();
    ret wrapper.value();
}
"#,
        );
        assert!(
            chunks
                .iter()
                .any(|chunk| chunk.name == "Wrapper.value<i32>"),
            "the imported generic type's specialization must be emitted"
        );
    }

    #[test]
    fn module_qualified_explicit_arguments_of_a_generic_types_function_name_its_own_parameters() {
        // `helpers.Bag.gsz[[i64; 3]]()` bound the impl's `K` to `[i64; 3]`
        // and left `U` unspecialized (C20fl review 3).
        const BAG: &str = r#"
pub struct Bag[K] { n: i64, }
impl Bag[K] {
    pub fn gsz[U]() usize { ret 1; }
    pub fn conv[U](b: &Bag[K], u: U) usize { ret 2; }
}
pub fn make() Bag[[i64; 2]] { ret Bag { n: 0 }; }
"#;
        let chunks = compile_namespaced_module(
            BAG,
            r#"
import helpers;

fn main() i32 {
    const b = helpers.make();
    ret (helpers.Bag.gsz[u8, [i64; 3]]() + helpers.Bag.conv[u8](&b, 1 as u8)) as i32;
}
"#,
        );
        let names: Vec<&str> = chunks.iter().map(|chunk| chunk.name.as_str()).collect();
        // The impl's `K` first: `gsz[K = u8, U = [i64; 3]]`, `conv[K = [i64; 2], U = u8]`.
        assert!(names.contains(&"Bag.gsz<u8,_i64__3_>"), "{names:?}");
        assert!(names.contains(&"Bag.conv<_i64__2_,u8>"), "{names:?}");
        for main in [
            "import helpers;\nfn main() i32 { ret helpers.Bag.gsz[[i64; 3]]() as i32; }\n",
            "import helpers;\nfn main() i32 { ret helpers.Bag.gsz[u8, u8, u8]() as i32; }\n",
        ] {
            let (_, _, report) = analyze_namespaced_module(BAG, main);
            assert_eq!(report.errors.len(), 1, "{main}: {:?}", report.errors);
            assert_eq!(report.errors[0].code, "S08", "{:?}", report.errors);
        }
    }

    #[test]
    fn cast_native_address_uses_c_indirect_call() {
        let chunks = compile(
            r#"
@repr(C) type Callback = fn(i32) i32;
unsafe fn invoke(address: usize) i32 {
    const callback: Callback = address as Callback;
    ret callback(7);
}
"#,
        );
        let invoke = chunks.iter().find(|chunk| chunk.name == "invoke").unwrap();
        assert_eq!(
            invoke
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallCReg as u8)
                .count(),
            1
        );
    }

    #[test]
    fn foreign_globals_use_typed_external_data_loads_and_stores() {
        let chunks = compile(
            r#"
@api("native_counter") var counter: i32;
@api("native_ratio") var ratio: f32;
fn main() i32 {
    var result: i32 = 0;
    unsafe {
        counter += 1;
        ratio = 2.5 as f32;
        result = counter;
    }
    ret result;
}
"#,
        );
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert!(main.constants.iter().any(|constant| {
            matches!(constant, ConstPoolEntry::ForeignGlobal(global) if global.symbol == "native_counter")
        }));
        assert!(main.code.iter().any(|instruction| {
            instruction.opcode == Opcode::Load as u8
                && instruction.mem_width() == MemWidth::Dword
                && instruction.mem_signed()
        }));
        assert!(main.code.iter().any(|instruction| {
            instruction.opcode == Opcode::Store as u8
                && instruction.mem_width() == MemWidth::Dword
                && instruction.flags & FLOAT_FLAG != 0
        }));
    }

    #[test]
    fn str_len_emits_rune_count_intrinsic() {
        let chunks = compile(r#"fn f(s: str) usize { ret s.len(); }"#);
        assert!(
            chunks[0]
                .code
                .iter()
                .any(|i| i.opcode == Opcode::Intrinsic as u8 && i.ri16().1 == 34),
            "s.len() should count UTF-8 scalar values"
        );
    }

    #[test]
    fn string_comparisons_use_content_intrinsic() {
        let chunks = compile("fn equal(a: str, b: str) bool { ret a == b; }");
        assert!(chunks[0].code.iter().any(|instruction| {
            instruction.opcode == Opcode::Intrinsic as u8 && instruction.ri16().1 == 33
        }));
    }

    #[test]
    fn method_call_emits_call_arg_and_vtbl_load() {
        let chunks = compile(
            r#"
            struct Worker { id: i32, }
            trait Runnable { fn run(self: Worker, value: i32) void; }
            fn invoke(worker: dyn Runnable) void { worker.run(1); }
            "#,
        );
        let main_chunk = chunks.iter().find(|c| c.name == "invoke").unwrap();
        assert!(
            main_chunk
                .code
                .iter()
                .any(|i| i.opcode == Opcode::CallArg as u8),
            "method call with args should emit CallArg"
        );
        assert!(
            main_chunk
                .code
                .iter()
                .any(|i| i.opcode == Opcode::VtblLoad as u8),
            "method call should emit VtblLoad"
        );
    }

    #[test]
    fn tree_shaking_omits_unreachable_function() {
        // dead_fn is called only by zombie_fn; zombie_fn is never called by main.
        // Tree-shaking should exclude both from the output chunks.
        let chunks = compile(
            r#"fn dead_fn(x: i32) i32 { const a: i32 = 1; const b: i32 = 2; ret x; }
               fn zombie_fn() void { dead_fn(1); }
               fn main() void { ret; }"#,
        );
        assert!(
            !chunks.iter().any(|c| c.name == "dead_fn"),
            "dead_fn should be tree-shaken"
        );
        assert!(
            !chunks.iter().any(|c| c.name == "zombie_fn"),
            "zombie_fn should be tree-shaken"
        );
        assert!(
            chunks.iter().any(|c| c.name == "main"),
            "main must be present"
        );
    }

    #[test]
    fn const_true_if_skips_else_branch() {
        // `1 == 1` const-folds to Bool(true) — else branch must not be compiled.
        let chunks = compile(
            r#"fn f() i32 {
                if (1 == 1) { ret 1; } else { ret 2; }
            }"#,
        );
        let code = &chunks[0].code;
        // With const-condition elimination, no conditional jump instruction.
        let has_conditional_jump = code.iter().any(|i| {
            matches!(
                Opcode::from_u8(i.opcode),
                Some(
                    Opcode::Je
                        | Opcode::Jne
                        | Opcode::Jl
                        | Opcode::Jle
                        | Opcode::Jg
                        | Opcode::Jge
                        | Opcode::Jz
                        | Opcode::Jnz
                )
            )
        });
        assert!(
            !has_conditional_jump,
            "const-true if should not emit a conditional jump"
        );
        // Dead else branch must not emit MovI(2).
        let has_movi_2 = code.iter().any(|i| {
            let (_, imm) = i.ri16();
            i.opcode == Opcode::MovI as u8 && imm == 2
        });
        assert!(
            !has_movi_2,
            "const-true if should not emit MovI(2) from dead else branch"
        );
    }

    #[test]
    fn const_false_if_skips_then_branch() {
        // `0 == 1` const-folds to Bool(false) — then branch must not be compiled.
        let chunks = compile(
            r#"fn f() i32 {
                if (0 == 1) { ret 99; } else { ret 7; }
            }"#,
        );
        let code = &chunks[0].code;
        let has_movi_99 = code.iter().any(|i| {
            let (_, imm) = i.ri16();
            i.opcode == Opcode::MovI as u8 && imm == 99
        });
        assert!(
            !has_movi_99,
            "const-false if should not emit MovI(99) from dead then branch"
        );
    }

    #[test]
    fn const_false_while_emits_no_loop_instructions() {
        // `0 == 1` const-folds to Bool(false) — while body must be skipped entirely.
        let chunks = compile(
            r#"fn f() void {
                for 0 == 1 { var x: i32 = 1; }
            }"#,
        );
        let code = &chunks[0].code;
        // No loop-back Jmp should exist.
        assert!(
            !code.iter().any(|i| i.opcode == Opcode::Jmp as u8),
            "for(0==1) should emit no Jmp"
        );
    }

    #[test]
    fn impl_method_is_compiled_with_mangled_name() {
        let chunks = compile(
            r#"struct Point { x: i32, y: i32, }
               impl Point {
                   fn get_x(self: Point) i32 { ret self.x; }
               }
               fn main() void {
                   var p: Point = Point { x: 1, y: 0 };
                   p.get_x();
                   ret;
               }"#,
        );
        assert!(
            chunks.iter().any(|c| c.name == "Point.get_x"),
            "impl method should be compiled as 'Point.get_x', got: {:?}",
            chunks.iter().map(|c| &c.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn impl_method_call_emits_call_idx_not_vtbl() {
        // Static dispatch: impl method call must NOT use VtblLoad/CallReg (dynamic dispatch).
        // After inlining the method body is expanded in-place — CallIdx may be absent — but
        // dynamic dispatch instructions must never appear for a Known Named type.
        let chunks = compile(
            r#"struct Counter { val: i32, }
               impl Counter {
                   fn get(self: Counter) i32 { ret self.val; }
               }
               fn main() void {
                   var c: Counter = Counter { val: 0 };
                   var n: i32 = c.get();
               }"#,
        );
        let main_chunk = chunks.iter().find(|c| c.name == "main").unwrap();
        assert!(
            !main_chunk
                .code
                .iter()
                .any(|i| i.opcode == Opcode::VtblLoad as u8),
            "impl method call on Named type should NOT emit VtblLoad"
        );
        assert!(
            !main_chunk
                .code
                .iter()
                .any(|i| i.opcode == Opcode::CallReg as u8),
            "impl method call on Named type should NOT emit CallReg (dynamic dispatch)"
        );
        // Verify Counter.get was compiled as a named chunk (static identity exists)
        assert!(
            chunks.iter().any(|c| c.name == "Counter.get"),
            "Counter.get must be compiled as its own chunk"
        );
    }

    #[test]
    fn explicit_shared_receiver_method_compiles_as_static_dispatch() {
        let chunks = compile(
            r#"struct Counter { value: i32, }
               impl Counter {
                   fn read(self: &Counter) i32 { ret self.value; }
               }
               fn main() void {
                   var counter = Counter { value: 1 };
                   var view = &counter;
                   var observed: i32 = view.read();
               }"#,
        );
        let main_chunk = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert!(
            !main_chunk
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::CallReg as u8),
            "explicit shared receiver should use static dispatch"
        );
        assert!(
            chunks.iter().any(|chunk| chunk.name == "Counter.read"),
            "explicit shared receiver method was not compiled"
        );
    }

    #[test]
    fn borrowed_enum_discriminant_method_uses_shared_reference_abi() {
        let chunks = compile(
            r#"enum Maybe { Some(i32), None, }
               impl Maybe {
                   fn is_some(self: &Maybe) bool {
                       ret match self { Some(_): true, None: false, };
                   }
               }
               fn inspect(value: &Maybe) bool {
                   ret match value { Some(_): true, None: false, };
               }
               fn main() void {
                   var value: Maybe = Maybe.Some(1);
                   var view: &Maybe = &value;
                   var direct: bool = value.is_some();
                   var observed: bool = view.is_some();
                   var inspected: bool = inspect(&value);
               }"#,
        );
        let method = chunks
            .iter()
            .find(|chunk| chunk.name == "Maybe.is_some")
            .expect("borrowed enum discriminant method was not compiled");
        assert_eq!(
            method
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::Load as u8)
                .count(),
            1,
            "a borrowed enum match must load its handle from the shared reference slot"
        );
        let inspect = chunks
            .iter()
            .find(|chunk| chunk.name == "inspect")
            .expect("ordinary borrowed enum inspector was not compiled");
        assert_eq!(
            inspect
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::Load as u8)
                .count(),
            1,
            "ordinary &Enum parameters must use the same borrowed-match ABI"
        );
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert_eq!(
            main.code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::Load as u8)
                .count(),
            0,
            "callers pass shared views directly and materialize one for owned receivers"
        );
    }

    #[test]
    fn consuming_receiver_transfers_cleanup_without_a_method_name_exception() {
        let chunks = compile(
            r#"struct Token { value: i32, }
               impl Token {
                   fn consume(self: Token) void {}
                   fn free(self: Token) void {}
               }
               fn main() void {
                   var token = Token { value: 1 };
                   token.consume();
               }"#,
        );
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert_eq!(
            reachable_instructions(main)
                .into_iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "a consuming receiver must transfer the owner before scope cleanup"
        );
        let consume = chunks
            .iter()
            .find(|chunk| chunk.name == "Token.consume")
            .unwrap();
        assert_eq!(
            consume
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "the consuming callee must clean up its transferred receiver"
        );
    }

    #[test]
    fn generic_consuming_receiver_transfers_cleanup_to_its_specialization() {
        let chunks = compile(
            r#"struct Holder[T] { value: T, }
               impl Holder[T] {
                   fn consume(self: Holder[T]) void {}
                   fn free(self: Holder[T]) void {}
               }
               fn main() void {
                   var holder: Holder[i32] = Holder { value: 1 };
                   holder.consume();
               }"#,
        );
        let consume = chunks
            .iter()
            .find(|chunk| chunk.name.starts_with("Holder.consume<"))
            .expect("generic consuming specialization was not compiled");
        assert_eq!(
            consume
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::CallIdx as u8)
                .count(),
            1,
            "generic consuming callee must clean up its transferred receiver"
        );
    }

    #[test]
    fn panic_handler_keeps_shared_receiver_method_dependencies() {
        let chunks = compile(
            r#"struct PanicInfo { message: str, }
               impl PanicInfo {
                   fn message(self: &PanicInfo) str { ret self.message; }
               }
               @panic_handler
               fn handle(info: PanicInfo) ! {
                   var view: &PanicInfo = &info;
                   const message: str = view.message();
                   halt();
               }
               fn halt() ! { halt(); }
               fn main() void {}"#,
        );
        assert!(
            chunks.iter().any(|chunk| chunk.name == "PanicInfo.message"),
            "a method used only by a panic handler must remain reachable"
        );
    }

    #[test]
    fn explicit_exclusive_receiver_method_compiles_as_static_dispatch() {
        let chunks = compile(
            r#"struct Counter { value: i32, }
               impl Counter {
                   fn write(self: &Counter!) void { self.value = 2; }
               }
               fn main() void {
                   var counter = Counter { value: 1 };
                   counter.write();
               }"#,
        );
        let main_chunk = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert!(
            !main_chunk
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::CallReg as u8),
            "explicit exclusive receiver should use static dispatch"
        );
        assert!(
            chunks.iter().any(|chunk| chunk.name == "Counter.write"),
            "explicit exclusive receiver method was not compiled"
        );
    }

    #[test]
    fn trait_impl_method_is_compiled_with_mangled_name() {
        let chunks = compile(
            r#"trait Display { fn to_str(self: Num) str; }
               struct Num { val: i32, }
               impl Display for Num {
                   fn to_str(self: Num) str { ret "num"; }
               }
               fn main() void {
                   var n: Num = Num { val: 42 };
                   n.to_str();
                   ret;
               }"#,
        );
        assert!(
            chunks.iter().any(|c| c.name == "Num.to_str"),
            "trait impl method should be compiled as 'Num.to_str'"
        );
    }

    #[test]
    fn impl_method_with_args_passes_receiver_first() {
        // Verify that an impl method with (self + explicit args) is compiled correctly.
        // The method may be inlined, but dynamic dispatch must never be used for Named types.
        // We verify: (1) no VtblLoad, (2) Acc.add has param_count == 2 (receiver + n).
        let chunks = compile(
            r#"struct Acc { sum: i32, }
               impl Acc {
                   fn add(self: Acc, n: i32) i32 { ret self.sum + n; }
               }
               fn main() void {
                   var a: Acc = Acc { sum: 0 };
                   var r: i32 = a.add(5);
               }"#,
        );
        let main_chunk = chunks.iter().find(|c| c.name == "main").unwrap();
        assert!(
            !main_chunk
                .code
                .iter()
                .any(|i| i.opcode == Opcode::VtblLoad as u8),
            "a.add(5) on Named type should NOT use VtblLoad"
        );
        let add_chunk = chunks.iter().find(|c| c.name == "Acc.add").unwrap();
        assert_eq!(
            add_chunk.param_count, 2,
            "Acc.add must have param_count == 2 (self + n)"
        );
    }

    #[test]
    fn inherent_impl_parses_and_compiles() {
        // impl Type {} without 'for' keyword (inherent impl)
        let chunks = compile(
            r#"struct Box { val: i32, }
               impl Box {
                   fn get_val(self: Box) i32 { ret self.val; }
               }
               fn main() void {
                   var b: Box = Box { val: 1 };
                   b.get_val();
                   ret;
               }"#,
        );
        assert!(chunks.iter().any(|c| c.name == "Box.get_val"));
    }

    #[test]
    fn closure_produces_anonymous_chunk() {
        let chunks = compile(
            r#"fn main() void {
                var f = || 42;
                var x: i32 = f();
            }"#,
        );
        let closure_chunk = chunks
            .iter()
            .find(|c| c.name.starts_with("__quazi_closure_main_"))
            .unwrap();
        assert_eq!(
            closure_chunk.code.last().unwrap().opcode,
            Opcode::Ret as u8,
            "closure chunk must end with Ret"
        );
        assert_eq!(
            closure_chunk.param_count, 1,
            "no-capture closure has 1 param: hidden env ptr as r0"
        );
        let main_chunk = chunks.iter().find(|c| c.name == "main").unwrap();
        assert!(
            main_chunk
                .code
                .iter()
                .any(|i| i.opcode == Opcode::MovConst as u8),
            "expected MovConst for FnAddr in main"
        );
        assert!(
            main_chunk
                .code
                .iter()
                .any(|i| i.opcode == Opcode::CallReg as u8),
            "expected CallReg for indirect call in main"
        );
    }

    #[test]
    fn closure_capture_allocates_env_struct() {
        let chunks = compile(
            r#"fn main() void {
                var a: i32 = 1;
                var f = || a;
                var r: i32 = f();
            }"#,
        );
        let closure_chunk = chunks
            .iter()
            .find(|c| c.name.starts_with("__quazi_closure_main_"))
            .unwrap();
        // With one capture, param_count = 0 user params + 1 hidden env ptr = 1
        assert_eq!(
            closure_chunk.param_count, 1,
            "closure should have hidden env ptr param"
        );
        // The closure should load from the env struct (FieldLoad)
        assert!(
            closure_chunk
                .code
                .iter()
                .any(|i| i.opcode == Opcode::FieldLoad as u8),
            "expected FieldLoad for capture access in closure"
        );
        let main_chunk = chunks.iter().find(|c| c.name == "main").unwrap();
        // Main should allocate the env struct
        assert!(
            main_chunk
                .code
                .iter()
                .any(|i| i.opcode == Opcode::New as u8),
            "expected New for env struct allocation"
        );
        // Main should pass env ptr as hidden first arg (CallArg before fn_ptr load)
        assert!(
            main_chunk
                .code
                .iter()
                .any(|i| i.opcode == Opcode::CallArg as u8),
            "expected CallArg for hidden env ptr"
        );
    }

    #[test]
    fn captured_closure_reserves_hidden_and_user_parameter_registers() {
        let chunks = compile(
            r#"fn main() void {
                var a: i32 = 1;
                var b: i32 = 2;
                var add: fn(i32, i32) i32 = |x, y| a + b + x + y;
                var result: i32 = add(3, 4);
            }"#,
        );
        let closure = chunks
            .iter()
            .find(|chunk| chunk.name.starts_with("__quazi_closure_main_"))
            .expect("captured closure chunk");
        let loads = closure
            .code
            .iter()
            .filter(|instruction| instruction.opcode() == Some(Opcode::FieldLoad))
            .collect::<Vec<_>>();
        assert_eq!(loads.len(), 2);
        assert!(loads.iter().all(|instruction| instruction.ops[1] == 0));
        assert!(loads.iter().all(|instruction| instruction.ops[0] >= 3));
        assert_ne!(loads[0].ops[0], loads[1].ops[0]);
    }

    #[test]
    fn nested_closure_symbols_are_unique() {
        let chunks = compile(
            r#"fn invoke(callback: fn() i32) i32 { ret callback(); }
            fn main() void {
                var outer: fn() i32 = || invoke(|| 41);
                var result: i32 = outer();
            }"#,
        );
        let names = chunks
            .iter()
            .filter(|chunk| chunk.name.starts_with("__quazi_closure_"))
            .map(|chunk| chunk.name.clone())
            .collect::<Vec<_>>();
        let unique = names.iter().collect::<HashSet<_>>();
        assert_eq!(names.len(), 2);
        assert_eq!(unique.len(), names.len(), "closure symbols must be unique");
    }

    #[test]
    fn generated_callable_names_survive_other_target_bodies() {
        let source = r#"
@repr(C) type Callback = fn(i32) i32;
@cfg(target_os="windows")
fn earlier() i32 {
    const extra: fn() i32 = || 3;
    ret extra();
}
@export("increment") pub fn increment(value: i32) i32 { ret value + 1; }
fn main() i32 {
    const shared: fn() i32 = || 4;
    var total = shared();
    @cfg(target_os="windows") { total += earlier(); }
    unsafe {
        const callback: Callback = increment;
        total += callback(1);
    }
    ret total;
}
"#;
        let program = Parser::new(Lexer::new(source).tokenize()).parse().unwrap();
        let compile_for = |os: &str, abi: &str| {
            let target = crate::semantic::strip_cfg_for(&program, os, "x86_64", abi);
            let report = Analyzer::new().analyze_program(&target);
            assert!(report.errors.is_empty(), "{:?}", report.errors);
            Codegen::new(&report).compile_program(&target, &[]).unwrap()
        };
        let linux = compile_for("linux", "sysv");
        let windows = compile_for("windows", "win64");
        assert!(windows.iter().any(|chunk| chunk.name.starts_with("__quazi_closure_earlier_")));
        for prefix in ["__quazi_closure_main_", "__quazi_export_adapter_increment_"] {
            let common = linux.iter().find(|chunk| chunk.name.starts_with(prefix)).unwrap();
            assert!(windows.iter().any(|chunk| chunk.name == common.name), "{}", common.name);
        }
    }

    #[test]
    fn repeated_named_function_values_share_one_forwarder() {
        let chunks = compile(
            r#"fn one() i32 { ret 1; }
            fn main() void {
                var first: fn() i32 = one;
                var second: fn() i32 = one;
                var result: i32 = first() + second();
            }"#,
        );
        assert_eq!(
            chunks
                .iter()
                .filter(|chunk| chunk.name == "__quazi_fwd_one")
                .count(),
            1
        );
    }

    #[test]
    fn incremental_units_with_generated_companions_are_recompiled() {
        for companion in [
            "__quazi_closure_0",
            "__quazi_fwd_one",
            "__quazi_drop_List",
            "__quazi_export_adapter_increment_0",
        ] {
            let mut chunk = Chunk::new("owner");
            chunk
                .constants
                .push(ConstPoolEntry::FnAddr(companion.to_string()));
            assert!(
                chunk_requires_generated_companions(&chunk),
                "partial QZC restore must not separate an owner from {companion}"
            );
        }
    }

    #[test]
    fn nested_and_outer_named_function_values_share_one_forwarder() {
        let chunks = compile(
            r#"fn one() i32 { ret 1; }
            fn invoke(callback: fn() i32) i32 { ret callback(); }
            fn main() void {
                var outer: fn() i32 = one;
                var nested: fn() i32 = || invoke(one);
                var result: i32 = outer() + nested();
            }"#,
        );
        assert_eq!(
            chunks
                .iter()
                .filter(|chunk| chunk.name == "__quazi_fwd_one")
                .count(),
            1,
            "nested compiler buffers must share the program-wide forwarder"
        );
    }

    #[test]
    fn owned_function_environments_are_freed_on_scope_and_parameter_exit() {
        let chunks = compile(
            r#"fn consume(callback: fn() i32) void { callback(); }
            fn main() void {
                var local: fn() i32 = || 1;
                consume(local);
                (|| 2)();
            }"#,
        );
        let free_count = |chunk: &Chunk| {
            reachable_instructions(chunk)
                .into_iter()
                .filter(|instruction| {
                    instruction.opcode() == Some(Opcode::Intrinsic)
                        && instruction.ri16().1 == 4
                        && instruction.flags == 1
                })
                .count()
        };
        assert_eq!(
            chunks.iter().filter(|chunk| !is_pad_glue(chunk)).map(free_count).sum::<usize>(),
            2,
            "the transferred parameter and immediately-called temporary are each freed once"
        );
    }

    #[test]
    fn zero_argument_call_result_preserves_callee_environment_cleanup() {
        let chunks = compile(
            "fn main() void { var factory = || 7; var first = factory(); var second = factory(); }",
        );
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert_eq!(
            reachable_instructions(main)
                .into_iter()
                .filter(|instruction| {
                    instruction.opcode() == Some(Opcode::Intrinsic)
                        && instruction.ri16().1 == 4
                        && instruction.flags == 1
                })
                .count(),
            1,
            "consuming a zero-argument result must leave its borrowed callee owned by the binding"
        );
    }

    #[test]
    fn owned_function_replacement_frees_old_and_final_environments() {
        let chunks = compile(
            r#"fn main() void {
                var callback: fn() i32 = || 1;
                callback = || 2;
                (callback) = || 3;
                callback();
            }"#,
        );
        let free_count = chunks
            .iter()
            .filter(|chunk| !is_pad_glue(chunk))
            .flat_map(|chunk| body_code(chunk).iter())
            .filter(|instruction| {
                instruction.opcode() == Some(Opcode::Intrinsic)
                    && instruction.ri16().1 == 4
                    && instruction.flags == 1
            })
            .count();
        assert_eq!(
            free_count, 3,
            "direct/grouped replacement and scope exit each free one environment"
        );
    }

    #[test]
    fn returned_function_environment_transfers_to_the_caller() {
        let chunks = compile(
            r#"fn make(value: i32) fn() i32 { ret || value; }
            fn main() void {
                var callback: fn() i32 = make(41);
                callback();
            }"#,
        );
        let free_count = chunks
            .iter()
            .filter(|chunk| !is_pad_glue(chunk))
            .flat_map(|chunk| body_code(chunk).iter())
            .filter(|instruction| {
                instruction.opcode() == Some(Opcode::Intrinsic)
                    && instruction.ri16().1 == 4
                    && instruction.flags == 1
            })
            .count();
        assert_eq!(
            free_count, 1,
            "only the caller may free the returned environment"
        );
    }

    #[test]
    fn scalar_address_of_marks_one_address_taken_slot() {
        let chunks = compile(
            r#"fn main() i32 {
                var value: i32 = 7;
                var reference: &i32 = &value;
                ret reference;
            }"#,
        );
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        let address = main
            .code
            .iter()
            .find(|instruction| instruction.opcode == Opcode::Lea as u8)
            .expect("address-of should emit Lea");
        assert_eq!(address.flags, 1, "scalar address must pin exactly one slot");
    }

    #[test]
    fn byte_string_uses_exact_bytes_and_byte_loads() {
        let chunks = compile(
            r#"fn main() i32 {
                var value: bytes = b"A\xFF\0";
                ret value[1] as i32;
            }"#,
        );
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert!(main.constants.iter().any(
            |constant| matches!(constant, ConstPoolEntry::Bytes(bytes) if bytes == &[b'A', 0xff, 0])
        ));
        assert!(main.code.iter().any(|instruction| {
            instruction.opcode == Opcode::Load as u8 && instruction.mem_width() == MemWidth::Byte
        }));
    }

    #[test]
    fn dynamic_fixed_array_index_is_guarded_and_marks_the_full_register_block() {
        let chunks = compile(
            r#"
fn get(index: i64) i64 {
    var values = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    ret values[index];
}
"#,
        );
        let get = chunks.iter().find(|chunk| chunk.name == "get").unwrap();
        assert!(get.code.iter().any(|instruction| {
            instruction.opcode == Opcode::Lea as u8 && instruction.flags == 10
        }));
        assert!(
            get.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::Jb as u8)
        );
        assert!(
            get.code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::Trap as u8)
        );
    }

    #[test]
    fn dynamic_byte_index_loads_length_before_its_guard() {
        let chunks = compile(
            r#"
fn get(index: i64) u8 {
    var value = b"abc";
    ret value[index];
}
"#,
        );
        let get = chunks.iter().find(|chunk| chunk.name == "get").unwrap();
        let length_load = get
            .code
            .iter()
            .position(|instruction| {
                instruction.opcode == Opcode::Load as u8
                    && instruction.mem_width() == MemWidth::Qword
            })
            .expect("bytes indexing must load the stored length");
        let guard = get
            .code
            .iter()
            .position(|instruction| instruction.opcode == Opcode::Jb as u8)
            .expect("bytes indexing must branch only when in bounds");
        assert!(length_load < guard);
    }

    #[test]
    fn dynamic_fixed_array_writes_and_slice_reads_are_guarded() {
        let chunks = compile(
            r#"
fn update(index: i64) i64 {
    var values = [10, 20, 30, 40, 50, 60, 70, 80, 90];
    values[index] = 5;
    values[index] += 2;
    ret values[index];
}
fn slice_get(index: i64, ...values: i64) i64 {
    ret values[index];
}
"#,
        );
        let update = chunks.iter().find(|chunk| chunk.name == "update").unwrap();
        assert!(
            update
                .code
                .iter()
                .filter(|instruction| instruction.opcode == Opcode::Jb as u8)
                .count()
                >= 3
        );
        assert!(update.code.iter().any(|instruction| {
            instruction.opcode == Opcode::Lea as u8 && instruction.flags == 9
        }));

        let slice_get = chunks
            .iter()
            .find(|chunk| chunk.name == "slice_get")
            .unwrap();
        assert!(
            slice_get
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::Jb as u8)
        );
    }

    #[test]
    fn indexed_assignment_evaluates_its_value_once() {
        let chunks = compile(
            r#"
fn produce() i64 {
    var first = 40;
    var second = 2;
    ret first + second;
}
fn update(index: i64) i64 {
    var values: [i64; 3] = [0, 1, 2];
    values[index] = produce();
    ret values[index];
}
"#,
        );
        let produce_index = chunks
            .iter()
            .position(|chunk| chunk.name == "produce")
            .unwrap() as u16;
        let update = chunks.iter().find(|chunk| chunk.name == "update").unwrap();
        assert_eq!(
            update
                .code
                .iter()
                .filter(|instruction| {
                    instruction.opcode == Opcode::CallIdx as u8
                        && instruction.ri16().1 == produce_index
                })
                .count(),
            1
        );
    }

    #[test]
    fn initialized_binding_does_not_alias_its_source() {
        let chunks = compile(
            r#"
            fn update(value: f64) f64 {
                var estimate: f64 = value;
                estimate = estimate + 1.0;
                ret value + estimate;
            }
            "#,
        );
        let update = chunks.iter().find(|chunk| chunk.name == "update").unwrap();
        // Follow capture copies instead of requiring the parameter's original
        // register to be used directly by the final floating-point addition.
        let mut origins: HashMap<u8, u8> = HashMap::new();
        let mut distinct_parameter_read = false;
        for instruction in &update.code {
            let (dst, left, right) = instruction.rrr();
            let origin = |reg| origins.get(&reg).copied().unwrap_or(reg);
            if instruction.opcode == Opcode::Add as u8 && instruction.flags & FLOAT_FLAG != 0 {
                distinct_parameter_read |= (origin(left) == 0) != (origin(right) == 0);
            }
            if instruction.opcode == Opcode::Mov as u8 {
                origins.insert(dst, origin(left));
            } else if matches!(
                instruction.opcode(),
                Some(Opcode::Add | Opcode::MovI | Opcode::MovConst)
            ) {
                origins.insert(dst, dst);
            }
        }
        assert!(
            distinct_parameter_read,
            "parameter and updated binding must stay distinct"
        );
    }

    #[test]
    fn relational_jump_functions_are_not_inlined_without_target_remapping() {
        let chunks = compile(
            r#"
            fn ordered(a: i32, b: i32) bool { ret a <= b; }
            fn main() void {
                ordered(1, 2);
                ordered(2, 3);
                ordered(3, 4);
                ordered(4, 5);
            }
            "#,
        );
        let ordered_index = chunks
            .iter()
            .position(|chunk| chunk.name == "ordered")
            .expect("ordered function should remain in the table")
            as u16;
        let main = chunks.iter().find(|chunk| chunk.name == "main").unwrap();
        assert!(main.code.iter().any(|instruction| {
            instruction.opcode == Opcode::CallIdx as u8 && instruction.ri16().1 == ordered_index
        }));
    }

    #[test]
    fn float_comparison_and_negation_keep_float_flags() {
        let chunks = compile(
            r#"
            fn compare(a: f64, b: f64) bool { ret a < b; }
            fn below(a: f64, b: f64) bool {
                if (a < b) { ret true; }
                ret false;
            }
            fn negate(value: f64) f64 { ret -value; }
            "#,
        );
        let compare = chunks.iter().find(|chunk| chunk.name == "compare").unwrap();
        assert!(compare.code.iter().any(|instruction| {
            instruction.opcode == Opcode::Cmp as u8 && instruction.flags & FLOAT_FLAG != 0
        }));
        assert!(compare.code.iter().any(|instruction| {
            instruction.opcode == Opcode::Jl as u8 && instruction.flags & FLOAT_FLAG != 0
        }));
        let below = chunks.iter().find(|chunk| chunk.name == "below").unwrap();
        assert!(below.code.iter().any(|instruction| {
            instruction.opcode == Opcode::Jge as u8
                && instruction.flags & FLOAT_FLAG != 0
                && instruction.flags & NEGATED_COMPARE_FLAG != 0
        }));
        let negate = chunks.iter().find(|chunk| chunk.name == "negate").unwrap();
        assert!(negate.code.iter().any(|instruction| {
            instruction.opcode == Opcode::Neg as u8 && instruction.flags & FLOAT_FLAG != 0
        }));
    }

    #[test]
    fn integer_lowering_preserves_signedness() {
        let chunks = compile(
            r#"
            fn unsigned_div(a: u64, b: u64) u64 { ret a / b; }
            fn signed_div(a: i64, b: i64) i64 { ret a / b; }
            fn unsigned_mod(a: u64, b: u64) u64 { ret a % b; }
            fn signed_mod(a: i64, b: i64) i64 { ret a % b; }
            fn unsigned_compound(a: u64, b: u64) u64 {
                var value: u64 = a;
                value /= b;
                ret value;
            }
            fn signed_compound(a: i64, b: i64) i64 {
                var value: i64 = a;
                value %= b;
                ret value;
            }
            fn unsigned_less(a: u64, b: u64) bool { ret a < b; }
            fn signed_less(a: i64, b: i64) bool { ret a < b; }
            fn unsigned_branch(a: u64, b: u64) bool {
                if (a >= b) { ret true; }
                ret false;
            }
            fn unsigned_shift(a: u64, b: u64) u64 { ret a >> b; }
            fn signed_shift(a: i64, b: i64) i64 { ret a >> b; }
            "#,
        );
        let instruction = |function: &str, opcode: Opcode| {
            chunks
                .iter()
                .find(|chunk| chunk.name == function)
                .and_then(|chunk| {
                    chunk
                        .code
                        .iter()
                        .find(|instruction| instruction.opcode == opcode as u8)
                })
                .copied()
                .unwrap_or_else(|| panic!("{function} must contain {opcode:?}"))
        };

        for (unsigned, signed, opcode) in [
            ("unsigned_div", "signed_div", Opcode::Div),
            ("unsigned_mod", "signed_mod", Opcode::Mod),
            ("unsigned_less", "signed_less", Opcode::Jl),
        ] {
            assert_ne!(instruction(unsigned, opcode).flags & UNSIGNED_FLAG, 0);
            assert_eq!(instruction(signed, opcode).flags & UNSIGNED_FLAG, 0);
        }
        assert_ne!(
            instruction("unsigned_branch", Opcode::Jl).flags & UNSIGNED_FLAG,
            0
        );
        assert_ne!(
            instruction("unsigned_compound", Opcode::Div).flags & UNSIGNED_FLAG,
            0
        );
        assert_eq!(
            instruction("signed_compound", Opcode::Mod).flags & UNSIGNED_FLAG,
            0
        );
        instruction("unsigned_shift", Opcode::Shr);
        instruction("signed_shift", Opcode::Sar);
    }

    #[test]
    fn unsigned_constant_folding_uses_u64_semantics() {
        let chunks = compile(
            r#"
            fn quotient() u64 { ret ((-1) as u64) / 2; }
            fn high() u64 { ret (-1) as u64; }
            fn decimal_high() u64 { ret 18446744073709551615; }
            fn decimal_min() i64 { ret -9223372036854775808; }
            fn remainder() u64 { ret ((-1) as u64) % 2; }
            fn shift() u64 { ret ((-1) as u64) >> 63; }
            fn ordered() bool { ret ((-1) as u64) > 1; }
            "#,
        );
        let returned_constant = |function: &str| -> i64 {
            let chunk = chunks.iter().find(|chunk| chunk.name == function).unwrap();
            let ret = chunk.code.last().expect("function return");
            assert_eq!(ret.opcode, Opcode::Ret as u8);
            let return_reg = ret.ops[0];
            let definition = chunk
                .code
                .iter()
                .find(|instruction| {
                    matches!(instruction.opcode(), Some(Opcode::MovI | Opcode::MovConst))
                        && instruction.ri16().0 == return_reg
                })
                .expect("constant return value");
            let (_, value) = definition.ri16();
            if definition.opcode == Opcode::MovI as u8 {
                value as i64
            } else {
                match chunk.constants.get(value as usize) {
                    Some(ConstPoolEntry::Int(value)) => *value,
                    other => panic!("expected integer constant, got {other:?}"),
                }
            }
        };
        assert_eq!(returned_constant("quotient"), i64::MAX);
        assert_eq!(returned_constant("high"), -1);
        assert_eq!(returned_constant("decimal_high"), -1);
        assert_eq!(returned_constant("decimal_min"), i64::MIN);
        assert_eq!(returned_constant("remainder"), 1);
        assert_eq!(returned_constant("shift"), 1);
        assert_eq!(returned_constant("ordered"), 1);
    }

    #[test]
    fn try_preserves_payload_type_for_chained_inherent_method() {
        let chunks = compile(
            r#"
            struct Value { n: i32, }
            impl Value {
                fn increment(self: Value) i32 { ret self.n + 1; }
            }
            fn make() Result[Value, i32] { ret Ok(Value { n: 41 }); }
            fn answer() Result[i32, i32] { ret Ok(make()?.increment()); }
            "#,
        );
        let answer = chunks.iter().find(|chunk| chunk.name == "answer").unwrap();
        assert!(
            answer
                .code
                .iter()
                .all(|instruction| { instruction.opcode != Opcode::VtblLoad as u8 })
        );
    }
}

fn pattern_binds_names(pattern: &Pattern) -> bool {
    match &pattern.node {
        PatternKind::Bind(_) | PatternKind::RefBind(_) => true,
        PatternKind::Wildcard | PatternKind::Literal(_) => false,
        PatternKind::Variant { sub_patterns, .. } => sub_patterns.iter().any(pattern_binds_names),
        PatternKind::Struct { fields, .. } => fields.iter().any(|(_, sub)| pattern_binds_names(sub)),
    }
}

/// The drop action of a nested occurrence of a recursive type: a call to its
/// generated drop function.
fn recursive_drop(name: &str, type_args: &[Type]) -> DropAction {
    let ty = TypeKind::Named {
        name: name.to_string(),
        type_args: type_args.to_vec(),
    };
    let glue: String = ty
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    DropAction::RecursiveDrop {
        glue: format!("__quazi_drop_{glue}"),
        ty,
    }
}

/// The moved bits an assignment to a field of a struct local clears
/// (`FnCompiler::moved_field_bits`).
struct MovedFieldBits {
    guard: u8,
    /// The bit of the assigned field itself, when it has one.
    own: Option<u8>,
    /// The bits of the assigned field and every field nested in it.
    mask: u8,
    path: Vec<u16>,
    bits: Vec<Vec<u16>>,
}

/// Field offset paths of a structural plan, depth first: the bit of entry
/// `i` in a drop-guard mask is `1 << (i + 1)`.
fn structural_bit_paths(fields: &[StructuralFieldDrop]) -> Vec<Vec<u16>> {
    fn walk(fields: &[StructuralFieldDrop], prefix: &[u16], out: &mut Vec<Vec<u16>>) {
        for field in fields {
            let mut path = prefix.to_vec();
            path.push(field.offset);
            out.push(path.clone());
            if let DropAction::Structural(nested) = field.action.as_ref() {
                walk(nested, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(fields, &[], &mut out);
    out
}

/// A generic parameter bound to a user type with the same name (`T` bound to
/// `struct T`): after substitution the name denotes that type, not the
/// parameter.
fn binds_same_named(name: &str, bound: &TypeKind) -> bool {
    matches!(bound, TypeKind::Named { name: bound_name, type_args } if bound_name == name && type_args.is_empty())
}
