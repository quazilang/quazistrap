// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::lexer::Lexer;
use crate::lexer::token::TokenKind;
use crate::parser::Parser;
use crate::parser::ast::{ItemKind, Program};
use crate::semantic::{SourceFile, SourceTypeImport, item_should_include_for};

/// Compilation target used while resolving conditional imports.
#[derive(Debug, Clone, Copy)]
pub struct CfgTarget<'a> {
    pub os: &'a str,
    pub arch: &'a str,
    pub abi: &'a str,
}

fn host_cfg_target() -> CfgTarget<'static> {
    #[cfg(target_os = "windows")]
    let abi = "win64";
    #[cfg(not(target_os = "windows"))]
    let abi = "sysv";
    CfgTarget {
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        abi,
    }
}

pub struct LoadResult {
    pub merged_source: String,
    pub program: Program,
    pub loaded_files: Vec<PathBuf>,
    /// SHA-256 of the exact source text parsed for each canonical file path.
    pub source_hashes: HashMap<String, [u8; 32]>,
    /// Effective source text used for every canonical loaded path. Callers
    /// supplying in-memory overlays receive those exact texts after loader
    /// compatibility filtering, rather than needing to reread stale disk files.
    pub effective_sources: HashMap<PathBuf, String>,
    /// Function names declared in dependency (library) files.
    pub library_fn_names: HashSet<String>,
    /// Verified ownership records of QZI dependency callables (from the resolver).
    pub certified_effects: crate::bytecode::CertifiedEffects,
    /// Paths of files that were loaded from external modules (not user source).
    pub library_file_paths: Vec<PathBuf>,
    /// Character-index ranges within `merged_source` that belong to library files.
    pub library_char_ranges: Vec<std::ops::Range<usize>>,
    /// Per-file ranges and starting lines within `merged_source`.
    pub source_files: Vec<SourceFile>,
    /// (importer, importee) pairs from the final resolved pass — used for dep tree rendering.
    pub dep_edges: Vec<(PathBuf, PathBuf)>,
    /// Stable logical names used by dependency-tree output.
    pub display_names: HashMap<PathBuf, String>,
    /// Token count across user (non-library) source files.
    pub token_count: usize,
    /// Parse error message, if parsing failed. IO errors are returned as `Err` from the loader.
    pub parse_error: Option<String>,
    /// Paths of files that are treated as separate modules and whose top-level
    /// definitions are namespaced/mangled. This is every loaded file except the
    /// original entry files passed to the loader.
    pub namespaced_paths: HashSet<PathBuf>,
}

/// Operational outcome of a loader invocation that may be cancelled.
///
/// Cancellation is deliberately distinct from source, filesystem, and import
/// errors so editor callers can discard obsolete work without presenting an
/// invented diagnostic to the user.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum CancellableLoadError {
    Load(String),
    Cancelled,
}

impl From<String> for CancellableLoadError {
    fn from(error: String) -> Self {
        Self::Load(error)
    }
}

