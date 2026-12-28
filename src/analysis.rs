// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use std::collections::HashSet;

use crate::bytecode::CertifiedEffects;
use crate::parser::ast::Program;
use crate::semantic::{Analyzer, SemanticReport, SourceFile};

pub fn analyze_program(
    src: &str,
    program: &Program,
    library_fn_names: HashSet<String>,
    library_char_ranges: Vec<std::ops::Range<usize>>,
) -> SemanticReport {
    analyze_program_with_source_files(
        src,
        program,
        library_fn_names,
        library_char_ranges,
        Vec::new(),
        HashSet::new(),
    )
}

pub fn analyze_program_with_source_files(
    src: &str,
    program: &Program,
    library_fn_names: HashSet<String>,
    library_char_ranges: Vec<std::ops::Range<usize>>,
    source_files: Vec<SourceFile>,
    namespaced_paths: HashSet<String>,
) -> SemanticReport {
    analyze_program_with_dependencies(
        src,
        program,
        library_fn_names,
        library_char_ranges,
        source_files,
        namespaced_paths,
        CertifiedEffects::new(),
    )
}

/// Analyze a loaded program together with the verified ownership records of
/// its QZI dependencies (`LoadResult::certified_effects`).
pub fn analyze_program_with_dependencies(
    _src: &str,
    program: &Program,
    library_fn_names: HashSet<String>,
    library_char_ranges: Vec<std::ops::Range<usize>>,
    source_files: Vec<SourceFile>,
    namespaced_paths: HashSet<String>,
    certified_effects: CertifiedEffects,
) -> SemanticReport {
    let mut analyzer = Analyzer::new();
    analyzer.set_library_fns(library_fn_names);
    analyzer.set_library_char_ranges(library_char_ranges);
    analyzer.set_source_files(source_files);
    analyzer.set_namespaced_paths(namespaced_paths);
    analyzer.set_certified_effects(certified_effects);
    analyzer.analyze_program(program)
}

/// [`analyze_program_with_dependencies`] after the compile-time constant
/// rewrites (`[T; EXPR]` lengths, D-033; constant patterns): returns the
/// program code generation must use and its report. When a constant cannot
/// be evaluated, the program is returned unchanged with the report
/// explaining why.
pub fn analyze_resolving_constants<'a>(
    src: &str,
    program: &'a Program,
    library_fn_names: HashSet<String>,
    library_char_ranges: Vec<std::ops::Range<usize>>,
    source_files: Vec<SourceFile>,
    namespaced_paths: HashSet<String>,
    certified_effects: CertifiedEffects,
) -> (std::borrow::Cow<'a, Program>, SemanticReport) {
    let analyze = |program: &Program| {
        analyze_program_with_dependencies(
            src,
            program,
            library_fn_names.clone(),
            library_char_ranges.clone(),
            source_files.clone(),
            namespaced_paths.clone(),
            certified_effects.clone(),
        )
    };
    match crate::semantic::separate_type_parameters(program, &source_files) {
        Some(separated) => {
            let (resolved, mut report) =
                crate::semantic::resolve_compile_time_constants(&separated.program, analyze);
            separated.restore_messages(&mut report);
            (std::borrow::Cow::Owned(resolved.into_owned()), report)
        }
        None => crate::semantic::resolve_compile_time_constants(program, analyze),
    }
}
