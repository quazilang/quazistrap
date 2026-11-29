// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::lexer::Lexer;
use crate::lexer::token::TokenKind;
use crate::parser::Parser;
use crate::parser::ast::{ImportItems, ItemKind, Program, Span};
use crate::semantic::{Analyzer, SemanticReport, Symbol, SymbolKind};

use crate::semantic::SourceFile;

#[derive(Debug, Eq, PartialEq)]
pub enum CancellableAnalysisError {
    Parse(String),
    Load(String),
    Cancelled,
}

/// Compiler-backed snapshot for one document and every file reached through
/// its configured import graph. Spans in `report` are coordinates in
/// `merged_source`; `source_files` and `effective_sources` rebase them to
/// individual LSP documents without rereading potentially stale disk text.
pub struct LoadedSnapshot {
    pub report: SemanticReport,
    pub source_files: Vec<SourceFile>,
    pub effective_sources: HashMap<PathBuf, String>,
    /// Project and dependency manifests and lock files the import graph was
    /// resolved with.
    pub manifests: Vec<(PathBuf, String)>,
    /// File names of every directory between a loaded file and the root that
    /// contains it: import resolution depends on which files exist there.
    pub directories: Vec<(PathBuf, Option<Vec<std::ffi::OsString>>)>,
}

/// Roots of the project, its dependencies and the standard library.
fn project_roots(context: Option<&crate::project::ProjectContext>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = context
        .into_iter()
        .flat_map(|context| {
            std::iter::once(context.config.root.clone())
                .chain(context.resolver.modules.values().map(|module| module.root.clone()))
        })
        .chain(crate::loader::find_builtin_std_root())
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

/// The manifests and lock files under `roots`, with their text.
fn project_manifests(roots: &[PathBuf]) -> Vec<(PathBuf, String)> {
    roots
        .iter()
        .flat_map(|root| [root.join("quazi.toml"), root.join("quazi.lock")])
        .filter_map(|path| std::fs::read_to_string(&path).ok().map(|text| (path, text)))
        .collect()
}

/// The sorted file names of `directory`, or `None` when it cannot be read.
pub(super) fn directory_listing(directory: &Path) -> Option<Vec<std::ffi::OsString>> {
    let mut names = std::fs::read_dir(directory)
        .ok()?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    names.sort();
    Some(names)
}

/// Listings of each loaded file's directory and its ancestors up to the
/// root containing it (only the directory itself outside every root).
fn import_directories(
    sources: &HashMap<PathBuf, String>,
    roots: &[PathBuf],
) -> Vec<(PathBuf, Option<Vec<std::ffi::OsString>>)> {
    let mut directories = HashSet::new();
    for path in sources.keys() {
        let mut directory = path.parent();
        while let Some(current) = directory {
            directories.insert(current.to_path_buf());
            let inside_root = roots
                .iter()
                .any(|root| current.starts_with(root) && current != root.as_path());
            if !inside_root {
                break;
            }
            directory = current.parent();
        }
    }
    let mut directories: Vec<PathBuf> = directories.into_iter().collect();
    directories.sort();
    directories
        .into_iter()
        .map(|directory| {
            let listing = directory_listing(&directory);
            (directory, listing)
        })
        .collect()
}

pub fn analyze_source(source: &str) -> Result<SemanticReport, String> {
    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize();
    let mut parser = Parser::new_with_source(tokens, source);
    let program = parser.parse()?;
    let (library_fn_names, library_symbols) = std_symbols_for_source(source, &program);
    let analyze = |program: &crate::parser::ast::Program| {
        let mut analyzer = Analyzer::new();
        analyzer.set_library_fns(library_fn_names.clone());
        analyzer.set_library_symbols(library_symbols.clone());
        analyzer.analyze_program(program)
    };
    // `[T; EXPR]` lengths and constant patterns first.
    Ok(crate::semantic::resolve_compile_time_constants(&program, analyze).1)
}

/// Analyze one open document while honoring a request/document cancellation
/// token during lexing, parsing, and semantic-analysis pass boundaries.
pub fn analyze_source_cancellable(
    source: &str,
    cancellation: &crate::cancel::CancellationToken,
) -> Result<SemanticReport, CancellableAnalysisError> {
    let mut lexer = Lexer::new(source);
    let tokens = lexer
        .tokenize_with_checkpoint(|| cancellation.check())
        .map_err(|_| CancellableAnalysisError::Cancelled)?;
    let mut parser = Parser::new_with_source(tokens, source);
    let program = parser
        .parse_cancellable(cancellation)
        .map_err(|error| match error {
            crate::parser::CancellableParseError::Parse(error) => {
                CancellableAnalysisError::Parse(error)
            }
            crate::parser::CancellableParseError::Cancelled => CancellableAnalysisError::Cancelled,
        })?;
    cancellation
        .check()
        .map_err(|_| CancellableAnalysisError::Cancelled)?;
    let mut analyzer = Analyzer::new();
    let (library_fn_names, library_symbols) = std_symbols_for_source(source, &program);
    analyzer.set_library_fns(library_fn_names);
    analyzer.set_library_symbols(library_symbols);
    analyzer
        .analyze_program_cancellable(&program, cancellation)
        .map_err(|_| CancellableAnalysisError::Cancelled)
}

/// Analyze the first parseable recovery candidate of a document whose parse
/// failed with `parse_error`, so semantic features see declarations at the
/// current text's offsets while the user is typing. `None` when no candidate
/// parses or analysis was cancelled.
pub fn analyze_recovered_source_cancellable(
    source: &str,
    parse_error: &str,
    cancellation: &crate::cancel::CancellationToken,
) -> Option<SemanticReport> {
    let line = super::diagnostics::parse_error_range(parse_error, source).start.line as usize + 1;
    super::recovery::candidates(source, line)
        .into_iter()
        .find_map(|candidate| match analyze_source_cancellable(&candidate, cancellation) {
            Ok(report) => Some(Ok(report)),
            Err(CancellableAnalysisError::Cancelled) => Some(Err(())),
            Err(_) => None,
        })
        .and_then(Result::ok)
}

#[cfg(test)]
pub fn analyze_loaded_document(
    path: &Path,
    overlays: &HashMap<PathBuf, String>,
) -> Result<LoadedSnapshot, String> {
    let path = path
        .canonicalize()
        .map_err(|error| format!("cannot resolve LSP document '{}': {error}", path.display()))?;
    let context = crate::project::ProjectContext::discover(&path)?;
    let roots = project_roots(context.as_ref());
    let manifests = project_manifests(&roots);
    let settings = context
        .as_ref()
        .map(|context| context.config.package)
        .unwrap_or_default();
    let target = crate::apply_package_settings(crate::backend::TargetSpec::host(), settings);
    let loaded = crate::loader::load_programs_configured_with_overlays_for_target(
        std::slice::from_ref(&path),
        context.as_ref().map(|context| &context.resolver),
        settings.std,
        &[],
        crate::cfg_target_for_spec(&target),
        overlays,
    )?;
    if let Some(error) = loaded.parse_error {
        return Err(error);
    }
    let namespaced_paths = loaded
        .namespaced_paths
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    let (_, report) = crate::analysis::analyze_resolving_constants(
        &loaded.merged_source,
        &loaded.program,
        loaded.library_fn_names,
        loaded.library_char_ranges,
        loaded.source_files.clone(),
        namespaced_paths,
        loaded.certified_effects.clone(),
    );
    Ok(LoadedSnapshot {
        report,
        source_files: loaded.source_files,
        directories: import_directories(&loaded.effective_sources, &roots),
        effective_sources: loaded.effective_sources,
        manifests,
    })
}

/// Analyze a loader-backed document while preserving cancellation as an
/// operational outcome across import traversal and semantic analysis.
pub fn analyze_loaded_document_cancellable(
    path: &Path,
    overlays: &HashMap<PathBuf, String>,
    cancellation: &crate::cancel::CancellationToken,
) -> Result<LoadedSnapshot, CancellableAnalysisError> {
    cancellation
        .check()
        .map_err(|_| CancellableAnalysisError::Cancelled)?;
    let path = path.canonicalize().map_err(|error| {
        CancellableAnalysisError::Load(format!(
            "cannot resolve LSP document '{}': {error}",
            path.display()
        ))
    })?;
    let context =
        crate::project::ProjectContext::discover(&path).map_err(CancellableAnalysisError::Load)?;
    let roots = project_roots(context.as_ref());
    let manifests = project_manifests(&roots);
    let settings = context
        .as_ref()
        .map(|context| context.config.package)
        .unwrap_or_default();
    let target = crate::apply_package_settings(crate::backend::TargetSpec::host(), settings);
    let loaded = crate::loader::load_programs_configured_with_overlays_for_target_cancellable(
        std::slice::from_ref(&path),
        context.as_ref().map(|context| &context.resolver),
        settings.std,
        &[],
        crate::cfg_target_for_spec(&target),
        overlays,
        cancellation,
    )
    .map_err(|error| match error {
        crate::loader::CancellableLoadError::Load(error) => CancellableAnalysisError::Load(error),
        crate::loader::CancellableLoadError::Cancelled => CancellableAnalysisError::Cancelled,
    })?;
    if let Some(error) = loaded.parse_error {
        return Err(CancellableAnalysisError::Parse(error));
    }
    let namespaced_paths = loaded
        .namespaced_paths
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    let mut analyzer = Analyzer::new();
    analyzer.set_library_fns(loaded.library_fn_names);
    analyzer.set_library_char_ranges(loaded.library_char_ranges);
    analyzer.set_source_files(loaded.source_files.clone());
    analyzer.set_namespaced_paths(namespaced_paths);
    analyzer.set_certified_effects(loaded.certified_effects);
    let report = analyzer
        .analyze_program_cancellable(&loaded.program, cancellation)
        .map_err(|_| CancellableAnalysisError::Cancelled)?;
    Ok(LoadedSnapshot {
        report,
        source_files: loaded.source_files,
        directories: import_directories(&loaded.effective_sources, &roots),
        effective_sources: loaded.effective_sources,
        manifests,
    })
}

fn std_symbols_for_source(
    source: &str,
    program: &Program,
) -> (HashSet<String>, Vec<(String, Symbol)>) {
    let Some(std_src_dir) = find_std_src_dir() else {
        return (HashSet::new(), Vec::new());
    };

    let user_fn_names = user_function_names(program);
    let explicitly_imported = explicitly_imported_std_leaf_names(program);
    let shadowed_names: HashSet<String> = user_fn_names
        .difference(&explicitly_imported)
        .cloned()
        .collect();

    let mut modules = used_std_modules(source);
    for item in &program.items {
        let ItemKind::Import(import_path) = &item.node else {
            continue;
        };

        let Some((base, remainder)) = import_base_and_remainder(import_path) else {
            continue;
        };

        if base != "std" {
            continue;
        }

        let module = remainder
            .first()
            .cloned()
            .unwrap_or_else(|| "core".to_string());
        modules.insert(module);
    }

    if modules.is_empty() {
        modules.insert("core".to_string());
    }

    let mut names = HashSet::new();
    let mut symbols = Vec::new();
    for module in modules {
        let path = std_src_dir.join(format!("{module}.qz"));
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(lib_program) = parse_program(&src) else {
            continue;
        };

        for item in lib_program.items {
            if let ItemKind::Fn {
                name,
                return_ty,
                params,
                attributes,
                pub_fn,
                unsafe_fn,
                ..
            } = item.node
            {
                if shadowed_names.contains(&name) {
                    continue;
                }
                let is_syscall_or_api = attributes
                    .iter()
                    .any(|a| matches!(a.name.as_str(), "syscall" | "api"));
                names.insert(name.clone());
                symbols.push((
                    name,
                    Symbol {
                        kind: SymbolKind::Function,
                        ty: Some(return_ty.node),
                        span: zero_span(),
                        params: params.into_iter().map(|p| p.ty.node).collect(),
                        used: true,
                        initialized: true,
                        is_import: false,
                        import_path: None,
                        const_value: None,
                        variadic: false,
                        attributes: attributes.into_iter().map(|a| a.name).collect(),
                        public: pub_fn,
                        unsafe_fn: unsafe_fn || is_syscall_or_api,
                        generic_params: vec![],
                    },
                ));
            }
        }
    }

    (names, symbols)
}

fn user_function_names(program: &Program) -> HashSet<String> {
    program
        .items
        .iter()
        .filter_map(|item| match &item.node {
            ItemKind::Fn { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

fn explicitly_imported_std_leaf_names(program: &Program) -> HashSet<String> {
    let mut names = HashSet::new();
    for item in &program.items {
        let ItemKind::Import(import_path) = &item.node else {
            continue;
        };
        let Some((base, _)) = import_base_and_remainder(import_path) else {
            continue;
        };
        if base != "std" {
            continue;
        }
        match &import_path.items {
            ImportItems::Single(name) | ImportItems::Aliased(name, _) => {
                names.insert(name.clone());
            }
            ImportItems::Multiple(items) => {
                names.extend(items.iter().cloned());
            }
            ImportItems::All => {}
        }
    }
    names
}

fn used_std_modules(source: &str) -> HashSet<String> {
    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize();
    let mut modules = HashSet::new();

    for window in tokens.windows(4) {
        if matches!(&window[0].kind, TokenKind::Ident(name) if name == "std")
            && matches!(window[1].kind, TokenKind::Dot)
            && matches!(&window[2].kind, TokenKind::Ident(_))
            && matches!(window[3].kind, TokenKind::Dot)
            && let TokenKind::Ident(module) = &window[2].kind
        {
            modules.insert(module.clone());
        }
    }

    modules
}

fn parse_program(source: &str) -> Result<Program, String> {
    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize();
    let mut parser = Parser::new_with_source(tokens, source);
    parser.parse()
}

fn import_base_and_remainder(
    import_path: &crate::parser::ast::ImportPath,
) -> Option<(String, Vec<String>)> {
    match &import_path.items {
        ImportItems::Single(name) | ImportItems::Aliased(name, _) => {
            let mut segments = import_path.path.clone();
            segments.push(name.clone());
            let base = segments.first()?.clone();
            let remainder = segments.into_iter().skip(1).collect();
            Some((base, remainder))
        }
        ImportItems::Multiple(_) | ImportItems::All => {
            let base = import_path.path.first()?.clone();
            let remainder = import_path.path.iter().skip(1).cloned().collect();
            Some((base, remainder))
        }
    }
}

fn find_std_src_dir() -> Option<PathBuf> {
    crate::loader::find_builtin_std_root().map(|p| p.join("src"))
}

fn zero_span() -> Span {
    Span {
        line: 0,
        col: 0,
        start: 0,
        end: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn cancelled_analysis_does_not_create_a_parse_diagnostic() {
        let cancellation = crate::cancel::CancellationToken::new();
        cancellation.cancel();

        assert!(matches!(
            analyze_source_cancellable("const value: i32 = 1;", &cancellation),
            Err(CancellableAnalysisError::Cancelled)
        ));
    }

    #[test]
    fn unparseable_documents_are_analyzed_through_recovery() {
        let source = "fn helper(count: i32) i32 { ret count; }\n\nfn main() void {\n    const total: i32 = helper(2);\n    helper(total, \n}\n\nfn after() void {}\n";
        let cancellation = crate::cancel::CancellationToken::new();
        let Err(CancellableAnalysisError::Parse(error)) =
            analyze_source_cancellable(source, &cancellation)
        else {
            panic!("the unfinished call must not parse");
        };
        let report = analyze_recovered_source_cancellable(source, &error, &cancellation)
            .expect("a recovery candidate parses");
        let span_of = |name: &str| {
            report
                .symbol_table
                .entries
                .iter()
                .find(|entry| entry.name == name)
                .map(|entry| entry.symbol.span.start)
        };
        // Declarations before and after the broken line keep their offsets.
        let char_offset = |needle: &str| source[..source.find(needle).unwrap()].chars().count();
        assert_eq!(span_of("helper"), Some(char_offset("fn helper")));
        assert_eq!(span_of("total"), Some(char_offset("const total")));
        assert_eq!(span_of("after"), Some(char_offset("fn after")));
    }

    #[test]
    fn cancelled_loaded_analysis_stops_before_loader_io() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "quazi_lsp_cancelled_loader_{}_{}.qz",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::write(&path, "fn main() void { ret; }").expect("write source");
        let cancellation = crate::cancel::CancellationToken::new();
        cancellation.cancel();

        let result = analyze_loaded_document_cancellable(&path, &HashMap::new(), &cancellation);

        assert!(matches!(result, Err(CancellableAnalysisError::Cancelled)));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn resolves_explicit_std_function_import() {
        let report = analyze_source(
            r#"
import std.core.write;

fn main() void {
    unsafe { write(1, "x", 1); }
    ret;
}
"#,
        )
        .expect("analyze source");

        assert!(
            report.errors.is_empty(),
            "expected std.core.write to resolve, got {:?}",
            report.errors
        );
    }

    #[test]
    fn resolves_qualified_std_function_call() {
        let report = analyze_source(
            r#"
import std;

fn main() void {
    std.core.write(1, "x", 1);
    ret;
}
"#,
        )
        .expect("analyze source");

        assert!(
            report.errors.is_empty(),
            "expected std.core.write qualified call to resolve, got {:?}",
            report.errors
        );
    }

    #[test]
    fn keeps_unqualified_std_function_out_of_scope_without_leaf_import() {
        let report = analyze_source(
            r#"
import std;

fn main() void {
    write(1, "x", 1);
    ret;
}
"#,
        )
        .expect("analyze source");

        assert!(
            report
                .errors
                .iter()
                .any(|err| err.message.contains("'write' is not in scope")),
            "expected unqualified std write to require explicit import, got {:?}",
            report.errors
        );
    }

    #[test]
    fn user_function_shadows_unimported_std_function() {
        let report = analyze_source(
            r#"
import std.core.write;
import std;

fn exit() void {
    unsafe { std.windows.exit_process(67); }
}

fn main() i32 {
    const msg: str = "hey!\n";
    unsafe { write(1, msg, msg.len()); }
    exit();
    ret 0;
}
"#,
        )
        .expect("analyze source");

        assert!(
            report.errors.is_empty(),
            "expected user exit to shadow unimported std exit, got {:?}",
            report.errors
        );
    }
}