impl CancellableLoadError {
    fn into_load_error(self) -> String {
        match self {
            Self::Load(error) => error,
            Self::Cancelled => unreachable!("the infallible loader checkpoint cannot cancel"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModuleSpec {
    pub name: String,
    pub root: PathBuf,
    pub src_dir: PathBuf,
    pub entry: PathBuf,
    /// Whether declarations in `entry` belong directly to the package namespace.
    pub entry_is_package_root: bool,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ModuleResolver {
    pub modules: HashMap<String, ModuleSpec>,
    /// Verified ownership records of QZI dependency callables, by the
    /// namespaced name the importing program uses.
    pub certified_effects: crate::bytecode::CertifiedEffects,
}

impl ModuleResolver {
    pub fn insert(&mut self, spec: ModuleSpec) -> Result<(), String> {
        if let Some(existing) = self.modules.get(&spec.name) {
            if existing.root != spec.root {
                return Err(format!(
                    "module name conflict for '{}': {} vs {}",
                    spec.name,
                    existing.root.to_string_lossy(),
                    spec.root.to_string_lossy()
                ));
            }
            return Ok(());
        }
        self.modules.insert(spec.name.clone(), spec);
        Ok(())
    }
}

/// Load one or more entry files, recursively resolving local imports.
/// Local import: `import foo.bar` where `foo.qz` exists next to the importing file.
/// Sources are merged in dependency-first order so definitions precede their uses.
pub fn load_programs(entries: &[PathBuf]) -> Result<LoadResult, String> {
    load_programs_with_resolver(entries, None)
}

/// Load one or more entry files using an optional module resolver.
pub fn load_programs_with_resolver(
    entries: &[PathBuf],
    resolver: Option<&ModuleResolver>,
) -> Result<LoadResult, String> {
    load_programs_configured(entries, resolver, true, &[])
}

pub fn load_programs_configured(
    entries: &[PathBuf],
    resolver: Option<&ModuleResolver>,
    include_std: bool,
    additional_roots: &[PathBuf],
) -> Result<LoadResult, String> {
    load_programs_configured_for_target(
        entries,
        resolver,
        include_std,
        additional_roots,
        host_cfg_target(),
    )
}

/// Load sources after excluding imports disabled for `target`.
pub fn load_programs_configured_for_target(
    entries: &[PathBuf],
    resolver: Option<&ModuleResolver>,
    include_std: bool,
    additional_roots: &[PathBuf],
    target: CfgTarget<'_>,
) -> Result<LoadResult, String> {
    load_programs_configured_with_overlays_for_target(
        entries,
        resolver,
        include_std,
        additional_roots,
        target,
        &HashMap::new(),
    )
}

/// Load sources with canonical-path source overrides, used by editor clients
/// to analyze unsaved buffers using the same import graph as a normal build.
pub fn load_programs_configured_with_overlays_for_target(
    entries: &[PathBuf],
    resolver: Option<&ModuleResolver>,
    include_std: bool,
    additional_roots: &[PathBuf],
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
) -> Result<LoadResult, String> {
    load_programs_configured_with_overlays_for_target_with_checkpoint(
        entries,
        resolver,
        include_std,
        additional_roots,
        target,
        overrides,
        &mut || Ok(()),
    )
    .map_err(CancellableLoadError::into_load_error)
}

/// Cancellable counterpart to
/// [`load_programs_configured_with_overlays_for_target`], used by editor
/// requests whose result becomes irrelevant when the request is cancelled.
pub fn load_programs_configured_with_overlays_for_target_cancellable(
    entries: &[PathBuf],
    resolver: Option<&ModuleResolver>,
    include_std: bool,
    additional_roots: &[PathBuf],
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    cancellation: &crate::cancel::CancellationToken,
) -> Result<LoadResult, CancellableLoadError> {
    load_programs_configured_with_overlays_for_target_with_checkpoint(
        entries,
        resolver,
        include_std,
        additional_roots,
        target,
        overrides,
        &mut || {
            cancellation
                .check()
                .map_err(|_| CancellableLoadError::Cancelled)
        },
    )
}

fn load_programs_configured_with_overlays_for_target_with_checkpoint(
    entries: &[PathBuf],
    resolver: Option<&ModuleResolver>,
    include_std: bool,
    additional_roots: &[PathBuf],
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<LoadResult, CancellableLoadError> {
    let collection = collect_configured_sources(
        entries,
        resolver,
        include_std,
        additional_roots,
        target,
        overrides,
        checkpoint,
    )?;
    finalize_sources(collection, checkpoint)
}

fn collect_configured_sources(
    entries: &[PathBuf],
    resolver: Option<&ModuleResolver>,
    include_std: bool,
    additional_roots: &[PathBuf],
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<SourceCollection, CancellableLoadError> {
    checkpoint()?;
    let effective_resolver = resolver_with_builtin_modules(resolver, include_std);

    // Auto-inject prelude before user entries (as a library file).
    let prelude_path: Option<PathBuf> = include_std
        .then_some(())
        .and(
            effective_resolver
                .as_ref()
                .and_then(|r| r.modules.get("prelude")),
        )
        .and_then(|spec| {
            let mod_entry = spec.src_dir.join("mod.qz");
            if mod_entry.exists() {
                return Some(mod_entry);
            }
            let flat = spec.src_dir.join("prelude.qz");
            if flat.exists() { Some(flat) } else { None }
        });

    collect_sources_with_prelude(
        entries,
        effective_resolver.as_ref(),
        prelude_path.as_deref(),
        additional_roots,
        true,
        target,
        overrides,
        checkpoint,
    )
}

/// Resolve conditional imports for all targets, then establish one source
/// snapshot and one parsed syntax tree. The current scalar consumers get
/// target-specific ordered views of that syntax with shared coordinates.
pub fn load_programs_for_targets(
    entries: &[PathBuf],
    resolver: Option<&ModuleResolver>,
    include_std: bool,
    targets: &[CfgTarget<'_>],
) -> Result<Vec<LoadResult>, String> {
    let overrides = HashMap::new();
    let collections = targets
        .iter()
        .map(|target| {
            collect_configured_sources(
                entries,
                resolver,
                include_std,
                &[],
                *target,
                &overrides,
                &mut || Ok(()),
            )
            .map_err(|error| format!("{}: {}", target.os, error.into_load_error()))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut merged_sources = Vec::new();
    let mut source_indices = HashMap::new();
    let mut library_paths = HashSet::new();
    let mut entry_paths = HashSet::new();
    let mut module_name_overrides = HashMap::new();
    for collection in &collections {
        library_paths.extend(collection.library_paths.iter().cloned());
        entry_paths.extend(collection.entry_paths.iter().cloned());
        module_name_overrides.extend(collection.module_name_overrides.clone());
        for (path, source) in &collection.sources {
            if let Some(&index) = source_indices.get(path) {
                let (_, snapshot): &(PathBuf, String) = &merged_sources[index];
                if snapshot != source {
                    return Err(format!(
                        "source changed during target resolution: {}",
                        path.display()
                    ));
                }
            } else {
                source_indices.insert(path.clone(), merged_sources.len());
                merged_sources.push((path.clone(), source.clone()));
            }
        }
    }
    let shared = finalize_sources(
        SourceCollection {
            sources: merged_sources,
            library_paths,
            dep_edges: Vec::new(),
            module_name_overrides,
            module_specs: Vec::new(),
            entry_paths,
            prelude_entry: None,
            runtime_string: None,
            runtime_panic: None,
            type_imports: HashMap::new(),
            certified_effects: Default::default(),
        },
        &mut || Ok(()),
    )
    .map_err(CancellableLoadError::into_load_error)?;
    if let Some(error) = &shared.parse_error {
        return Err(error.clone());
    }
    let mut items_by_source = vec![Vec::new(); shared.source_files.len()];
    for item in &shared.program.items {
        let index = shared
            .source_files
            .partition_point(|file| file.start <= item.span.start);
        let source = index
            .checked_sub(1)
            .filter(|&i| {
                shared.source_files[i].contains(item.span)
                    && item.span.end <= shared.source_files[i].end
            })
            .ok_or_else(|| "parsed item has no source in the shared program".to_string())?;
        items_by_source[source].push(item);
    }

    let mut outputs = Vec::new();
    for collection in collections {
        let mut items = Vec::new();
        let mut source_files = Vec::with_capacity(collection.sources.len());
        let mut loaded_files = Vec::with_capacity(collection.sources.len());
        let mut library_file_paths = Vec::new();
        let mut library_char_ranges = Vec::new();
        let mut namespaced_paths = HashSet::new();
        let mut effective_sources = HashMap::new();
        let mut source_hashes = HashMap::new();
        let mut display_names = HashMap::new();
        for (path, _) in &collection.sources {
            let index = source_indices[path];
            items.extend(items_by_source[index].iter().map(|item| (*item).clone()));
            let mut file = shared.source_files[index].clone();
            file.module_name = collection.module_name_overrides.get(path).cloned();
            file.implicit_prelude = collection.prelude_entry.as_ref() == Some(path);
            file.runtime_string = collection
                .runtime_string
                .as_ref()
                .and_then(|(defining, name)| (defining == path).then(|| name.clone()));
            file.runtime_panic = collection
                .runtime_panic
                .as_ref()
                .and_then(|(defining, name)| (defining == path).then(|| name.clone()));
            file.type_imports = rebase_type_imports(
                collection.type_imports.get(path),
                file.start,
                file.line_start,
            );
            if collection.library_paths.contains(path) {
                library_file_paths.push(path.clone());
                library_char_ranges.push(file.start..file.end);
            }
            if !collection.entry_paths.contains(path) {
                namespaced_paths.insert(path.clone());
                if let Some(name) = logical_module_name(path, &collection.module_specs) {
                    display_names.insert(path.clone(), name);
                }
            }
            source_hashes.insert(file.path.clone(), shared.source_hashes[&file.path]);
            effective_sources.insert(path.clone(), shared.effective_sources[path].clone());
            loaded_files.push(path.clone());
            source_files.push(file);
        }
        source_files.sort_unstable_by_key(|file| file.start);
        let program = Program {
            items,
            span: shared.program.span,
        };
        let library_fn_names =
            collect_library_function_names(&program, &source_files, &namespaced_paths, &mut || {
                Ok(())
            })
            .map_err(CancellableLoadError::into_load_error)?;
        outputs.push(LoadResult {
            merged_source: shared.merged_source.clone(),
            program,
            loaded_files,
            source_hashes,
            effective_sources,
            library_fn_names,
            certified_effects: collection.certified_effects,
            library_file_paths,
            library_char_ranges,
            source_files,
            dep_edges: collection.dep_edges,
            display_names,
            token_count: shared.token_count,
            parse_error: None,
            namespaced_paths,
        });
    }
    Ok(outputs)
}

/// Every supported target's import closure as one program: each file once,
/// in shared source coordinates, with the mask of targets that load it
/// (aligned with `source_files`). Conditional syntax inside the files is kept
/// for the target-view pass.
pub fn load_program_for_all_targets(
    entries: &[PathBuf],
    resolver: Option<&ModuleResolver>,
    include_std: bool,
    targets: &[CfgTarget<'_>],
) -> Result<(LoadResult, Vec<u8>), String> {
    assert!((1..=8).contains(&targets.len()));
    let views = load_programs_for_targets(entries, resolver, include_std, targets)?;
    let mut views = views.into_iter().enumerate();
    let (_, mut union) = views.next().expect("at least one target");
    let mut masks = vec![1u8; union.source_files.len()];
    let mut seen_items: HashSet<(usize, usize)> = union
        .program
        .items
        .iter()
        .map(|item| (item.span.start, item.span.end))
        .collect();
    let import_key = |import: &SourceTypeImport| format!("{import:?}");
    for (bit, view) in views {
        for file in view.source_files {
            match union.source_files.iter().position(|known| known.path == file.path) {
                Some(index) => {
                    masks[index] |= 1 << bit;
                    let known = &mut union.source_files[index];
                    if known.module_name != file.module_name
                        || known.implicit_prelude != file.implicit_prelude
                        || known.runtime_string != file.runtime_string
                        || known.runtime_panic != file.runtime_panic
                    {
                        return Err(format!(
                            "{} has a different module identity for {}; a QZI needs one",
                            file.path, targets[bit].os
                        ));
                    }
                    let existing: HashSet<String> =
                        known.type_imports.iter().map(import_key).collect();
                    for import in file.type_imports {
                        if !existing.contains(&import_key(&import)) {
                            known.type_imports.push(import);
                        }
                    }
                }
                None => {
                    union.source_files.push(file);
                    masks.push(1 << bit);
                }
            }
        }
        for item in view.program.items {
            if seen_items.insert((item.span.start, item.span.end)) {
                union.program.items.push(item);
            }
        }
        for path in view.loaded_files {
            if !union.loaded_files.contains(&path) {
                union.loaded_files.push(path);
            }
        }
        for path in view.library_file_paths {
            if !union.library_file_paths.contains(&path) {
                union.library_file_paths.push(path);
            }
        }
        for range in view.library_char_ranges {
            if !union.library_char_ranges.contains(&range) {
                union.library_char_ranges.push(range);
            }
        }
        for edge in view.dep_edges {
            if !union.dep_edges.contains(&edge) {
                union.dep_edges.push(edge);
            }
        }
        union.source_hashes.extend(view.source_hashes);
        union.effective_sources.extend(view.effective_sources);
        union.library_fn_names.extend(view.library_fn_names);
        for (name, record) in view.certified_effects {
            crate::bytecode::merge_certified_effect(&mut union.certified_effects, name, record);
        }
        union.display_names.extend(view.display_names);
        union.namespaced_paths.extend(view.namespaced_paths);
    }
    let mut order: Vec<usize> = (0..union.source_files.len()).collect();
    order.sort_by_key(|&index| union.source_files[index].start);
    union.source_files = order.iter().map(|&index| union.source_files[index].clone()).collect();
    let masks = order.iter().map(|&index| masks[index]).collect();
    union.program.items.sort_by_key(|item| item.span.start);
    union.library_char_ranges.sort_by_key(|range| range.start);
    Ok((union, masks))
}

struct SourceCollection {
    sources: Vec<(PathBuf, String)>,
    library_paths: HashSet<PathBuf>,
    dep_edges: Vec<(PathBuf, PathBuf)>,
    /// Configured package entries use the package name, not `lib`/`src`, as namespace.
    module_name_overrides: HashMap<PathBuf, String>,
    module_specs: Vec<ModuleSpec>,
    /// Canonicalized paths of the original entry files; everything else is a
    /// dependency and gets namespaced/mangled.
    entry_paths: HashSet<PathBuf>,
    prelude_entry: Option<PathBuf>,
    runtime_string: Option<(PathBuf, String)>,
    runtime_panic: Option<(PathBuf, String)>,
    type_imports: HashMap<PathBuf, Vec<SourceTypeImport>>,
    certified_effects: crate::bytecode::CertifiedEffects,
}

fn collect_sources_with_prelude(
    entries: &[PathBuf],
    resolver: Option<&ModuleResolver>,
    prelude: Option<&Path>,
    additional_roots: &[PathBuf],
    strict: bool,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<SourceCollection, CancellableLoadError> {
    checkpoint()?;
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut sources: Vec<(PathBuf, String)> = Vec::new();
    let mut library_paths: HashSet<PathBuf> = HashSet::new();
    let mut dep_edges: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut entry_paths: HashSet<PathBuf> = HashSet::new();
    let module_name_overrides = resolver
        .into_iter()
        .flat_map(|resolver| resolver.modules.values())
        .filter(|spec| spec.entry_is_package_root)
        .filter_map(|spec| {
            spec.entry
                .canonicalize()
                .ok()
                .map(|entry| (entry, spec.name.clone()))
        })
        .collect();
    let module_specs = resolver
        .into_iter()
        .flat_map(|resolver| resolver.modules.values().cloned())
        .collect();

    if let Some(p) = prelude {
        collect(
            p,
            true,
            &mut visited,
            &mut sources,
            &mut library_paths,
            resolver,
            strict,
            &mut dep_edges,
            target,
            overrides,
            checkpoint,
        )?;
    }

    for entry in entries {
        checkpoint()?;
        let canonical = entry
            .canonicalize()
            .map_err(|e| format!("cannot resolve '{}': {}", entry.display(), e))?;
        entry_paths.insert(canonical);
        collect(
            entry,
            false,
            &mut visited,
            &mut sources,
            &mut library_paths,
            resolver,
            strict,
            &mut dep_edges,
            target,
            overrides,
            checkpoint,
        )?;
    }

    for root in additional_roots {
        checkpoint()?;
        collect(
            root,
            false,
            &mut visited,
            &mut sources,
            &mut library_paths,
            resolver,
            strict,
            &mut dep_edges,
            target,
            overrides,
            checkpoint,
        )?;
    }

    let runtime_string = match prelude {
        Some(path) => resolve_runtime_string_export(path, resolver, target, overrides, checkpoint)?,
        None => None,
    };
    if let Some((path, _)) = &runtime_string {
        if !visited.contains(path) {
            return Err("selected prelude String declaration was not loaded"
                .to_string()
                .into());
        }
    }
    let runtime_panic = match prelude {
        Some(path) => {
            resolve_public_export(path, "panic", resolver, target, overrides, checkpoint)?
        }
        None => None,
    };
    if let Some((path, _)) = &runtime_panic {
        if !visited.contains(path) {
            return Err("selected prelude panic declaration was not loaded"
                .to_string()
                .into());
        }
    }

    let type_imports =
        collect_type_import_provenance(&sources, resolver, target, overrides, checkpoint)?;
    let prelude_entry = prelude
        .map(|path| {
            path.canonicalize()
                .map_err(|error| format!("cannot resolve prelude '{}': {error}", path.display()))
        })
        .transpose()?;

    Ok(SourceCollection {
        sources,
        library_paths,
        dep_edges,
        module_name_overrides,
        module_specs,
        entry_paths,
        prelude_entry,
        runtime_string,
        runtime_panic,
        type_imports,
        certified_effects: resolver
            .map(|resolver| resolver.certified_effects.clone())
            .unwrap_or_default(),
    })
}

/// Authenticate a runtime role from the selected prelude's export graph, never
/// from a basename or an arbitrary declaration spelling. The bounded worklist
/// also handles cyclic public gateways without recursive stack growth.
fn resolve_runtime_string_export(
    prelude: &Path,
    resolver: Option<&ModuleResolver>,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<Option<(PathBuf, String)>, CancellableLoadError> {
    resolve_public_export(prelude, "String", resolver, target, overrides, checkpoint)
}

fn resolve_public_export(
    entry: &Path,
    exported_name: &str,
    resolver: Option<&ModuleResolver>,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<Option<(PathBuf, String)>, CancellableLoadError> {
    resolve_public_export_with_budget(
        entry,
        exported_name,
        resolver,
        target,
        overrides,
        &mut 4096,
        &mut HashMap::new(),
        checkpoint,
    )
}

fn resolve_public_export_with_budget(
    entry: &Path,
    exported_name: &str,
    resolver: Option<&ModuleResolver>,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    remaining: &mut usize,
    parsed: &mut HashMap<PathBuf, (String, Program)>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<Option<(PathBuf, String)>, CancellableLoadError> {
    use crate::parser::ast::ImportItems;
    let mut pending = vec![(entry.to_path_buf(), exported_name.to_string())];
    let mut seen = HashSet::new();
    let mut found = None;
    let mut work = 0usize;
    while let Some((path, name)) = pending.pop() {
        checkpoint()?;
        work += 1;
        if *remaining == 0 || work > 4096 {
            return Err("public export resolution exceeded its work budget"
                .to_string()
                .into());
        }
        *remaining -= 1;
        let path = path
            .canonicalize()
            .map_err(|error| format!("cannot resolve '{}': {error}", path.display()))?;
        if !seen.insert((path.clone(), name.clone())) {
            continue;
        }
        if !parsed.contains_key(&path) {
            let source = source_for_path_with_checkpoint(&path, overrides, checkpoint)?;
            let Ok(program) = parse_source_with_checkpoint(&source, checkpoint)? else {
                continue;
            };
            parsed.insert(path.clone(), (source, program));
        }
        let (source, program) = parsed.get(&path).unwrap();
        for item in &program.items {
            checkpoint()?;
            work += 1;
            if *remaining == 0 || work > 4096 {
                return Err("public export resolution exceeded its work budget"
                    .to_string()
                    .into());
            }
            *remaining -= 1;
            if !item_is_enabled(item, target) {
                continue;
            }
            let public_name = match &item.node {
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
                }
                | ItemKind::ForeignGlobal {
                    name, public: true, ..
                }
                | ItemKind::Fn {
                    name, pub_fn: true, ..
                } => Some(name),
                _ => None,
            };
            if public_name == Some(&name) {
                let identity = (path.clone(), name.clone());
                if found.as_ref().is_some_and(|previous| previous != &identity) {
                    return Err("ambiguous public exports".to_string().into());
                }
                found = Some(identity);
            }
            let ItemKind::Import(import) = &item.node else {
                continue;
            };
            if !import.pub_import {
                continue;
            }
            if let Some((head, tail)) = name.split_once('.') {
                let original = match &import.items {
                    ImportItems::Single(original) if original == head => Some(original),
                    ImportItems::Aliased(original, alias) if alias == head => Some(original),
                    ImportItems::Multiple(names) => names.iter().find(|name| name.as_str() == head),
                    _ => None,
                };
                if let Some(original) = original {
                    if let Some(namespace) =
                        imported_namespace_entry(&path, import, original, resolver)
                    {
                        pending.push((namespace, tail.to_string()));
                    }
                }
            }
            let original = match &import.items {
                ImportItems::Single(original) if original == &name => original,
                ImportItems::Aliased(original, alias) if alias == &name => original,
                ImportItems::Multiple(names) if names.contains(&name) => &name,
                ImportItems::All => &name,
                _ => continue,
            };
            for dependency in import_export_entries(
                &path, import, item.span, &source, resolver, target, overrides, checkpoint,
            )? {
                pending.push((dependency, original.clone()));
            }
        }
    }
    Ok(found)
}

fn imported_namespace_entry(
    file: &Path,
    import: &crate::parser::ast::ImportPath,
    name: &str,
    resolver: Option<&ModuleResolver>,
) -> Option<PathBuf> {
    let mut module = file.parent().unwrap_or(Path::new(".")).to_path_buf();
    let mut segments = import.path.clone();
    segments.push(name.to_string());
    if !import.relative {
        if let Some(spec) = segments
            .first()
            .and_then(|base| resolver.and_then(|resolver| resolver.modules.get(base)))
        {
            module = spec.src_dir.clone();
            segments.remove(0);
            if segments.is_empty() {
                return Some(spec.entry.clone());
            }
        }
    }
    for segment in segments {
        module.push(segment);
    }
    if module.with_extension("qz").is_file() {
        Some(module.with_extension("qz"))
    } else if module.join("mod.qz").is_file() {
        Some(module.join("mod.qz"))
    } else {
        None
    }
}

/// Keep the actual imported gateway instead of reducing its path to a module
/// basename or skipping an intermediate public alias.
fn import_export_entries(
    file: &Path,
    import: &crate::parser::ast::ImportPath,
    span: crate::parser::ast::Span,
    source: &str,
    resolver: Option<&ModuleResolver>,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<Vec<PathBuf>, CancellableLoadError> {
    checkpoint()?;
    let mut module = file.parent().unwrap_or(Path::new(".")).to_path_buf();
    let mut segments = import.path.as_slice();
    if !import.relative {
        if let Some(spec) = segments
            .first()
            .and_then(|base| resolver.and_then(|r| r.modules.get(base)))
        {
            module = spec.src_dir.clone();
            segments = &segments[1..];
            if segments.is_empty() {
                return Ok(vec![spec.entry.clone()]);
            }
        }
    }
    for segment in segments {
        module.push(segment);
    }
    if !segments.is_empty() && module.with_extension("qz").is_file() {
        return Ok(vec![module.with_extension("qz")]);
    }
    if !segments.is_empty() && module.join("mod.qz").is_file() {
        return Ok(vec![module.join("mod.qz")]);
    }
    let import_source: String = source
        .chars()
        .skip(span.start)
        .take(span.end - span.start)
        .collect();
    Ok(local_import_paths(
        file,
        &import_source,
        resolver,
        false,
        target,
        overrides,
        checkpoint,
    )?
    .into_iter()
    .map(|(path, _)| path)
    .collect())
}

fn collect_type_import_provenance(
    sources: &[(PathBuf, String)],
    resolver: Option<&ModuleResolver>,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<HashMap<PathBuf, Vec<SourceTypeImport>>, CancellableLoadError> {
    use crate::parser::ast::ImportItems;
    let mut programs = Vec::new();
    let mut candidates = std::collections::BTreeSet::new();
    let mut declarations = HashSet::new();
    for (file, source) in sources {
        checkpoint()?;
        let Ok(program) = parse_source_with_checkpoint(source, checkpoint)? else {
            continue;
        };
        for item in &program.items {
            checkpoint()?;
            if !item_is_enabled(item, target) {
                continue;
            }
            match &item.node {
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
                } => {
                    candidates.insert(name.clone());
                    declarations.insert((file.clone(), name.clone()));
                }
                ItemKind::Import(import) if import.pub_import => match &import.items {
                    ImportItems::Single(name) | ImportItems::Aliased(_, name) => {
                        candidates.insert(name.clone());
                    }
                    ImportItems::Multiple(names) => candidates.extend(names.iter().cloned()),
                    ImportItems::All => {}
                },
                _ => {}
            }
        }
        programs.push((file, source, program));
    }
    let mut result = HashMap::new();
    let mut cache: HashMap<(PathBuf, String), Option<(PathBuf, String)>> = HashMap::new();
    let mut parsed: HashMap<_, _> = programs
        .iter()
        .map(|(file, source, program)| ((*file).clone(), ((*source).clone(), program.clone())))
        .collect();
    let mut sites = 0usize;
    let mut remaining = 1_000_000usize;
    for (file, source, program) in programs {
        checkpoint()?;
        // Include actual source-qualified requests through nested public
        // namespaces without enumerating an unbounded namespace product.
        let tokens = Lexer::new(source).tokenize();
        let mut qualified = std::collections::BTreeSet::new();
        for start in 0..tokens.len() {
            checkpoint()?;
            let TokenKind::Ident(first) = &tokens[start].kind else {
                continue;
            };
            let mut spelling = first.clone();
            let mut cursor = start;
            for _ in 0..64 {
                if !matches!(
                    tokens.get(cursor + 1).map(|token| &token.kind),
                    Some(TokenKind::Dot)
                ) {
                    break;
                }
                let Some(TokenKind::Ident(next)) = tokens.get(cursor + 2).map(|token| &token.kind)
                else {
                    break;
                };
                spelling.push('.');
                spelling.push_str(next);
                qualified.insert(spelling.clone());
                cursor += 2;
                if qualified.len() > 65_536 {
                    return Err("qualified source type request budget exceeded"
                        .to_string()
                        .into());
                }
            }
        }
        let mut proofs = Vec::new();
        for item in &program.items {
            checkpoint()?;
            let ItemKind::Import(import) = &item.node else {
                continue;
            };
            if !item_is_enabled(item, target) {
                continue;
            }
            let selected: Vec<_> = match &import.items {
                ImportItems::Single(name) => vec![(name, name)],
                ImportItems::Aliased(name, alias) => vec![(name, alias)],
                ImportItems::Multiple(names) => names.iter().map(|name| (name, name)).collect(),
                ImportItems::All => candidates.iter().map(|name| (name, name)).collect(),
            };
            let selector_spans = if matches!(import.items, ImportItems::All) {
                vec![item.span; selected.len()]
            } else {
                import.selector_spans.clone()
            };
            for ((name, local), selector_span) in selected.into_iter().zip(&selector_spans) {
                checkpoint()?;
                let mut queries = Vec::new();
                for entry in import_export_entries(
                    file, import, item.span, source, resolver, target, overrides, checkpoint,
                )? {
                    queries.push((entry, name.clone(), local.clone()));
                }
                // A selector can denote a namespace rather than a declaration.
                // Resolve the full source path, including its final segment.
                let namespace = imported_namespace_entry(file, import, name, resolver);
                if !matches!(import.items, ImportItems::All) {
                    if let Some(entry) = namespace {
                        let prefix = format!("{local}.");
                        for spelling in &qualified {
                            if let Some(suffix) = spelling.strip_prefix(&prefix) {
                                queries.push((entry.clone(), suffix.to_string(), spelling.clone()));
                            }
                        }
                        for candidate in &candidates {
                            queries.push((
                                entry.clone(),
                                candidate.clone(),
                                format!("{local}.{candidate}"),
                            ));
                        }
                    }
                }
                for (entry, exported, source_name) in queries {
                    checkpoint()?;
                    sites += 1;
                    if sites > 65_536 {
                        return Err("source import provenance query budget exceeded"
                            .to_string()
                            .into());
                    }
                    let entry = entry.canonicalize().map_err(|error| {
                        format!("cannot resolve '{}': {error}", entry.display())
                    })?;
                    let key = (entry.clone(), exported.clone());
                    let identity = if let Some(identity) = cache.get(&key) {
                        identity.clone()
                    } else {
                        let identity = resolve_public_export_with_budget(
                            &entry,
                            &exported,
                            resolver,
                            target,
                            overrides,
                            &mut remaining,
                            &mut parsed,
                            checkpoint,
                        )?;
                        cache.insert(key, identity.clone());
                        identity
                    };
                    let Some((path, name)) = identity else {
                        continue;
                    };
                    if !declarations.contains(&(path.clone(), name.clone())) {
                        continue;
                    }
                    if proofs.iter().any(|proof: &SourceTypeImport| {
                        proof.source_name == source_name
                            && (proof.target_path != path.to_string_lossy()
                                || proof.target_name != name)
                    }) {
                        return Err(format!("ambiguous import source for `{source_name}`").into());
                    }
                    proofs.push(SourceTypeImport {
                        selector_span: *selector_span,
                        source_name,
                        target_path: path.to_string_lossy().into_owned(),
                        target_name: name,
                    });
                }
            }
        }
        result.insert(file.clone(), proofs);
    }
    Ok(result)
}

fn finalize_sources(
    collection: SourceCollection,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<LoadResult, CancellableLoadError> {
    checkpoint()?;
    let SourceCollection {
        mut sources,
        library_paths,
        dep_edges,
        module_name_overrides,
        module_specs,
        entry_paths,
        prelude_entry,
        runtime_string,
        runtime_panic,
        type_imports,
        certified_effects,
    } = collection;

    // Capture exactly what was read from disk before compatibility filtering
    // rewrites the in-memory source used by the merged parser.
    let mut source_hashes = HashMap::with_capacity(sources.len());
    for (path, source) in &sources {
        checkpoint()?;
        source_hashes.insert(
            path.to_string_lossy().into_owned(),
            Sha256::digest(source.as_bytes()).into(),
        );
    }

    let mut namespaced_paths = HashSet::with_capacity(sources.len());
    let mut display_names = HashMap::new();
    for (path, _) in &sources {
        checkpoint()?;
        if !entry_paths.contains(path) {
            namespaced_paths.insert(path.clone());
            if let Some(name) = logical_module_name(path, &module_specs) {
                display_names.insert(path.clone(), name);
            }
        }
    }

    let user_fn_names =
        collect_user_function_names(&sources, &library_paths, &entry_paths, checkpoint)?;
    let explicitly_imported_names =
        collect_explicit_library_import_names(&sources, &library_paths, checkpoint)?;
    let shadowed_library_fn_names: HashSet<String> = user_fn_names
        .difference(&explicitly_imported_names)
        .cloned()
        .collect();

    if !shadowed_library_fn_names.is_empty() {
        for (path, src) in &mut sources {
            checkpoint()?;
            // Namespaced (library) files use module-qualified function names,
            // so bare-name shadowing is no longer a concern there.
            if library_paths.contains(path) && !namespaced_paths.contains(path) {
                *src =
                    remove_shadowed_library_functions(src, &shadowed_library_fn_names, checkpoint)?;
            }
        }
    }

    let loaded_files: Vec<PathBuf> = sources.iter().map(|(p, _)| p.clone()).collect();
    let effective_sources: HashMap<PathBuf, String> = sources.iter().cloned().collect();
    let library_file_paths: Vec<PathBuf> = sources
        .iter()
        .filter(|(p, _)| library_paths.contains(p))
        .map(|(p, _)| p.clone())
        .collect();

    let mut merged = String::new();
    let mut library_char_ranges: Vec<std::ops::Range<usize>> = Vec::new();
    let mut source_files: Vec<SourceFile> = Vec::new();
    let mut char_pos: usize = 0;
    let mut line_pos: usize = 1;

    for (path, src) in &sources {
        checkpoint()?;
        if !merged.is_empty() {
            merged.push('\n');
            char_pos += 1;
            line_pos += 1;
        }
        let src_char_len = src.chars().count();
        source_files.push(SourceFile {
            path: path.to_string_lossy().into_owned(),
            module_name: module_name_overrides.get(path).cloned(),
            implicit_prelude: prelude_entry.as_ref() == Some(path),
            runtime_string: runtime_string
                .as_ref()
                .and_then(|(defining_path, name)| (defining_path == path).then(|| name.clone())),
            runtime_panic: runtime_panic
                .as_ref()
                .and_then(|(defining_path, name)| (defining_path == path).then(|| name.clone())),
            type_imports: rebase_type_imports(type_imports.get(path), char_pos, line_pos),
            start: char_pos,
            end: char_pos + src_char_len,
            line_start: line_pos,
        });
        if library_paths.contains(path) {
            library_char_ranges.push(char_pos..char_pos + src_char_len);
        }
        merged.push_str(src);
        char_pos += src_char_len;
        line_pos += src.bytes().filter(|&b| b == b'\n').count();
    }

    // Count tokens before parsing so the count is available even on parse failure.
    let mut token_count = 0;
    for (path, src) in &sources {
        checkpoint()?;
        if !library_paths.contains(path) {
            let mut lx = Lexer::new(src);
            token_count += lx
                .tokenize_with_checkpoint(|| checkpoint().map_err(|_| crate::cancel::Cancelled))
                .map_err(|_| CancellableLoadError::Cancelled)?
                .into_iter()
                .filter(|t| !matches!(t.kind, TokenKind::Eof))
                .count();
        }
    }

    let mut lexer = Lexer::new(&merged);
    let tokens = lexer
        .tokenize_with_checkpoint(|| checkpoint().map_err(|_| crate::cancel::Cancelled))
        .map_err(|_| CancellableLoadError::Cancelled)?;
    let mut parser = Parser::new_with_source_files(tokens, &merged, source_files.clone());
    checkpoint()?;
    let (program, parse_error) = match parser.parse_with_checkpoint(|| checkpoint())? {
        Ok(p) => (p, None),
        Err(e) => (
            crate::parser::ast::Program {
                items: vec![],
                span: None,
            },
            Some(e),
        ),
    };

    let library_fn_names =
        collect_library_function_names(&program, &source_files, &namespaced_paths, checkpoint)?;

    Ok(LoadResult {
        merged_source: merged,
        program,
        loaded_files,
        source_hashes,
        effective_sources,
        library_fn_names,
        certified_effects,
        library_file_paths,
        library_char_ranges,
        source_files,
        dep_edges,
        display_names,
        token_count,
        parse_error,
        namespaced_paths,
    })
}

fn rebase_type_imports(
    imports: Option<&Vec<SourceTypeImport>>,
    char_pos: usize,
    line_pos: usize,
) -> Vec<SourceTypeImport> {
    imports
        .into_iter()
        .flatten()
        .cloned()
        .map(|mut import| {
            import.selector_span.start += char_pos;
            import.selector_span.end += char_pos;
            import.selector_span.line += line_pos - 1;
            import
        })
        .collect()
}

fn collect_library_function_names(
    program: &Program,
    source_files: &[SourceFile],
    namespaced_paths: &HashSet<PathBuf>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<HashSet<String>, CancellableLoadError> {
    // Reuse the merged parse to collect public dependency functions. Parsing
    // every dependency again here made warm builds pay for each module three
    // times: import discovery, name collection, and the merged program.
    let mut library_fn_names: HashSet<String> = HashSet::new();
    for item in &program.items {
        checkpoint()?;
        let Some(source_file) = source_files.iter().find(|file| file.contains(item.span)) else {
            continue;
        };
        let source_path = Path::new(&source_file.path);
        if !namespaced_paths.contains(source_path) {
            continue;
        }
        let ItemKind::Fn {
            name,
            pub_fn,
            attributes,
            ..
        } = &item.node
        else {
            continue;
        };
        if !pub_fn {
            continue;
        }
        let exported = attributes
            .iter()
            .find(|attribute| attribute.name == "export")
            .and_then(|attribute| {
                attribute.args.first().and_then(|argument| match argument {
                    crate::parser::ast::AttrArg::Positional(crate::parser::ast::AttrVal::Str(
                        symbol,
                    )) => Some(symbol.clone()),
                    _ => None,
                })
            });
        let entry_name = if let Some(symbol) = exported {
            symbol
        } else {
            let module_name = source_file
                .module_name
                .as_deref()
                .map(str::to_owned)
                .unwrap_or_else(|| path_module_name(source_path));
            format!("{}.{}", module_name, name)
        };
        library_fn_names.insert(entry_name);
    }

    Ok(library_fn_names)
}

fn logical_module_name(path: &Path, specs: &[ModuleSpec]) -> Option<String> {
    for spec in specs {
        let Ok(src_dir) = spec.src_dir.canonicalize() else {
            continue;
        };
        let Ok(relative) = path.strip_prefix(&src_dir) else {
            continue;
        };
        if spec.entry_is_package_root && spec.entry.canonicalize().is_ok_and(|entry| path == entry)
        {
            return Some(spec.name.clone());
        }
        let mut parts: Vec<String> = relative
            .components()
            .filter_map(|component| component.as_os_str().to_str().map(str::to_owned))
            .collect();
        let file = parts.last_mut()?;
        *file = Path::new(file).file_stem()?.to_str()?.to_string();
        if file == "mod" {
            parts.pop();
        }
        let mut name = spec.name.clone();
        if !parts.is_empty() {
            name.push('.');
            name.push_str(&parts.join("."));
        }
        return Some(name);
    }
    None
}

fn collect_user_function_names(
    sources: &[(PathBuf, String)],
    library_paths: &HashSet<PathBuf>,
    entry_paths: &HashSet<PathBuf>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<HashSet<String>, CancellableLoadError> {
    let mut names = HashSet::new();
    for (path, src) in sources {
        checkpoint()?;
        if library_paths.contains(path) {
            continue;
        }
        // Dependency files are namespaced, so their bare function names cannot
        // collide with library functions.
        if !entry_paths.contains(path) {
            continue;
        }
        for name in function_names_in_source_with_checkpoint(src, checkpoint)? {
            names.insert(name);
        }
    }
    Ok(names)
}

fn collect_explicit_library_import_names(
    sources: &[(PathBuf, String)],
    library_paths: &HashSet<PathBuf>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<HashSet<String>, CancellableLoadError> {
    let mut names = HashSet::new();
    for (path, src) in sources {
        checkpoint()?;
        if library_paths.contains(path) {
            continue;
        }
        let Ok(program) = parse_source_with_checkpoint(src, checkpoint)? else {
            continue;
        };
        for item in &program.items {
            checkpoint()?;
            let ItemKind::Import(ip) = &item.node else {
                continue;
            };
            let Some((base, _)) = import_base_and_remainder(ip) else {
                continue;
            };
            if base != "std" {
                continue;
            }
            match &ip.items {
                crate::parser::ast::ImportItems::Single(name)
                | crate::parser::ast::ImportItems::Aliased(name, _) => {
                    names.insert(name.clone());
                }
                crate::parser::ast::ImportItems::Multiple(items) => {
                    names.extend(items.iter().cloned());
                }
                crate::parser::ast::ImportItems::All => {}
            }
        }
    }
    Ok(names)
}

fn function_names_in_source_with_checkpoint(
    src: &str,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<Vec<String>, CancellableLoadError> {
    let Ok(program) = parse_source_with_checkpoint(src, checkpoint)? else {
        return Ok(Vec::new());
    };
    Ok(program
        .items
        .into_iter()
        .filter_map(|item| match item.node {
            ItemKind::Fn { name, .. } => Some(name),
            _ => None,
        })
        .collect())
}

#[cfg(test)]
fn parse_source(src: &str) -> Result<Program, String> {
    let mut lexer = Lexer::new(src);
    let tokens = lexer.tokenize();
    let mut parser = Parser::new_with_source(tokens, src);
    parser.parse()
}

/// Parse a source fragment used while resolving imports, preserving a loader
/// cancellation separately from ordinary source parse failures.
fn parse_source_with_checkpoint(
    src: &str,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<Result<Program, String>, CancellableLoadError> {
    let mut lexer = Lexer::new(src);
    let tokens = lexer.tokenize_with_checkpoint(|| checkpoint())?;
    let mut parser = Parser::new_with_source(tokens, src);
    parser.parse_with_checkpoint(|| checkpoint())
}

fn remove_shadowed_library_functions(
    src: &str,
    shadowed_names: &HashSet<String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<String, CancellableLoadError> {
    let Ok(program) = parse_source_with_checkpoint(src, checkpoint)? else {
        return Ok(src.to_string());
    };
    let mut ranges = Vec::new();
    for item in &program.items {
        checkpoint()?;
        let ItemKind::Fn { name, .. } = &item.node else {
            continue;
        };
        if shadowed_names.contains(name) {
            let start = char_offset_to_byte(src, item.span.start);
            let end = char_offset_to_byte(src, item.span.end);
            ranges.push(expand_removal_start_to_attributes(src, start)..end);
        }
    }

    if ranges.is_empty() {
        return Ok(src.to_string());
    }

    ranges.sort_by_key(|range| range.start);
    let mut out = String::with_capacity(src.len());
    let mut cursor = 0usize;
    for range in ranges {
        checkpoint()?;
        if cursor < range.start {
            out.push_str(&src[cursor..range.start]);
        }
        cursor = range.end.min(src.len());
    }
    if cursor < src.len() {
        out.push_str(&src[cursor..]);
    }
    Ok(out)
}

fn expand_removal_start_to_attributes(src: &str, item_start: usize) -> usize {
    let mut start = line_start(src, item_start);
    loop {
        let Some(prev_end) = start.checked_sub(1) else {
            return start;
        };
        let prev_start = line_start(src, prev_end);
        let prev_line = &src[prev_start..start];
        let trimmed = prev_line.trim();
        if trimmed.starts_with('@') || trimmed.is_empty() {
            start = prev_start;
        } else {
            return start;
        }
    }
}

fn line_start(src: &str, offset: usize) -> usize {
    src[..offset.min(src.len())]
        .rfind('\n')
        .map(|idx| idx + 1)
        .unwrap_or(0)
}

/// Derive the module name for a source file path.
/// `src/bar.qz` → `bar`; `src/foo/mod.qz` → `foo`.
fn path_module_name(path: &Path) -> String {
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        if stem == "mod"
            && let Some(parent) = path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
        {
            return parent.to_string();
        }
        return stem.to_string();
    }
    path.to_string_lossy().into_owned()
}

fn char_offset_to_byte(src: &str, char_offset: usize) -> usize {
    src.char_indices()
        .nth(char_offset)
        .map(|(idx, _)| idx)
        .unwrap_or(src.len())
}

fn resolver_with_builtin_modules(
    resolver: Option<&ModuleResolver>,
    include_std: bool,
) -> Option<ModuleResolver> {
    let mut combined = resolver.cloned().unwrap_or_default();

    if include_std && let Some(prelude_spec) = builtin_prelude_module_spec() {
        combined
            .modules
            .entry("prelude".to_string())
            .or_insert(prelude_spec);
    }

    if include_std && let Some(std_spec) = builtin_std_module_spec() {
        combined
            .modules
            .entry("std".to_string())
            .or_insert(std_spec);
    }

    if combined.modules.is_empty() {
        None
    } else {
        Some(combined)
    }
}

fn builtin_std_module_spec() -> Option<ModuleSpec> {
    let root = find_builtin_std_root()?;
    let src_dir = root.join("src");
    let entry = src_dir.join("core.qz");
    if !entry.exists() {
        return None;
    }
    Some(ModuleSpec {
        name: "std".to_string(),
        root,
        src_dir,
        entry,
        entry_is_package_root: false,
        version: None,
    })
}

/// Cache identity for the selected builtin source roots. Hash actual canonical
/// paths, so changing an override or redirecting a symlink cannot reuse bodies
/// that were checked against another runtime. Source contents are hashed by QZC.
pub(crate) fn builtin_source_roots_identity() -> String {
    let mut hash = Sha256::new();
    for (role, root) in [
        (b"std".as_slice(), find_builtin_std_root()),
        (b"prelude".as_slice(), find_builtin_prelude_root()),
    ] {
        hash.update(role);
        if let Some(root) = root {
            let canonical = root.canonicalize().unwrap_or(root);
            let bytes = canonical.as_os_str().as_encoded_bytes();
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        } else {
            hash.update(0_u64.to_le_bytes());
        }
    }
    format!("{:x}", hash.finalize())
}

fn builtin_prelude_module_spec() -> Option<ModuleSpec> {
    let root = find_builtin_prelude_root()?;
    let src_dir = root.join("src");
    let entry = src_dir.join("mod.qz");
    if !entry.exists() {
        return None;
    }
    Some(ModuleSpec {
        name: "prelude".to_string(),
        root,
        src_dir,
        entry,
        entry_is_package_root: true,
        version: None,
    })
}

pub fn find_builtin_std_root() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("QZ_STD_PATH") {
        let path = PathBuf::from(root);
        if path.join("src").join("core.qz").exists() {
            return Some(path);
        }
    }

    let compiler_std = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("std");
    if compiler_std.join("src").join("core.qz").exists() {
        return Some(compiler_std);
    }

    // Development workspace layout keeps compiler and std as sibling repos.
    let workspace_std = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("std");
    if workspace_std.join("src").join("core.qz").exists() {
        return workspace_std.canonicalize().ok().or(Some(workspace_std));
    }

    // Check ~/.quazi/std (Unix) or %USERPROFILE%/.quazi/std (Windows)
    for home_var in &["HOME", "USERPROFILE"] {
        if let Ok(home) = std::env::var(home_var) {
            let home_path = PathBuf::from(home).join(".quazi").join("std");
            if home_path.join("src").join("core.qz").exists() {
                return Some(home_path);
            }
        }
    }

    None
}

pub fn find_builtin_prelude_root() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("QZ_PRELUDE_PATH") {
        let path = PathBuf::from(root);
        if path.join("src").join("mod.qz").exists() {
            return Some(path);
        }
    }

    for home_var in &["HOME", "USERPROFILE"] {
        if let Ok(home) = std::env::var(home_var) {
            let home_path = PathBuf::from(home).join(".quazi").join("prelude");
            if home_path.join("src").join("mod.qz").exists() {
                return Some(home_path);
            }
        }
    }

    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("prelude");
    if manifest_path.join("src").join("mod.qz").exists() {
        return Some(manifest_path);
    }

    let cwd_path = std::env::current_dir().ok()?.join("prelude");
    if cwd_path.join("src").join("mod.qz").exists() {
        return Some(cwd_path);
    }

    None
}

#[cfg(test)]
fn used_std_modules(src: &str, target: CfgTarget<'_>) -> HashSet<String> {
    used_std_modules_with_checkpoint(src, target, &mut || Ok(()))
        .expect("an infallible loader checkpoint cannot cancel")
}

fn used_std_modules_with_checkpoint(
    src: &str,
    target: CfgTarget<'_>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<HashSet<String>, CancellableLoadError> {
    checkpoint()?;
    let mut lexer = Lexer::new(src);
    let tokens = lexer.tokenize_with_checkpoint(|| checkpoint())?;
    let mut modules = HashSet::new();
    let disabled_ranges: Vec<_> = parse_source_with_checkpoint(src, checkpoint)?
        .ok()
        .into_iter()
        .flat_map(|program| program.items)
        .filter(|item| !item_is_enabled(item, target))
        .map(|item| item.span.start..item.span.end)
        .collect();

    for window in tokens.windows(4) {
        checkpoint()?;
        if disabled_ranges
            .iter()
            .any(|range| range.contains(&window[0].span.start))
        {
            continue;
        }
        if matches!(&window[0].kind, TokenKind::Ident(name) if name == "std")
            && matches!(window[1].kind, TokenKind::Dot)
            && matches!(&window[2].kind, TokenKind::Ident(_))
            && matches!(window[3].kind, TokenKind::Dot)
            && let TokenKind::Ident(module) = &window[2].kind
        {
            modules.insert(module.clone());
        }
    }

    Ok(modules)
}

fn collect(
    path: &Path,
    is_library: bool,
    visited: &mut HashSet<PathBuf>,
    sources: &mut Vec<(PathBuf, String)>,
    library_paths: &mut HashSet<PathBuf>,
    resolver: Option<&ModuleResolver>,
    strict: bool,
    dep_edges: &mut Vec<(PathBuf, PathBuf)>,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<(), CancellableLoadError> {
    checkpoint()?;
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("cannot resolve '{}': {}", path.display(), e))?;

    if !visited.insert(canonical.clone()) {
        // A project source stays a project source even if a dependency reached
        // it first (std's own tests import std modules through `std.`).
        if !is_library {
            library_paths.remove(&canonical);
        }
        return Ok(());
    }

    let src = source_for_path_with_checkpoint(&canonical, overrides, checkpoint)?;

    for (dep, dep_is_lib) in local_import_paths(
        &canonical, &src, resolver, strict, target, overrides, checkpoint,
    )? {
        checkpoint()?;
        // A module that resolves an import to itself (for example `import ./x;`
        // inside x.qz) otherwise reports confusing missing-export errors.
        if dep.canonicalize().is_ok_and(|dep| dep == canonical) {
            return Err(format!("'{}' imports itself", canonical.display()).into());
        }
        dep_edges.push((canonical.clone(), dep.clone()));
        collect(
            &dep,
            is_library || dep_is_lib,
            visited,
            sources,
            library_paths,
            resolver,
            strict,
            dep_edges,
            target,
            overrides,
            checkpoint,
        )?;
    }

    checkpoint()?;
    if is_library {
        library_paths.insert(canonical.clone());
    }
    sources.push((canonical, src));
    Ok(())
}

fn source_for_path(path: &Path, overrides: &HashMap<PathBuf, String>) -> Result<String, String> {
    let canonical = path
        .canonicalize()
        .map_err(|error| format!("cannot resolve '{}': {error}", path.display()))?;
    match overrides.get(&canonical) {
        Some(source) => Ok(source.clone()),
        None => std::fs::read_to_string(&canonical)
            .map_err(|error| format!("cannot read '{}': {error}", canonical.display())),
    }
}

fn source_for_path_with_checkpoint(
    path: &Path,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<String, CancellableLoadError> {
    checkpoint()?;
    let source = source_for_path(path, overrides)?;
    checkpoint()?;
    Ok(source)
}

/// Parse `src` just enough to find imports that resolve to local `.qz` files.
/// Returns `(path, is_library)` pairs — library=true for module-resolver imports.
fn local_import_paths(
    file: &Path,
    src: &str,
    resolver: Option<&ModuleResolver>,
    strict: bool,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<Vec<(PathBuf, bool)>, CancellableLoadError> {
    checkpoint()?;
    let dir = file.parent().unwrap_or(Path::new("."));

    let mut lexer = Lexer::new(src);
    let tokens = lexer
        .tokenize_with_checkpoint(|| checkpoint().map_err(|_| crate::cancel::Cancelled))
        .map_err(|_| CancellableLoadError::Cancelled)?;
    let mut parser = Parser::new(tokens);
    let Ok(program) = parser.parse_with_checkpoint(|| checkpoint())? else {
        return Ok(vec![]);
    };

    let mut seen = HashSet::new();
    let mut paths = Vec::new();

    for item in &program.items {
        checkpoint()?;
        let ItemKind::Import(ip) = &item.node else {
            continue;
        };
        if !item_should_include_for(&ip.attributes, target.os, target.arch, target.abi) {
            continue;
        }

        let Some((base, remainder)) = import_base_and_remainder(ip) else {
            continue;
        };

        if !ip.relative
            && let Some(mods) = resolver
            && let Some(spec) = mods.modules.get(&base)
        {
            if remainder.is_empty() && base == "std" {
                // import std; — only load sub-modules actually used in source
                let mut modules: Vec<_> =
                    used_std_modules_with_checkpoint(src, target, checkpoint)?
                        .into_iter()
                        .collect();
                modules.sort_unstable();
                for module in modules {
                    if let Some(module_path) =
                        resolve_module_file(spec, &module, target, overrides, checkpoint)?
                        && seen.insert(module_path.clone())
                    {
                        paths.push((module_path, true));
                    }
                }
                continue;
            }

            let target = if remainder.is_empty() {
                spec.entry.clone()
            } else if spec.entry_is_package_root
                && remainder.len() == 1
                && is_public_item_in_entry_with_checkpoint(
                    &spec.entry,
                    &remainder[0],
                    target,
                    overrides,
                    checkpoint,
                )?
            {
                // A library entry is its package root. Public declarations in
                // that file are exported directly; mod.qz is not required to
                // re-import declarations that already live in the entry.
                spec.entry.clone()
            } else {
                let root_mod_entry = spec.src_dir.join("mod.qz");
                if root_mod_entry.exists() {
                    let exported = &remainder[0];
                    if strict
                        && !is_pub_exported_from_mod_with_checkpoint(
                            &root_mod_entry,
                            exported,
                            target,
                            overrides,
                            checkpoint,
                        )?
                    {
                        return Err(format!(
                            "cannot access '{}' from '{}': '{}' is not pub-imported in mod.qz",
                            exported, base, exported
                        )
                        .into());
                    }
                    if let Some(specific) = find_pub_exported_file(
                        &root_mod_entry,
                        exported,
                        target,
                        overrides,
                        checkpoint,
                    )? {
                        if seen.insert(specific.clone()) {
                            paths.push((specific, true));
                        }
                        continue;
                    }
                    root_mod_entry
                } else {
                    // mod.qz opaque directory check: if first remainder segment is a
                    // directory with mod.qz, enforce opaqueness.
                    let first = &remainder[0];
                    let mod_entry_path = spec.src_dir.join(first).join("mod.qz");
                    if mod_entry_path.exists() {
                        if remainder.len() > 1 {
                            let sub = &remainder[1];
                            if strict
                                && !is_pub_exported_from_mod_with_checkpoint(
                                    &mod_entry_path,
                                    sub,
                                    target,
                                    overrides,
                                    checkpoint,
                                )?
                            {
                                return Err(format!(
                                    "cannot access '{}' from '{}': '{}' is not pub-imported in '{}/mod.qz'",
                                    sub, first, sub, first
                            ).into());
                            }
                            // Targeted: load only the specific file, skip mod.qz
                            if let Some(specific) = find_pub_exported_file(
                                &mod_entry_path,
                                sub,
                                target,
                                overrides,
                                checkpoint,
                            )? {
                                let reexports_function = specific_defines_function(
                                    &specific, sub, overrides, checkpoint,
                                )?;
                                if seen.insert(specific.clone()) {
                                    paths.push((specific, true));
                                }
                                if reexports_function && seen.insert(mod_entry_path.clone()) {
                                    paths.push((mod_entry_path.clone(), true));
                                }
                                continue;
                            }
                        }
                        mod_entry_path
                    } else {
                        // Try progressively shorter paths: the last segment(s) may be
                        // function/symbol names rather than file path components.
                        // e.g. `import std.core.write` → try core/write.qz first,
                        // then core.qz (where `write` is the imported symbol name).
                        let mut found: Option<PathBuf> = None;
                        for len in (1..=remainder.len()).rev() {
                            checkpoint()?;
                            let mut candidate = spec.src_dir.clone();
                            for seg in &remainder[..len] {
                                candidate.push(seg);
                            }
                            candidate.set_extension("qz");
                            if candidate.exists() {
                                found = Some(candidate);
                                break;
                            }
                        }
                        if found.is_none() {
                            found = resolve_module_file(
                                spec,
                                &remainder[0],
                                target,
                                overrides,
                                checkpoint,
                            )?;
                        }
                        if found.is_none() && spec.entry.exists() {
                            // A package may expose its API directly from its entry
                            // file, including singular `type = "source"` dependencies.
                            found = Some(spec.entry.clone());
                        }
                        // If nothing found, use the full path so the error message is useful.
                        found.unwrap_or_else(|| {
                            let mut full = spec.src_dir.clone();
                            for seg in &remainder {
                                full.push(seg);
                            }
                            full.set_extension("qz");
                            full
                        })
                    }
                }
            };

            if !target.exists() {
                return Err(format!(
                    "cannot resolve module import '{}' (expected {})",
                    base,
                    target.to_string_lossy()
                )
                .into());
            }
            if seen.insert(target.clone()) {
                paths.push((target, true)); // from module resolver → library
            }
            continue;
        } // end !ip.relative

        let candidate = dir.join(format!("{}.qz", base));
        if candidate.exists() {
            if seen.insert(candidate.clone()) {
                paths.push((candidate, false)); // local file → not library
            }
        } else if !remainder.is_empty() {
            // mod.qz opaque directory check for local imports
            let base_dir = dir.join(&base);
            let mod_entry = base_dir.join("mod.qz");
            if mod_entry.exists() {
                let sub = &remainder[0];
                if strict
                    && !is_pub_exported_from_mod_with_checkpoint(
                        &mod_entry, sub, target, overrides, checkpoint,
                    )?
                {
                    return Err(format!(
                        "cannot access '{}' from '{}': '{}' is not pub-imported in '{}/mod.qz'",
                        sub, base, sub, base
                    )
                    .into());
                }
                // Targeted: load only the specific file, skip mod.qz
                if let Some(specific) =
                    find_pub_exported_file(&mod_entry, sub, target, overrides, checkpoint)?
                {
                    let reexports_function = specific_defines_function(
                        &specific, sub, overrides, checkpoint,
                    )?;
                    if seen.insert(specific.clone()) {
                        paths.push((specific, true));
                    }
                    if reexports_function && seen.insert(mod_entry.clone()) {
                        paths.push((mod_entry, true));
                    }
                } else if seen.insert(mod_entry.clone()) {
                    paths.push((mod_entry, true));
                }
            } else {
                // Progressive subfile resolution under a directory namespace.
                // e.g. `import a.y` → try `a/y.qz`, `import a.y.method` → `a/y/method.qz` then `a/y.qz`
                let mut found = false;
                for len in (1..=remainder.len()).rev() {
                    checkpoint()?;
                    let mut sub = dir.join(&base);
                    for seg in &remainder[..len] {
                        sub.push(seg);
                    }
                    sub.set_extension("qz");
                    if sub.exists() {
                        if seen.insert(sub.clone()) {
                            paths.push((sub, true)); // library = true
                        }
                        found = true;
                        break;
                    }
                }
                if !found && strict {
                    return Err(format!(
                        "cannot resolve import '{}.{}': no such file",
                        base,
                        remainder.join(".")
                    )
                    .into());
                }
            } // close else { progressive subfile }
        }
        // close else if !remainder.is_empty()
        else {
            // Directory namespace: import a; where a/ is a directory
            let ns_dir = dir.join(&base);
            if ns_dir.is_dir() {
                let mod_entry = ns_dir.join("mod.qz");
                if mod_entry.exists() {
                    // Opaque module: load only mod.qz (it pub-imports what's needed)
                    if seen.insert(mod_entry.clone()) {
                        paths.push((mod_entry, true));
                    }
                } else {
                    let mut entries: Vec<_> = std::fs::read_dir(&ns_dir)
                        .map_err(|e| {
                            format!("cannot read directory '{}': {}", ns_dir.display(), e)
                        })?
                        .filter_map(|e| e.ok())
                        .map(|e| e.path())
                        .filter(|p| p.extension().is_some_and(|ext| ext == "qz"))
                        .collect();
                    entries.sort();
                    for f in entries {
                        checkpoint()?;
                        if seen.insert(f.clone()) {
                            paths.push((f, true)); // library = true
                        }
                    }
                }
            } else if strict {
                return Err(format!(
                    "cannot resolve import '{}': no such file or directory",
                    base
                )
                .into());
            }
        }
    }

    Ok(paths)
}

fn resolve_module_file(
    spec: &ModuleSpec,
    module: &str,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<Option<PathBuf>, CancellableLoadError> {
    checkpoint()?;
    let root_mod_entry = spec.src_dir.join("mod.qz");
    if root_mod_entry.exists() {
        return find_pub_exported_file(&root_mod_entry, module, target, overrides, checkpoint);
    }

    let target = spec.src_dir.join(module);
    let mod_entry = target.join("mod.qz");
    if mod_entry.exists() {
        return Ok(Some(mod_entry));
    }

    let file = spec.src_dir.join(format!("{module}.qz"));
    if file.exists() {
        return Ok(Some(file));
    }

    Ok(None)
}

fn item_is_enabled(item: &crate::parser::ast::Item, target: CfgTarget<'_>) -> bool {
    let attributes = match &item.node {
        ItemKind::Fn { attributes, .. }
        | ItemKind::Struct { attributes, .. }
        | ItemKind::Trait { attributes, .. }
        | ItemKind::Enum { attributes, .. }
        | ItemKind::TypeAlias { attributes, .. }
        | ItemKind::ForeignGlobal { attributes, .. } => attributes,
        ItemKind::Import(import_path) => &import_path.attributes,
        _ => return true,
    };
    item_should_include_for(attributes, target.os, target.arch, target.abi)
}

#[cfg(test)]
fn is_public_item_in_entry(
    entry: &Path,
    name: &str,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
) -> Result<bool, String> {
    let source = source_for_path(entry, overrides)?;
    let program = parse_source(&source)
        .map_err(|error| format!("cannot parse library entry '{}': {error}", entry.display()))?;
    Ok(program.items.iter().any(|item| {
        item_is_enabled(item, target)
            && match &item.node {
                ItemKind::Fn {
                    name: item_name,
                    pub_fn,
                    ..
                } => item_name == name && *pub_fn,
                ItemKind::Struct {
                    name: item_name,
                    public,
                    ..
                }
                | ItemKind::Trait {
                    name: item_name,
                    public,
                    ..
                }
                | ItemKind::Enum {
                    name: item_name,
                    public,
                    ..
                }
                | ItemKind::TypeAlias {
                    name: item_name,
                    public,
                    ..
                }
                | ItemKind::ForeignGlobal {
                    name: item_name,
                    public,
                    ..
                } => item_name == name && *public,
                _ => false,
            }
    }))
}

fn is_public_item_in_entry_with_checkpoint(
    entry: &Path,
    name: &str,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<bool, CancellableLoadError> {
    let source = source_for_path_with_checkpoint(entry, overrides, checkpoint)?;
    let program = parse_source_with_checkpoint(&source, checkpoint)?
        .map_err(|error| format!("cannot parse library entry '{}': {error}", entry.display()))?;
    for item in &program.items {
        checkpoint()?;
        let public = match &item.node {
            ItemKind::Fn {
                name: item_name,
                pub_fn,
                ..
            } => item_name == name && *pub_fn,
            ItemKind::Struct {
                name: item_name,
                public,
                ..
            }
            | ItemKind::Trait {
                name: item_name,
                public,
                ..
            }
            | ItemKind::Enum {
                name: item_name,
                public,
                ..
            }
            | ItemKind::TypeAlias {
                name: item_name,
                public,
                ..
            }
            | ItemKind::ForeignGlobal {
                name: item_name,
                public,
                ..
            } => item_name == name && *public,
            _ => false,
        };
        if item_is_enabled(item, target) && public {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `file` declares a function `name`. A function re-exported by a
/// gateway `mod.qz` is importable under the gateway's module name only once
/// the gateway's `pub import` is analyzed, so the gateway is loaded too;
/// re-exported types resolve without it.
fn specific_defines_function(
    file: &Path,
    name: &str,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<bool, CancellableLoadError> {
    if file.file_name().is_some_and(|file_name| file_name == "mod.qz") {
        return Ok(false);
    }
    let source = source_for_path_with_checkpoint(file, overrides, checkpoint)?;
    Ok(function_names_in_source_with_checkpoint(&source, checkpoint)?
        .iter()
        .any(|function| function == name))
}

/// Find the file that a `mod.qz` pub-exports `name` from.
/// e.g. `pub import map.Map` → returns `mod_entry_dir/map.qz`
fn find_pub_exported_file(
    mod_entry: &Path,
    name: &str,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<Option<PathBuf>, CancellableLoadError> {
    let src = source_for_path_with_checkpoint(mod_entry, overrides, checkpoint)?;
    let Ok(prog) = parse_source_with_checkpoint(&src, checkpoint)? else {
        return Ok(None);
    };
    let Some(mod_dir) = mod_entry.parent() else {
        return Ok(None);
    };

    for item in &prog.items {
        checkpoint()?;
        let ItemKind::Import(ip) = &item.node else {
            continue;
        };
        if !item_should_include_for(&ip.attributes, target.os, target.arch, target.abi) {
            continue;
        }
        if !ip.pub_import {
            continue;
        }

        let exports_name = match &ip.items {
            crate::parser::ast::ImportItems::Single(n) => n == name,
            crate::parser::ast::ImportItems::Aliased(_, alias) => alias == name,
            crate::parser::ast::ImportItems::Multiple(names) => names.iter().any(|n| n == name),
            crate::parser::ast::ImportItems::All => true,
        };
        if !exports_name {
            continue;
        }

        let mut candidates = Vec::new();
        match &ip.items {
            crate::parser::ast::ImportItems::Single(n)
            | crate::parser::ast::ImportItems::Aliased(n, _) => {
                let mut path_with_item = mod_dir.to_path_buf();
                for seg in &ip.path {
                    path_with_item.push(seg);
                }
                path_with_item.push(n);
                path_with_item.set_extension("qz");
                candidates.push(path_with_item);
            }
            crate::parser::ast::ImportItems::Multiple(names) => {
                if names.iter().any(|n| n == name) {
                    let mut path_with_item = mod_dir.to_path_buf();
                    for seg in &ip.path {
                        path_with_item.push(seg);
                    }
                    path_with_item.push(name);
                    path_with_item.set_extension("qz");
                    candidates.push(path_with_item);
                }
            }
            crate::parser::ast::ImportItems::All => {
                // Wildcard: recurse into the sub-module's mod.qz to find `name`.
                if !ip.path.is_empty() {
                    let mut sub_mod = mod_dir.to_path_buf();
                    for seg in &ip.path {
                        sub_mod.push(seg);
                    }
                    let sub_mod_entry = sub_mod.join("mod.qz");
                    if sub_mod_entry.exists()
                        && let Some(found) = find_pub_exported_file(
                            &sub_mod_entry,
                            name,
                            target,
                            overrides,
                            checkpoint,
                        )?
                    {
                        return Ok(Some(found));
                    }
                    // Also try direct file: path/name.qz
                    sub_mod.push(name);
                    sub_mod.set_extension("qz");
                    if sub_mod.exists() {
                        return Ok(Some(sub_mod));
                    }
                }
            }
        }

        let mut path_only = mod_dir.to_path_buf();
        for seg in &ip.path {
            path_only.push(seg);
        }
        if !ip.path.is_empty() {
            path_only.set_extension("qz");
            candidates.push(path_only);
        }

        for file_path in candidates {
            checkpoint()?;
            if file_path.exists() {
                return Ok(Some(file_path));
            }
            // A public import can name a module directory rather than a flat
            // source file. Resolve its gateway just as `resolve_module_file` does.
            let directory_entry = file_path.with_extension("").join("mod.qz");
            if directory_entry.exists() {
                return Ok(Some(directory_entry));
            }
        }
    }
    Ok(None)
}

fn is_pub_exported_from_mod_with_checkpoint(
    mod_entry: &Path,
    name: &str,
    target: CfgTarget<'_>,
    overrides: &HashMap<PathBuf, String>,
    checkpoint: &mut dyn FnMut() -> Result<(), CancellableLoadError>,
) -> Result<bool, CancellableLoadError> {
    let src = source_for_path_with_checkpoint(mod_entry, overrides, checkpoint)?;
    let Ok(prog) = parse_source_with_checkpoint(&src, checkpoint)? else {
        return Ok(false);
    };
    for item in &prog.items {
        checkpoint()?;
        let ItemKind::Import(ip) = &item.node else {
            continue;
        };
        if !item_should_include_for(&ip.attributes, target.os, target.arch, target.abi) {
            continue;
        }
        if !ip.pub_import {
            continue;
        }
        match &ip.items {
            crate::parser::ast::ImportItems::Single(n) => {
                if n == name {
                    return Ok(true);
                }
            }
            crate::parser::ast::ImportItems::Aliased(_, alias) => {
                if alias == name {
                    return Ok(true);
                }
            }
            crate::parser::ast::ImportItems::Multiple(names) => {
                if names.iter().any(|n| n == name) {
                    return Ok(true);
                }
            }
            crate::parser::ast::ImportItems::All => return Ok(true),
        }
    }
    Ok(false)
}

fn import_base_and_remainder(ip: &crate::parser::ast::ImportPath) -> Option<(String, Vec<String>)> {
    match &ip.items {
        crate::parser::ast::ImportItems::Single(name)
        | crate::parser::ast::ImportItems::Aliased(name, _) => {
            let mut segments = ip.path.clone();
            segments.push(name.clone());
            let base = segments.first()?.clone();
            let remainder = segments.into_iter().skip(1).collect();
            Some((base, remainder))
        }
        crate::parser::ast::ImportItems::Multiple(_) | crate::parser::ast::ImportItems::All => {
            let base = ip.path.first()?.clone();
            let remainder = ip.path.iter().skip(1).cloned().collect();
            Some((base, remainder))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn shared_target_parse_preserves_spans_and_target_dependency_order() {
        let root = temp_dir("shared-target-parse");
        fs::create_dir_all(&root).unwrap();
        let main = root.join("main.qz");
        fs::write(
            &main,
            concat!(
                "// π before both selectors\n",
                "@cfg(target_os=\"linux\") import ./a.A as Payload;\n",
                "@cfg(target_os=\"windows\") import ./b.B as Payload;\n",
                "fn main() i32 { ret 0; }\n",
            ),
        )
        .unwrap();
        fs::write(
            root.join("a.qz"),
            concat!(
                "@cfg(target_os=\"linux\") import ./b;\n",
                "pub struct A { value: i32 }\n",
            ),
        )
        .unwrap();
        fs::write(
            root.join("b.qz"),
            concat!(
                "@cfg(target_os=\"windows\") import ./a;\n",
                "pub struct B { value: i32 }\n",
            ),
        )
        .unwrap();
        let targets = [
            CfgTarget {
                os: "linux",
                arch: "x86_64",
                abi: "sysv",
            },
            CfgTarget {
                os: "windows",
                arch: "x86_64",
                abi: "win64",
            },
        ];
        let views = load_programs_for_targets(&[main.clone()], None, false, &targets).unwrap();
        let files = |view: &LoadResult| {
            view.loaded_files
                .iter()
                .map(|path| path.file_name().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(files(&views[0]), ["b.qz", "a.qz", "main.qz"]);
        assert_eq!(files(&views[1]), ["a.qz", "b.qz", "main.qz"]);
        assert_eq!(views[0].merged_source, views[1].merged_source);
        let span_for = |view: &LoadResult, expected: &str| {
            view.program
                .items
                .iter()
                .find_map(|item| {
                    matches!(&item.node, ItemKind::Struct { name, .. } if name == expected)
                        .then_some(item.span)
                })
                .unwrap()
        };
        assert_eq!(span_for(&views[0], "A"), span_for(&views[1], "A"));
        assert_eq!(span_for(&views[0], "B"), span_for(&views[1], "B"));
        for (view, expected) in views.iter().zip(["A", "B"]) {
            let file = view
                .source_files
                .iter()
                .find(|file| file.path.ends_with("main.qz"))
                .unwrap();
            let proof = file
                .type_imports
                .iter()
                .find(|proof| proof.target_name == expected)
                .unwrap();
            assert!(proof.selector_span.start >= file.start && proof.selector_span.end <= file.end);
        }
        fs::remove_dir_all(root).unwrap();
    }

    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(prefix: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        dir.push(format!("{}_{}_{}", prefix, std::process::id(), nanos));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn selected_prelude_string_tracks_defining_file_and_original_name() {
        let root = temp_dir("quazi_runtime_string_identity");
        let gateway = root.join("mod.qz");
        let nested = root.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(&gateway, "pub import ./nested.*;").unwrap();
        fs::write(nested.join("mod.qz"), "pub import ./value.Text as String;").unwrap();
        let value = nested.join("value.qz");
        fs::write(&value, "pub struct Text { data: str, }").unwrap();
        let main = root.join("main.qz");
        fs::write(&main, "struct String { value: i32, } fn main() void {}").unwrap();
        let mut checkpoint = || Ok(());
        let collection = collect_sources_with_prelude(
            std::slice::from_ref(&main),
            None,
            Some(&gateway),
            &[],
            false,
            host_cfg_target(),
            &HashMap::new(),
            &mut checkpoint,
        )
        .unwrap();
        assert_eq!(
            collection.runtime_string,
            Some((value.canonicalize().unwrap(), "Text".into()))
        );
        let loaded = finalize_sources(collection, &mut checkpoint).unwrap();
        let marked: Vec<_> = loaded
            .source_files
            .iter()
            .filter(|file| file.runtime_string.is_some())
            .collect();
        assert_eq!(marked.len(), 1);
        assert_eq!(
            marked[0].path,
            value.canonicalize().unwrap().to_string_lossy()
        );
        assert_eq!(marked[0].runtime_string.as_deref(), Some("Text"));
        let implicit: Vec<_> = loaded
            .source_files
            .iter()
            .filter(|file| file.implicit_prelude)
            .collect();
        assert_eq!(implicit.len(), 1);
        assert_eq!(
            implicit[0].path,
            gateway.canonicalize().unwrap().to_string_lossy()
        );
        let no_std = collect_sources_with_prelude(
            &[main],
            None,
            None,
            &[],
            false,
            host_cfg_target(),
            &HashMap::new(),
            &mut checkpoint,
        )
        .unwrap();
        assert!(no_std.runtime_string.is_none());
        let no_std = finalize_sources(no_std, &mut checkpoint).unwrap();
        assert!(
            no_std
                .source_files
                .iter()
                .all(|file| !file.implicit_prelude)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn selected_prelude_panic_tracks_its_defining_function() {
        let root = temp_dir("quazi_runtime_panic_identity");
        let gateway = root.join("mod.qz");
        fs::write(&gateway, "pub import ./stop.halt as panic;").unwrap();
        let stop = root.join("stop.qz");
        fs::write(
            &stop,
            "pub fn halt(msg: str, file: str, line: usize) void {}",
        )
        .unwrap();
        let main = root.join("main.qz");
        fs::write(
            &main,
            "fn panic(first: i32) i32 { ret first; } fn main() void {}",
        )
        .unwrap();
        let mut checkpoint = || Ok(());
        let collection = collect_sources_with_prelude(
            std::slice::from_ref(&main),
            None,
            Some(&gateway),
            &[],
            false,
            host_cfg_target(),
            &HashMap::new(),
            &mut checkpoint,
        )
        .unwrap();
        let loaded = finalize_sources(collection, &mut checkpoint).unwrap();
        let marked: Vec<_> = loaded
            .source_files
            .iter()
            .filter(|file| file.runtime_panic.is_some())
            .collect();
        assert_eq!(marked.len(), 1);
        assert_eq!(
            marked[0].path,
            stop.canonicalize().unwrap().to_string_lossy()
        );
        assert_eq!(marked[0].runtime_panic.as_deref(), Some("halt"));
        let no_std = collect_sources_with_prelude(
            &[main],
            None,
            None,
            &[],
            false,
            host_cfg_target(),
            &HashMap::new(),
            &mut checkpoint,
        )
        .unwrap();
        let no_std = finalize_sources(no_std, &mut checkpoint).unwrap();
        assert!(
            no_std
                .source_files
                .iter()
                .all(|file| file.runtime_panic.is_none())
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn self_import_is_reported() {
        let root = temp_dir("quazi_self_import");
        let module = root.join("a.qz");
        fs::write(&module, "import ./a;\npub fn f() i32 { ret 1; }\n").unwrap();
        let mut checkpoint = || Ok(());
        let error = collect_sources_with_prelude(
            std::slice::from_ref(&module),
            None,
            None,
            &[],
            false,
            host_cfg_target(),
            &HashMap::new(),
            &mut checkpoint,
        )
        .err()
        .expect("self import must fail");
        assert!(format!("{error:?}").contains("imports itself"), "{error:?}");
    }

    #[test]
    fn aliases_keep_defining_source_and_implicit_public_prelude_context() {
        use crate::parser::ast::TypeKind;
        let root = temp_dir("quazi_alias_source_context");
        let real = root.join("real.qz");
        let gateway = root.join("mod.qz");
        let main = root.join("main.qz");
        fs::write(
            root.join("helper.qz"),
            "import ./real as own; pub type Kept = own.Text;",
        )
        .unwrap();
        fs::write(
            &real,
            "pub struct Text { pad:u64, data:str, } pub trait View { fn view(self:&Self) str; }",
        )
        .unwrap();
        fs::write(&gateway, "pub import ./real.Text as String; import ./real.Text as Hidden; pub import ./real as ns; pub import ./real.View as Face;").unwrap();
        fs::write(&main, "import ./helper; type Owned = String; type Qualified = ns.Text; type Private = Hidden; type CannotBorrow = own.Text; type Erased = dyn Face; type Identity[String] = fn(String, ns.Text) ns.Text; @repr(C) type Callback = fn(*ns.Text) *ns.Text; fn main()void{}").unwrap();
        let mut checkpoint = || Ok(());
        let collection = collect_sources_with_prelude(
            std::slice::from_ref(&main),
            None,
            Some(&gateway),
            &[],
            false,
            host_cfg_target(),
            &HashMap::new(),
            &mut checkpoint,
        )
        .unwrap();
        let loaded = finalize_sources(collection, &mut checkpoint).unwrap();
        assert!(loaded.parse_error.is_none(), "{:?}", loaded.parse_error);
        let ast_before = format!("{:?}", loaded.program);
        let report = crate::analysis::analyze_program_with_source_files(
            &loaded.merged_source,
            &loaded.program,
            loaded.library_fn_names,
            loaded.library_char_ranges,
            loaded.source_files,
            HashSet::new(),
        );
        // Private imports of the prelude gateway and of another source file are
        // not visible in main, even though they remain unused.
        let mut errors: Vec<_> = report
            .errors
            .iter()
            .map(|error| (error.code, error.message.as_str()))
            .collect();
        errors.sort_unstable();
        assert_eq!(
            errors,
            [
                ("S04", "type 'Hidden' is not imported into this file"),
                ("S04", "type 'own.Text' is not imported into this file"),
            ],
            "{:?}",
            report.errors
        );
        assert_eq!(format!("{:?}", loaded.program), ast_before);
        assert_eq!(report.type_aliases["Owned"].1.to_string(), "Text");
        assert_eq!(report.type_aliases["Qualified"].1.to_string(), "Text");
        // Rejected aliases must not acquire Text identity.
        assert_eq!(report.type_aliases["Private"].1.to_string(), "Hidden");
        assert_eq!(report.type_aliases["Kept"].1.to_string(), "Text");
        assert_eq!(
            report.type_aliases["CannotBorrow"].1.to_string(),
            "own.Text"
        );
        assert_eq!(report.type_aliases["Erased"].1.to_string(), "dyn View");
        let TypeKind::CFn { params, return_ty } = &report.type_aliases["Callback"].1 else {
            panic!("@repr(C) alias lost its C calling convention");
        };
        assert_eq!(params[0].node.to_string(), "*Text");
        assert_eq!(return_ty.node.to_string(), "*Text");
        let TypeKind::Fn { params, return_ty } = &report.type_aliases["Identity"].1 else {
            panic!("ordinary function alias");
        };
        assert_eq!(
            params[0].node.to_string(),
            report.type_aliases["Identity"].0[0]
        );
        assert_eq!(params[1].node.to_string(), "Text");
        assert_eq!(return_ty.node.to_string(), "Text");
        let callback = report
            .symbol_table
            .entries
            .iter()
            .find(|entry| entry.name == "Callback")
            .unwrap();
        assert!(matches!(callback.symbol.ty, Some(TypeKind::CFn { .. })));
        assert_eq!(
            callback.symbol.ty.as_ref().unwrap().to_string(),
            report.type_aliases["Callback"].1.to_string()
        );
        assert_eq!(report.checked_string_abi.unwrap().data_offset, 8);
        fs::write(root.join("exports.qz"), "pub import ./real.View as Face;").unwrap();
        fs::write(
            &gateway,
            "pub import ./exports.*; pub import ./real.Text as String;",
        )
        .unwrap();
        fs::write(
            &main,
            "type Owned = String; type Erased = dyn Face; fn main()void{}",
        )
        .unwrap();
        let collection = collect_sources_with_prelude(
            std::slice::from_ref(&main),
            None,
            Some(&gateway),
            &[],
            false,
            host_cfg_target(),
            &HashMap::new(),
            &mut checkpoint,
        )
        .unwrap();
        let loaded = finalize_sources(collection, &mut checkpoint).unwrap();
        assert!(loaded.parse_error.is_none(), "{:?}", loaded.parse_error);
        let report = crate::analysis::analyze_program_with_source_files(
            &loaded.merged_source,
            &loaded.program,
            loaded.library_fn_names,
            loaded.library_char_ranges,
            loaded.source_files,
            HashSet::new(),
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.type_aliases["Owned"].1.to_string(), "Text");
        assert_eq!(report.type_aliases["Erased"].1.to_string(), "dyn View");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn runtime_string_export_obeys_overlays_cfg_and_cancellation() {
        let root = temp_dir("quazi_runtime_string_overlay");
        let gateway = root.join("mod.qz");
        let value = root.join("value.qz");
        fs::write(&gateway, "pub import ./value.String;").unwrap();
        fs::write(&value, "pub struct String { data: str, }").unwrap();
        let overrides = HashMap::from([
            (
                gateway.canonicalize().unwrap(),
                r#"@cfg(target_os = "linux") pub import ./value.Text as String;"#.into(),
            ),
            (
                value.canonicalize().unwrap(),
                "pub struct Text { data: str, }".into(),
            ),
        ]);
        let linux = CfgTarget {
            os: "linux",
            arch: "x86_64",
            abi: "sysv",
        };
        let windows = CfgTarget {
            os: "windows",
            arch: "x86_64",
            abi: "win64",
        };
        let mut checkpoint = || Ok(());
        assert_eq!(
            resolve_runtime_string_export(&gateway, None, linux, &overrides, &mut checkpoint)
                .unwrap(),
            Some((value.canonicalize().unwrap(), "Text".into()))
        );
        assert!(
            resolve_runtime_string_export(&gateway, None, windows, &overrides, &mut checkpoint)
                .unwrap()
                .is_none()
        );
        let mut checks = 0;
        let result = resolve_runtime_string_export(&gateway, None, linux, &overrides, &mut || {
            checks += 1;
            if checks > 4 {
                Err(CancellableLoadError::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(CancellableLoadError::Cancelled)));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn runtime_string_export_cycles_terminate_and_conflicts_fail_closed() {
        let root = temp_dir("quazi_runtime_string_cycles");
        let gateway = root.join("mod.qz");
        let other = root.join("other.qz");
        fs::write(&gateway, "pub import ./other.*;").unwrap();
        fs::write(&other, "pub import ./mod.*;").unwrap();
        let mut checkpoint = || Ok(());
        assert!(
            resolve_runtime_string_export(
                &gateway,
                None,
                host_cfg_target(),
                &HashMap::new(),
                &mut checkpoint,
            )
            .unwrap()
            .is_none()
        );
        fs::write(
            &gateway,
            "pub import ./first.String; pub import ./second.String;",
        )
        .unwrap();
        for name in ["first", "second"] {
            fs::write(
                root.join(format!("{name}.qz")),
                "pub struct String { data: str, }",
            )
            .unwrap();
        }
        assert!(matches!(resolve_runtime_string_export(
            &gateway, None, host_cfg_target(), &HashMap::new(), &mut checkpoint,
        ), Err(CancellableLoadError::Load(message)) if message.contains("ambiguous")));
        // Direct declarations need no imported file; the semantic layer checks
        // the selected declaration's actual kind and ABI, including aliases.
        fs::write(&gateway, "pub type String = i32;").unwrap();
        assert_eq!(
            resolve_runtime_string_export(
                &gateway,
                None,
                host_cfg_target(),
                &HashMap::new(),
                &mut checkpoint,
            )
            .unwrap(),
            Some((gateway.canonicalize().unwrap(), "String".into()))
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn import_provenance_uses_actual_paths_for_selectors_and_namespaces() {
        let root = temp_dir("quazi_import_source_identity");
        fs::create_dir_all(root.join("fake")).unwrap();
        fs::write(root.join("fake/string.qz"), "pub struct Marker{value:i32,}").unwrap();
        fs::write(root.join("real.qz"), "pub struct String{data:str,}").unwrap();
        fs::write(
            root.join("gateway.qz"),
            "pub import ./real.String as Alias;",
        )
        .unwrap();
        fs::write(root.join("private.qz"), "struct Hidden{value:i32,}").unwrap();
        fs::write(root.join("outer.qz"), "pub import ./real as child;").unwrap();
        let main = root.join("main.qz");
        fs::write(&main, "import ./fake.string.String as Forged;\nimport ./real.String as Real;\nimport ./gateway.Alias as Via;\nimport ./fake.string as pretend;\nimport ./real as actual;\nimport ./gateway as bridge;\nimport ./private.*;\nimport ./outer as top;\nfn nested(value:top.child.String)void{}\nfn main()void{}").unwrap();
        let mut checkpoint = || Ok(());
        let collection = collect_sources_with_prelude(
            &[main.clone()],
            None,
            None,
            &[],
            false,
            host_cfg_target(),
            &HashMap::new(),
            &mut checkpoint,
        )
        .unwrap();
        let loaded = finalize_sources(collection, &mut checkpoint).unwrap();
        let file = loaded
            .source_files
            .iter()
            .find(|file| file.path == main.canonicalize().unwrap().to_string_lossy())
            .unwrap();
        let real = root
            .join("real.qz")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        for spelling in [
            "Real",
            "Via",
            "actual.String",
            "bridge.Alias",
            "top.child.String",
        ] {
            let proof = file
                .type_imports
                .iter()
                .find(|proof| proof.source_name == spelling)
                .unwrap_or_else(|| panic!("missing proof for {spelling}: {:?}", file.type_imports));
            assert_eq!(proof.target_path, real);
            assert_eq!(proof.target_name, "String");
            assert!(file.contains(proof.selector_span));
        }
        for spelling in ["Forged", "pretend.String", "Hidden"] {
            assert!(
                file.type_imports
                    .iter()
                    .all(|proof| proof.source_name != spelling),
                "counterfeit/private proof for {spelling}"
            );
        }
        assert!(
            file.type_imports
                .iter()
                .any(|proof| proof.source_name == "pretend.Marker")
        );
        let selected = file
            .type_imports
            .iter()
            .find(|proof| proof.source_name == "Real")
            .unwrap();
        let selected_text: String = loaded
            .merged_source
            .chars()
            .skip(selected.selector_span.start)
            .take(selected.selector_span.end - selected.selector_span.start)
            .collect();
        assert_eq!(selected_text, "String");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancellable_loader_returns_operational_cancellation_before_io() {
        let cancellation = crate::cancel::CancellationToken::new();
        cancellation.cancel();
        let missing = PathBuf::from("this-path-is-never-opened-when-cancelled.qz");

        let result = load_programs_configured_with_overlays_for_target_cancellable(
            std::slice::from_ref(&missing),
            None,
            false,
            &[],
            host_cfg_target(),
            &HashMap::new(),
            &cancellation,
        );

        assert!(matches!(result, Err(CancellableLoadError::Cancelled)));
    }

    #[test]
    fn loader_checkpoint_stops_after_entry_read_before_import_traversal() {
        let root = temp_dir("quazi_loader_checkpoint_traversal");
        let entry = root.join("main.qz");
        fs::write(&entry, "import dependency.value; fn main() void { ret; }").expect("write entry");

        let mut checks = 0usize;
        let result = load_programs_configured_with_overlays_for_target_with_checkpoint(
            std::slice::from_ref(&entry),
            None,
            false,
            &[],
            host_cfg_target(),
            &HashMap::new(),
            &mut || {
                checks += 1;
                (checks < 6)
                    .then_some(())
                    .ok_or(CancellableLoadError::Cancelled)
            },
        );

        assert!(matches!(result, Err(CancellableLoadError::Cancelled)));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn import_discovery_parser_propagates_checkpoint_cancellation() {
        let mut checks = 0usize;
        let result = local_import_paths(
            Path::new("entry.qz"),
            "import ;",
            None,
            true,
            host_cfg_target(),
            &HashMap::new(),
            &mut || {
                checks += 1;
                (checks < 5)
                    .then_some(())
                    .ok_or(CancellableLoadError::Cancelled)
            },
        );

        // Without the parser checkpoint, this malformed import is treated as
        // an ordinary import-discovery parse failure and returns an empty list.
        assert!(matches!(result, Err(CancellableLoadError::Cancelled)));
    }

    #[test]
    fn finalization_reparse_propagates_checkpoint_cancellation() {
        let mut checks = 0usize;
        let result = function_names_in_source_with_checkpoint("fn", &mut || {
            checks += 1;
            (checks < 3)
                .then_some(())
                .ok_or(CancellableLoadError::Cancelled)
        });

        // A non-cancellable reparse would hide this malformed source as an
        // empty function-name list instead of returning the operational stop.
        assert!(matches!(result, Err(CancellableLoadError::Cancelled)));
    }

    #[test]
    fn export_resolution_propagates_checkpoint_cancellation() {
        let root = temp_dir("quazi_loader_checkpoint_exports");
        let gateway = root.join("mod.qz");
        let nested = root.join("nested");
        fs::create_dir_all(&nested).expect("create nested module");
        fs::write(&gateway, "pub import nested.*;").expect("write gateway");
        fs::write(nested.join("mod.qz"), "pub import value.answer;").expect("write nested gateway");

        let mut checks = 0usize;
        let result = find_pub_exported_file(
            &gateway,
            "answer",
            host_cfg_target(),
            &HashMap::new(),
            &mut || {
                checks += 1;
                (checks < 12)
                    .then_some(())
                    .ok_or(CancellableLoadError::Cancelled)
            },
        );

        assert!(matches!(result, Err(CancellableLoadError::Cancelled)));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn resolves_module_import_with_resolver() {
        let root = temp_dir("quazi_loader");
        let app_src = root.join("src");
        fs::create_dir_all(&app_src).expect("create app src");
        let main_path = app_src.join("main.qz");
        fs::write(&main_path, "import dep.util; fn main() void { ret; }").expect("write main.qz");

        let dep_root = root.join("dep");
        let dep_src = dep_root.join("src");
        fs::create_dir_all(&dep_src).expect("create dep src");
        fs::write(dep_src.join("util.qz"), "fn util() void { ret; }").expect("write util.qz");
        fs::write(dep_src.join("main.qz"), "fn dep_main() void { ret; }").expect("write dep main");

        let mut resolver = ModuleResolver::default();
        resolver
            .insert(ModuleSpec {
                name: "dep".to_string(),
                root: dep_root.clone(),
                src_dir: dep_src.clone(),
                entry: dep_src.join("main.qz"),
                entry_is_package_root: true,
                version: Some("0.1.0".to_string()),
            })
            .expect("insert module");

        let result =
            load_programs_with_resolver(&[main_path], Some(&resolver)).expect("load programs");
        assert!(
            result.loaded_files.iter().any(|p| p.ends_with("util.qz")),
            "expected util.qz to be loaded"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn public_entry_declaration_is_a_direct_package_export() {
        let root = temp_dir("quazi_loader_entry_export");
        let main_path = root.join("main.qz");
        fs::write(
            &main_path,
            "import dep.factorial; fn main() i32 { factorial(5); ret 0; }",
        )
        .expect("write app entry");

        let dep_root = root.join("dep");
        let dep_src = dep_root.join("src");
        fs::create_dir_all(&dep_src).expect("create dependency src");
        let dep_entry = dep_src.join("mod.qz");
        fs::write(
            &dep_entry,
            "pub fn factorial(n: u64) u64 { if (n <= 1) { ret 1; } ret n * factorial(n - 1); }",
        )
        .expect("write dependency entry");

        let mut resolver = ModuleResolver::default();
        resolver
            .insert(ModuleSpec {
                name: "dep".to_string(),
                root: dep_root,
                src_dir: dep_src,
                entry: dep_entry.clone(),
                entry_is_package_root: true,
                version: Some("0.1.0".to_string()),
            })
            .expect("insert dependency");

        let result = load_programs_with_resolver(&[main_path], Some(&resolver))
            .expect("load public entry declaration");
        assert!(
            result
                .loaded_files
                .iter()
                .any(|path| path.ends_with(Path::new("dep").join("src").join("mod.qz")))
        );
        assert!(result.parse_error.is_none());
        assert!(result.library_fn_names.contains("dep.factorial"));
        assert_eq!(
            result.display_names.get(
                &dep_entry
                    .canonicalize()
                    .expect("canonical dependency entry")
            ),
            Some(&"dep".to_string())
        );

        let namespaced_paths = result
            .namespaced_paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        let report = crate::analysis::analyze_program_with_source_files(
            &result.merged_source,
            &result.program,
            result.library_fn_names,
            result.library_char_ranges,
            result.source_files,
            namespaced_paths,
        );
        assert!(
            report.errors.is_empty(),
            "expected direct package export to analyze, got {:?}",
            report.errors
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn std_is_available_as_namespace_with_explicit_import() {
        let root = temp_dir("quazi_loader_std");
        let main_path = root.join("main.qz");
        fs::write(
            &main_path,
            "import std.core.write;\nfn main() void { ret; }",
        )
        .expect("write main.qz");

        let result = load_programs(&[main_path]).expect("load programs");
        assert!(
            result
                .library_file_paths
                .iter()
                .any(|p| p.ends_with(Path::new("src").join("core.qz"))),
            "expected std/src/core.qz to be loaded via explicit import, got {:?}",
            result.library_file_paths
        );
        assert!(result.library_fn_names.contains("core.write"));
        assert!(result.display_names.values().any(|name| name == "std.core"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn prelude_directory_exports_resolve_as_modules() {
        let root = temp_dir("quazi_loader_prelude_exports");
        let main_path = root.join("main.qz");
        // Prelude contents are auto-imported; explicit module path uses prelude.* prefix.
        fs::write(
            &main_path,
            "import prelude.fmt.format;\nfn main() void { ret; }",
        )
        .expect("write main.qz");

        let result = load_programs(&[main_path]).expect("load programs");
        assert!(
            result
                .library_file_paths
                .iter()
                .any(|p| p.ends_with(Path::new("prelude").join("src").join("fmt.qz"))),
            "expected prelude/src/fmt.qz to be loaded, got {:?}",
            result.library_file_paths
        );
        assert!(
            result
                .library_file_paths
                .iter()
                .any(|p| p.ends_with(Path::new("prelude").join("src").join("string.qz"))),
            "expected prelude/src/string.qz to be loaded as fmt dependency, got {:?}",
            result.library_file_paths
        );

        let _ = fs::remove_dir_all(root);
    }

    /// Analyze one `main.qz` together with the implicit prelude.
    fn analyze_with_prelude(prefix: &str, source: &str) -> crate::semantic::SemanticReport {
        let root = temp_dir(prefix);
        let main_path = root.join("main.qz");
        fs::write(&main_path, source).expect("write main source");
        let result = load_programs(&[main_path]).expect("load program with prelude");
        let namespaced_paths = result
            .namespaced_paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        let report = crate::analysis::analyze_program_with_source_files(
            &result.merged_source,
            &result.program,
            result.library_fn_names,
            result.library_char_ranges,
            result.source_files,
            namespaced_paths,
        );
        let _ = fs::remove_dir_all(root);
        report
    }

    #[test]
    fn exclusive_receivers_and_arguments_are_two_phase() {
        // Audit 2026-12-07: `&x!` (an explicit argument or an exclusive
        // method receiver) is reserved while the other arguments run; they
        // may read `x`, but a loan they pass into the call, or a move,
        // conflicts with the activation.
        let prelude = "fn add(a: &i32!, b: i32) void { *a = *a + b; }\nfn two(a: &i32!, b: &i32) void { *a = *b; }\nfn put(s: &String!, v: str) void { s.push_str(v); }\nfn give(s: &String!, v: String) void { s.push_str(v.as_str()); }\n";
        for body in [
            "var a: Array[usize] = Array.new(); a.push(1); a.push(a.len());",
            "var a: Array[i32] = Array.new(); a.push(1); a.push(*a.get_ref(0));",
            "var x: i32 = 1; add(&x!, x);",
            "var s = String.from(\"ab\"); s.push_str(if s.len() > 1 { \"x\" } else { \"y\" });",
        ] {
            let report = analyze_with_prelude("two_phase", &format!("{prelude}fn main() void {{ {body} }}"));
            assert!(report.errors.is_empty(), "{body}: {:?}", report.errors);
        }
        for body in [
            "var s = String.from(\"ab\"); s.push_str(s.as_str());",
            "var a: Array[String] = Array.new(); a.push(String.from(\"x\")); const r = a.get_ref(0); a.push(String.from(\"y\")); const n = r.len();",
            "var x: i32 = 1; two(&x!, &x);",
            "var s = String.from(\"ab\"); put(&s!, s.as_str());",
            "var s = String.from(\"ab\"); give(&s!, s);",
            "var x: i32 = 1; add(&x!, *(&x!));",
        ] {
            let report = analyze_with_prelude("two_phase", &format!("{prelude}fn main() void {{ {body} }}"));
            assert!(
                report.errors.iter().any(|error| error.code == "S10"),
                "{body}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn prelude_array_as_ptr_typechecks_as_an_unsafe_element_pointer() {
        let root = temp_dir("quazi_loader_prelude_array_as_ptr");
        let main_path = root.join("main.qz");
        fs::write(
            &main_path,
            "fn main() void { var args: Array[str] = Array.from(\"one\", \"two\"); unsafe { const raw: *str = args.as_ptr(); if (*raw != \"one\") { panic(\"wrong first argument\"); } } args.free(); }",
        )
        .expect("write main source");

        let result = load_programs(&[main_path]).expect("load program with prelude Array");
        let namespaced_paths = result
            .namespaced_paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        let report = crate::analysis::analyze_program_with_source_files(
            &result.merged_source,
            &result.program,
            result.library_fn_names,
            result.library_char_ranges,
            result.source_files,
            namespaced_paths,
        );
        assert!(
            report.errors.is_empty(),
            "Array[str].as_ptr() must type-check as *str inside unsafe: {:?}",
            report.errors
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn prelude_string_shared_view_supports_observers_and_transformations() {
        let root = temp_dir("quazi_loader_prelude_string_shared_view");
        let main_path = root.join("main.qz");
        fs::write(
            &main_path,
            "fn main() void { var value: String = String.from(\"42\"); var view: &String = &value; const text: str = view.as_str(); const length: usize = view.len(); var copy: String = String.from(view.as_str()); copy.push_str(\"!\"); const first: Option[Rune] = view.get(0); const slice: String = view[0:1]; const window: str = view.view(0, 1); const parsed: Result[i32, ParseError] = view.parse_i32(); }",
        )
        .expect("write main source");

        let result = load_programs(&[main_path]).expect("load program with prelude String");
        let namespaced_paths = result
            .namespaced_paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        let report = crate::analysis::analyze_program_with_source_files(
            &result.merged_source,
            &result.program,
            result.library_fn_names,
            result.library_char_ranges,
            result.source_files,
            namespaced_paths,
        );
        assert!(
            report.errors.is_empty(),
            "shared String prelude calls must type-check: {:?}",
            report.errors
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn prelude_panic_info_shared_view_supports_accessors() {
        let root = temp_dir("quazi_loader_prelude_panic_info_shared_view");
        let main_path = root.join("main.qz");
        fs::write(
            &main_path,
            "@panic_handler fn handle(info: PanicInfo) ! { var view: &PanicInfo = &info; const message: str = view.message(); const file: str = view.file(); const line: usize = view.line(); panic(message); } fn main() void {}",
        )
        .expect("write main source");

        let result = load_programs(&[main_path]).expect("load program with prelude PanicInfo");
        let namespaced_paths = result
            .namespaced_paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        let report = crate::analysis::analyze_program_with_source_files(
            &result.merged_source,
            &result.program,
            result.library_fn_names,
            result.library_char_ranges,
            result.source_files,
            namespaced_paths,
        );
        assert!(
            report.errors.is_empty(),
            "shared PanicInfo prelude calls must type-check: {:?}",
            report.errors
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn prelude_enum_predicates_support_shared_views() {
        let root = temp_dir("quazi_loader_prelude_enum_predicates_shared_view");
        let main_path = root.join("main.qz");
        fs::write(
            &main_path,
            "fn main() void { var option: Option[i32] = Some(1); var option_view: &Option[i32] = &option; const some: bool = option_view.is_some(); const none: bool = option_view.is_none(); const option_ok: bool = option_view.ok(); var result: Result[i32, str] = Ok(1); var result_view: &Result[i32, str] = &result; const result_ok: bool = result_view.is_ok(); const result_err: bool = result_view.is_err(); const result_status: bool = result_view.ok(); }",
        )
        .expect("write main source");

        let result = load_programs(&[main_path]).expect("load program with prelude enum predicates");
        let namespaced_paths = result
            .namespaced_paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        let report = crate::analysis::analyze_program_with_source_files(
            &result.merged_source,
            &result.program,
            result.library_fn_names,
            result.library_char_ranges,
            result.source_files,
            namespaced_paths,
        );
        assert!(
            report.errors.is_empty(),
            "shared enum predicate prelude calls must type-check: {:?}",
            report.errors
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn mod_entry_exports_flatten_child_imports() {
        let root = temp_dir("quazi_loader_mod_exports");
        let foo_dir = root.join("foo");
        fs::create_dir_all(&foo_dir).expect("create foo dir");
        fs::write(foo_dir.join("mod.qz"), "pub import a.METHOD;").expect("write mod.qz");
        fs::write(foo_dir.join("a.qz"), "pub fn METHOD() void { ret; }").expect("write a.qz");

        let ok_path = root.join("ok.qz");
        fs::write(&ok_path, "import foo.METHOD;\nfn main() void { ret; }").expect("write ok.qz");
        let result = load_programs(&[ok_path]).expect("load flattened import");
        assert!(
            result
                .loaded_files
                .iter()
                .any(|p| p.ends_with(Path::new("foo").join("a.qz"))),
            "expected foo/a.qz through flattened export, got {:?}",
            result.loaded_files
        );

        let bad_path = root.join("bad.qz");
        fs::write(&bad_path, "import foo.a.METHOD;\nfn main() void { ret; }")
            .expect("write bad.qz");
        let err = match load_programs(&[bad_path]) {
            Ok(_) => panic!("nested access through opaque mod should fail"),
            Err(err) => err,
        };
        assert!(
            err.contains("cannot access 'a' from 'foo'"),
            "expected opaque module access error, got {err}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn public_import_resolves_directory_module_entry() {
        let root = temp_dir("quazi_loader_directory_public_import");
        let foo_dir = root.join("foo");
        let nested_dir = foo_dir.join("nested");
        fs::create_dir_all(&nested_dir).expect("create nested module");
        fs::write(foo_dir.join("mod.qz"), "pub import nested;").expect("write foo gateway");
        fs::write(nested_dir.join("mod.qz"), "pub import item.make;")
            .expect("write nested gateway");
        fs::write(nested_dir.join("item.qz"), "pub fn make() i32 { ret 7; }")
            .expect("write nested item");

        let main_path = root.join("main.qz");
        fs::write(
            &main_path,
            "import foo.nested.make;\nfn main() i32 { ret make(); }",
        )
        .expect("write entry");

        let result = load_programs(&[main_path]).expect("load directory re-export");
        assert!(
            result
                .loaded_files
                .iter()
                .any(|path| path.ends_with(Path::new("nested").join("mod.qz"))),
            "expected nested/mod.qz, got {:?}",
            result.loaded_files
        );
        assert!(
            result
                .loaded_files
                .iter()
                .any(|path| path.ends_with(Path::new("nested").join("item.qz"))),
            "expected nested/item.qz, got {:?}",
            result.loaded_files
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn configured_std_false_omits_prelude_and_std() {
        let root = temp_dir("quazi_loader_without_std");
        let main_path = root.join("main.qz");
        fs::write(&main_path, "fn main() void { ret; }").expect("write main.qz");

        let result = load_programs_configured(&[main_path], None, false, &[])
            .expect("load freestanding program");
        assert!(
            result.library_file_paths.is_empty(),
            "freestanding program loaded libraries: {:?}",
            result.library_file_paths
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn skips_cfg_disabled_imports_before_loading_dependencies() {
        let root = temp_dir("quazi_loader_cfg_imports");
        let package_root = root.join("pkg");
        let src_dir = package_root.join("src");
        fs::create_dir_all(&src_dir).expect("create package source directory");
        let module_entry = src_dir.join("mod.qz");
        let windows = src_dir.join("windows.qz");
        fs::write(
            &module_entry,
            "@cfg(target_os=\"windows\") pub import windows;",
        )
        .expect("write module entry");
        fs::write(&windows, "pub fn only_windows() void { ret; }").expect("write windows module");
        let main_path = root.join("main.qz");
        fs::write(
            &main_path,
            "@cfg(target_os=\"windows\") import pkg.windows.only_windows;",
        )
        .expect("write entry");
        parse_source(&fs::read_to_string(&main_path).expect("read entry"))
            .expect("conditional import must parse");

        let mut resolver = ModuleResolver::default();
        resolver
            .insert(ModuleSpec {
                name: "pkg".to_string(),
                root: package_root.clone(),
                src_dir: src_dir.clone(),
                entry: module_entry.clone(),
                entry_is_package_root: false,
                version: None,
            })
            .expect("insert module");

        let linux = load_programs_configured_for_target(
            &[main_path.clone()],
            Some(&resolver),
            false,
            &[],
            CfgTarget {
                os: "linux",
                arch: "x86_64",
                abi: "sysv",
            },
        )
        .expect("load linux target");
        assert!(!linux.loaded_files.contains(&windows));

        let windows_target = load_programs_configured_for_target(
            &[main_path],
            Some(&resolver),
            false,
            &[],
            CfgTarget {
                os: "windows",
                arch: "x86_64",
                abi: "win64",
            },
        )
        .expect("load windows target");
        assert!(
            windows_target.loaded_files.contains(&windows),
            "windows target loaded {:?}, expected {}",
            windows_target.loaded_files,
            windows.display()
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ignores_std_modules_referenced_only_in_disabled_items() {
        let source = r#"
import std;
@cfg(target_os="windows")
fn hidden() void { std.windows.sleep(1); }
"#;
        let linux = used_std_modules(
            source,
            CfgTarget {
                os: "linux",
                arch: "x86_64",
                abi: "sysv",
            },
        );
        assert!(!linux.contains("windows"));
        let windows = used_std_modules(
            source,
            CfgTarget {
                os: "windows",
                arch: "x86_64",
                abi: "win64",
            },
        );
        assert!(windows.contains("windows"));
    }

    #[test]
    fn direct_package_exports_respect_cfg_target() {
        let root = temp_dir("quazi_loader_cfg_direct_export");
        let entry = root.join("lib.qz");
        fs::write(
            &entry,
            "@cfg(target_os=\"windows\") pub fn only_windows() void { ret; }",
        )
        .expect("write package entry");
        assert!(
            !is_public_item_in_entry(
                &entry,
                "only_windows",
                CfgTarget {
                    os: "linux",
                    arch: "x86_64",
                    abi: "sysv"
                },
                &HashMap::new(),
            )
            .expect("inspect linux export")
        );
        assert!(
            is_public_item_in_entry(
                &entry,
                "only_windows",
                CfgTarget {
                    os: "windows",
                    arch: "x86_64",
                    abi: "win64"
                },
                &HashMap::new(),
            )
            .expect("inspect windows export")
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn resolves_builtin_std_module_import_without_project() {
        let root = temp_dir("quazi_loader_builtin_std");
        let main_path = root.join("main.qz");
        fs::write(&main_path, "import std.linux.open; fn main() void { ret; }")
            .expect("write main.qz");

        let result = load_programs(&[main_path]).expect("load programs");
        assert!(
            result
                .library_file_paths
                .iter()
                .any(|p| p.ends_with(Path::new("src").join("linux.qz"))),
            "expected std/src/linux.qz to be loaded, got {:?}",
            result.library_file_paths
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn user_function_does_not_collide_with_namespaced_std_function() {
        let root = temp_dir("quazi_loader_namespace_std");
        let main_path = root.join("main.qz");
        fs::write(
            &main_path,
            r#"
import std.core.write;

fn sleep_ms() void { }

fn main() i32 {
    const msg: str = "hey!\n";
    unsafe { write(1, msg, msg.len()); }
    sleep_ms();
    ret 0;
}
"#,
        )
        .expect("write main.qz");

        let result = load_programs(&[main_path]).expect("load programs");
        assert!(
            result.library_fn_names.contains("core.write"),
            "explicitly imported std.core.write should remain available"
        );
        assert!(
            result.library_fn_names.contains("core.sleep_ms"),
            "std.core.sleep_ms should remain available under its mangled name"
        );
        let namespaced_paths: HashSet<String> = result
            .namespaced_paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let report = crate::analysis::analyze_program_with_source_files(
            &result.merged_source,
            &result.program,
            result.library_fn_names,
            result.library_char_ranges,
            result.source_files,
            namespaced_paths,
        );
        assert!(
            report.errors.is_empty(),
            "expected namespaced std program to analyze cleanly, got {:?}",
            report.errors
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn importing_private_type_emits_s04() {
        let root = temp_dir("quazi_pub_type_private");
        let src = root.join("src");
        fs::create_dir_all(&src).expect("create src");

        fs::write(
            src.join("helper.qz"),
            "struct PrivateStruct { value: i32, }\npub fn make() PrivateStruct { ret PrivateStruct { value: 1 }; }",
        )
        .expect("write helper.qz");

        let main_path = src.join("main.qz");
        fs::write(
            &main_path,
            "import helper.PrivateStruct;\nfn main() void { ret; }",
        )
        .expect("write main.qz");

        let result = load_programs(&[main_path]).expect("load programs");
        let namespaced_paths: HashSet<String> = result
            .namespaced_paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let report = crate::analysis::analyze_program_with_source_files(
            &result.merged_source,
            &result.program,
            result.library_fn_names,
            result.library_char_ranges,
            result.source_files,
            namespaced_paths,
        );
        assert!(
            report.errors.iter().any(|e| e.code == "S04"),
            "expected S04 error when importing private struct, got {:?}",
            report.errors
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn importing_public_type_succeeds() {
        let root = temp_dir("quazi_pub_type_public");
        let src = root.join("src");
        fs::create_dir_all(&src).expect("create src");

        fs::write(
            src.join("helper.qz"),
            "pub struct PublicStruct { value: i32, }\nimpl PublicStruct { pub fn new() PublicStruct { ret PublicStruct { value: 1 }; } }",
        )
        .expect("write helper.qz");

        let main_path = src.join("main.qz");
        fs::write(
            &main_path,
            "import helper.PublicStruct;\nfn main() void { var _s: PublicStruct = PublicStruct.new(); ret; }",
        )
        .expect("write main.qz");

        let result = load_programs(&[main_path]).expect("load programs");
        let namespaced_paths: HashSet<String> = result
            .namespaced_paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let report = crate::analysis::analyze_program_with_source_files(
            &result.merged_source,
            &result.program,
            result.library_fn_names,
            result.library_char_ranges,
            result.source_files,
            namespaced_paths,
        );
        assert!(
            report.errors.iter().all(|e| e.code != "S04"),
            "expected no S04 errors when importing public struct, got {:?}",
            report.errors
        );

        let _ = fs::remove_dir_all(root);
    }
}
