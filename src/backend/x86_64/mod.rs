// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

pub mod encoder;
pub mod relocations;
pub mod runtime;
pub mod sections;
pub mod start;
pub mod symbols;
pub mod sysv_abi;

use object::Endianness;
use object::SymbolScope;
use object::write::Object;

use crate::backend::target;
use crate::backend::{Backend, BackendError, ObjectOutput, TargetSpec};
use crate::bytecode::Chunk;
use crate::semantic::SemanticReport;

use encoder::FnEncoder;
use relocations::write_reloc;
use sections::SectionAccumulator;
use start::StartStub;
use symbols::SymbolTable;

fn safe_label(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub struct ElfBackend;
pub struct PeBackend;

fn emit_native_object(
    chunks: &[Chunk],
    target: &TargetSpec,
    entry_name: &[u8],
    report: Option<&SemanticReport>,
    main_takes_args: bool,
) -> Result<ObjectOutput, BackendError> {
    // A program linked from QZI artifacts keeps its cleanup pads through
    // code generation (D-041); drop them once the whole program shows that
    // no panic can be isolated.
    let mut stripped;
    let chunks = if chunks.iter().any(|chunk| {
        chunk.code.iter().any(|instr| instr.opcode == crate::bytecode::opcode::Opcode::SetPad as u8)
    }) {
        stripped = chunks.to_vec();
        crate::bytecode::chunk::strip_unused_pads(&mut stripped);
        &stripped[..]
    } else {
        chunks
    };
    let main_takes_args = report
        .map(|report| report.main_takes_args)
        .unwrap_or(main_takes_args);
    let mut obj = Object::new(
        target.binary_format(),
        target.object_architecture(),
        Endianness::Little,
    );

    let mut sym_table = SymbolTable::new();
    let section_acc = SectionAccumulator::new(&mut obj);

    // NetBSD's exec loader requires a recognized allocated PT_NOTE, including
    // on binaries built by an external linker. The built-in linker also emits
    // the note itself; it intentionally ignores this input section.
    // Linux and Windows object layouts remain unchanged.
    if target.os == target::Os::NetBsd {
        let note = obj.add_section(
            Vec::new(),
            b".note.netbsd.ident".to_vec(),
            object::SectionKind::Note,
        );
        obj.section_mut(note).flags = object::SectionFlags::Elf { sh_flags: 0x2 };
        obj.append_section_data(
            note,
            &super::builtin_netbsd_linker::NETBSD_NOTE,
            4,
        );
    }

    let str_syms_per_chunk = section_acc.build_rodata(&mut obj, &mut sym_table, chunks);
    let bss_syms_per_chunk = section_acc.build_bss(&mut obj, &mut sym_table, chunks);

    let mut text_bytes: Vec<u8> = Vec::new();
    let mut all_relocs: Vec<(relocations::PendingReloc, Option<String>)> = Vec::new();
    // Intrinsic wrappers get a private prefix so their call_ext targets (e.g. "malloc")
    // resolve to the external CRT symbol, not back to the wrapper itself.
    let embedded_export_symbols: std::collections::HashSet<&str> = chunks
        .iter()
        .filter_map(|chunk| chunk.export.as_ref().map(|export| export.symbol.as_str()))
        .collect();
    let fn_names: Vec<String> = chunks
        .iter()
        .map(|c| {
            if let Some(export) = &c.export {
                export.symbol.clone()
            } else if c.intrinsic {
                format!("__quazi_intr_{}", safe_label(&c.name))
            } else if let Some(symbol) = report
                .and_then(|r| r.exported_symbols.get(&c.name))
                .filter(|symbol| !embedded_export_symbols.contains(symbol.as_str()))
            {
                symbol.clone()
            } else {
                let name = if c.native_unmangled && !c.name.starts_with("__quazi_") {
                    safe_label(c.name.rsplit('.').next().unwrap_or(&c.name))
                } else {
                    safe_label(&c.name)
                };
                // An embedded C-ABI adapter owns the stable `@export` symbol;
                // the Quazi body it wraps keeps a private name.
                if embedded_export_symbols.contains(name.as_str()) {
                    format!("__quazi_export_body_{name}")
                } else {
                    name
                }
            }
        })
        .collect();
    let mut native_names = std::collections::HashSet::new();
    if let Some(duplicate) = fn_names
        .iter()
        .find(|name| !native_names.insert(name.as_str()))
    {
        return Err(BackendError(format!(
            "native symbol collision `{duplicate}`: two functions map to one native symbol; check `@export` names and package.mangling"
        )));
    }

    // Encode every function first, then fold identical bodies (ICF):
    // monomorphization emits copies such as `Result.is_err<A, E>` for every
    // `A` whose machine code and relocations are identical. Calls to folded
    // copies are compared through their canonical function, so folding runs
    // to a fixed point. A folded function's symbol names the first copy.
    // Exported functions keep their own body (a C caller may compare addresses).
    let unwinding = chunks
        .iter()
        .any(|chunk| chunk.code.iter().any(|instr| instr.opcode == crate::bytecode::opcode::Opcode::SetPad as u8));
    let mut encoded = Vec::with_capacity(chunks.len());
    for (chunk_idx, chunk) in chunks.iter().enumerate() {
        let encoder = FnEncoder {
            chunk,
            fn_table: &fn_names,
            fn_offset: 0,
            str_syms: &str_syms_per_chunk[chunk_idx],
            bss_syms: &bss_syms_per_chunk[chunk_idx],
            target,
            rax_slot: Default::default(),
            unwinding,
        };
        let (fn_bytes, fn_relocs) = encoder.encode()?;
        let is_exported = chunk.export.is_some()
            || report.is_some_and(|r| {
                r.exported_symbols
                    .get(&chunk.name)
                    .is_some_and(|symbol| !embedded_export_symbols.contains(symbol.as_str()))
            });
        encoded.push((fn_bytes, fn_relocs, is_exported));
    }
    let canonical = fold_identical_functions(&encoded, &fn_names, |symbol| {
        // Interned strings share rodata bytes under per-chunk names.
        sym_table
            .get_defined(symbol)
            .filter(|_| symbol.starts_with("__quazi_str_"))
            .map(|id| obj.symbol(id).value)
    });

    let mut emitted_at: Vec<(usize, usize)> = vec![(0, 0); chunks.len()];
    for (chunk_idx, (chunk, (fn_bytes, fn_relocs, is_exported))) in
        chunks.iter().zip(encoded).enumerate()
    {
        let scope = if chunk.intrinsic {
            SymbolScope::Compilation
        } else if is_exported && !fn_names[chunk_idx].starts_with("__quazi_") {
            SymbolScope::Dynamic
        } else {
            // Runtime entry points the prelude and std export for their own
            // use (`@export("__quazi_...")`, such as thread and qoroutine
            // entries) link across objects but stay out of a shared
            // library's export table, which holds the user's `@export`s only.
            SymbolScope::Linkage
        };
        if canonical[chunk_idx] != chunk_idx {
            let (offset, length) = emitted_at[canonical[chunk_idx]];
            sym_table.define_function(
                &mut obj,
                section_acc.text_id,
                &fn_names[chunk_idx],
                offset as u64,
                length as u64,
                scope,
            );
            continue;
        }
        let fn_offset = text_bytes.len();
        emitted_at[chunk_idx] = (fn_offset, fn_bytes.len());
        sym_table.define_function(
            &mut obj,
            section_acc.text_id,
            &fn_names[chunk_idx],
            fn_offset as u64,
            fn_bytes.len() as u64,
            scope,
        );
        if chunk.export.is_some() {
            let adapter_name = safe_label(&chunk.name);
            if adapter_name != fn_names[chunk_idx] {
                // C consumers use the stable @export symbol, while a Quazi
                // callback conversion names the synthetic adapter directly.
                // Both symbols must resolve to the same machine-code range.
                sym_table.define_function(
                    &mut obj,
                    section_acc.text_id,
                    &adapter_name,
                    fn_offset as u64,
                    fn_bytes.len() as u64,
                    SymbolScope::Compilation,
                );
            }
        }

        for mut reloc in fn_relocs {
            reloc.offset_in_text += fn_offset;
            all_relocs.push((reloc, None));
        }
        text_bytes.extend_from_slice(&fn_bytes);
    }

    // The Linux and Windows crash handlers and the backtraces name addresses through a
    // table of emitted bodies (folded copies share their canonical body's entry).
    if target.emit_start
        && !target.no_crash
        && matches!(target.os, target::Os::Linux | target::Os::Windows | target::Os::NetBsd)
    {
        let functions: Vec<(&str, &str, u64)> = chunks
            .iter()
            .enumerate()
            .filter(|(index, _)| canonical[*index] == *index)
            .map(|(index, chunk)| {
                (
                    chunk.name.as_str(),
                    fn_names[index].as_str(),
                    emitted_at[index].1 as u64,
                )
            })
            .collect();
        section_acc.build_function_table(&mut obj, &mut sym_table, &functions)?;
    }

    if target.emit_start {
        let stub_offset = text_bytes.len();
        let no_crash = target.no_crash;
        let stub = if target.os == target::Os::Windows {
            StartStub::generate_windows(stub_offset, no_crash, main_takes_args)
        } else if target.os == target::Os::NetBsd {
            StartStub::generate_netbsd(stub_offset, no_crash, main_takes_args)
        } else {
            StartStub::generate(stub_offset, no_crash, main_takes_args, target.libc)
        };

        obj.add_symbol(object::write::Symbol {
            name: entry_name.to_vec(),
            value: (stub_offset + stub.start_offset) as u64,
            size: (stub.bytes.len() - stub.start_offset) as u64,
            kind: object::SymbolKind::Text,
            scope: object::SymbolScope::Linkage,
            weak: false,
            section: object::write::SymbolSection::Section(section_acc.text_id),
            flags: object::SymbolFlags::None,
        });

        for (name, offset_in_stub, size) in &stub.extra_symbols {
            sym_table.define_function(
                &mut obj,
                section_acc.text_id,
                name,
                (stub_offset + offset_in_stub) as u64,
                *size as u64,
                SymbolScope::Compilation,
            );
        }

        for reloc in stub.relocs {
            all_relocs.push((reloc, None));
        }
        text_bytes.extend_from_slice(&stub.bytes);
    }

    // Object/static/shared-library outputs have no process startup stub. Keep
    // panic paths linkable by providing the startup-owned backtrace hook as a
    // no-op; an embedding executable may replace diagnostics at its boundary.
    if !target.emit_start
        && all_relocs
            .iter()
            .any(|(reloc, _)| reloc.symbol == "__quazi_print_backtrace")
    {
        let offset = text_bytes.len();
        sym_table.define_function(
            &mut obj,
            section_acc.text_id,
            "__quazi_print_backtrace",
            offset as u64,
            1,
            SymbolScope::Compilation,
        );
        text_bytes.push(0xC3); // ret
    }

    if target.os == target::Os::Linux {
        // With libc linked, the C library provides the allocator and memory
        // routines (one heap shared with C code, visible to tools such as
        // valgrind); the embedded versions serve libc-free programs.
        const LIBC_PROVIDED: [&str; 10] = [
            "malloc", "free", "calloc", "realloc", "memcpy", "memmove", "memset", "memcmp",
            "strcpy", "strcat",
        ];
        let requested_runtime_symbols: std::collections::HashSet<String> = all_relocs
            .iter()
            .filter_map(|(reloc, _)| {
                sym_table
                    .get_defined(&reloc.symbol)
                    .is_none()
                    .then(|| reloc.symbol.clone())
            })
            .filter(|symbol| !(target.libc && LIBC_PROVIDED.contains(&symbol.as_str())))
            .collect();
        for function in
            runtime::generate_required(&requested_runtime_symbols).map_err(BackendError)?
        {
            let offset = text_bytes.len();
            sym_table.define_function(
                &mut obj,
                section_acc.text_id,
                function.name,
                offset as u64,
                function.bytes.len() as u64,
                SymbolScope::Compilation,
            );
            text_bytes.extend_from_slice(&function.bytes);
            for relocation in function.relocations {
                all_relocs.push((
                    relocations::PendingReloc {
                        offset_in_text: offset + relocation.offset,
                        kind: if relocation.call {
                            relocations::RelocKind::Plt32
                        } else {
                            relocations::RelocKind::Pc32
                        },
                        symbol: relocation.symbol.to_string(),
                        addend: -4,
                    },
                    None,
                ));
            }
        }
    }

    section_acc.write_text(&mut obj, &text_bytes);

    let layouts = crate::bytecode::vtable::validate_vtable_targets(chunks).map_err(BackendError)?;
    let function_symbols = chunks
        .iter()
        .zip(&fn_names)
        .map(|(chunk, native)| (chunk.name.as_str(), native.as_str()))
        .collect();
    section_acc.build_vtables(&mut obj, &mut sym_table, &layouts, &function_symbols)?;

    let bin_fmt = target.binary_format();

    for (reloc, _) in all_relocs {
        let sym_id = sym_table.get_defined(&reloc.symbol).unwrap_or_else(|| {
            if reloc.kind == relocations::RelocKind::Pc32 {
                sym_table.get_or_add_undef_data(&mut obj, &reloc.symbol)
            } else {
                sym_table.get_or_add_undef(&mut obj, &reloc.symbol)
            }
        });

        write_reloc(
            &mut obj,
            section_acc.text_id,
            reloc.offset_in_text as u64,
            reloc.kind,
            sym_id,
            reloc.addend,
            bin_fmt,
        );
    }

    let bytes = obj.write().map_err(|e| BackendError(e.to_string()))?;
    Ok(ObjectOutput { bytes })
}

impl Backend for ElfBackend {
    fn compile(
        &self,
        chunks: &[Chunk],
        target: &TargetSpec,
        report: Option<&SemanticReport>,
        main_takes_args: bool,
    ) -> Result<ObjectOutput, BackendError> {
        emit_native_object(
            chunks,
            target,
            b"_start",
            report,
            main_takes_args,
        )
    }
}

impl Backend for PeBackend {
    fn compile(
        &self,
        chunks: &[Chunk],
        target: &TargetSpec,
        report: Option<&SemanticReport>,
        main_takes_args: bool,
    ) -> Result<ObjectOutput, BackendError> {
        emit_native_object(
            chunks,
            target,
            b"mainCRTStartup",
            report,
            main_takes_args,
        )
    }
}


/// For each function, the index of the first function whose machine code
/// and relocations are identical (itself when unique). Relocations to
/// functions compare through the callee's canonical index, and interned
/// data through `data_identity`. Exported functions are never folded.
fn fold_identical_functions(
    encoded: &[(Vec<u8>, Vec<relocations::PendingReloc>, bool)],
    fn_names: &[String],
    data_identity: impl Fn(&str) -> Option<u64>,
) -> Vec<usize> {
    let index_of: std::collections::HashMap<&str, usize> = fn_names
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index))
        .collect();
    let mut canonical: Vec<usize> = (0..encoded.len()).collect();
    // Each round can only merge more functions; a small bound keeps
    // pathological inputs linear.
    for _ in 0..8 {
        let mut first: std::collections::HashMap<(&[u8], Vec<(usize, relocations::RelocKind, String, i64)>), usize> =
            std::collections::HashMap::new();
        let mut next = canonical.clone();
        for (index, (bytes, relocs, exported)) in encoded.iter().enumerate() {
            if *exported {
                continue;
            }
            let normalized = relocs
                .iter()
                .map(|reloc| {
                    let target = if let Some(&callee) = index_of.get(reloc.symbol.as_str()) {
                        format!("fn#{}", canonical[callee])
                    } else if let Some(offset) = data_identity(&reloc.symbol) {
                        format!("rodata+{offset}")
                    } else {
                        reloc.symbol.clone()
                    };
                    (reloc.offset_in_text, reloc.kind, target, reloc.addend)
                })
                .collect();
            next[index] = *first.entry((bytes.as_slice(), normalized)).or_insert(index);
        }
        if next == canonical {
            break;
        }
        canonical = next;
    }
    canonical
}

#[cfg(test)]
mod tests {
    use object::{Object as _, ObjectSymbol as _};

    use super::*;

    #[test]
    fn identical_functions_fold_through_folded_callees() {
        let call = |symbol: &str| relocations::PendingReloc {
            offset_in_text: 1,
            kind: relocations::RelocKind::Plt32,
            symbol: symbol.to_string(),
            addend: -4,
        };
        let names: Vec<String> = ["leaf_a", "leaf_b", "caller_a", "caller_b", "export", "export_copy"]
            .iter()
            .map(|name| name.to_string())
            .collect();
        let encoded = vec![
            (vec![0xC3], vec![], false),
            (vec![0xC3], vec![], false),
            (vec![0xE8, 0, 0, 0, 0, 0xC3], vec![call("leaf_a")], false),
            (vec![0xE8, 0, 0, 0, 0, 0xC3], vec![call("leaf_b")], false),
            (vec![0x90, 0xC3], vec![], true),
            (vec![0x90, 0xC3], vec![], true),
        ];
        let canonical = fold_identical_functions(&encoded, &names, |_| None);
        // Leaves fold first; callers then fold because their callees did.
        // Exported functions keep their own addresses.
        assert_eq!(canonical, vec![0, 0, 2, 2, 4, 5]);
    }
    use crate::abi::{AbiSignature, AbiType, ForeignSymbol};
    use crate::backend::target::{Abi, Arch, Os};
    use crate::bytecode::chunk::ConstPoolEntry;
    use crate::bytecode::instruction::{ri16, rrr};
    use crate::bytecode::opcode::Opcode;

    fn returning_main() -> Chunk {
        let mut main = Chunk::new("main");
        main.reg_count = 1;
        main.emit(ri16(Opcode::MovI, 0, 0));
        main.emit(rrr(Opcode::Ret, 0, 0, 0));
        main
    }

    #[test]
    fn elf_objects_declare_non_executable_stack_without_affecting_coff() {
        use object::ObjectSection as _;
        let original = vec![returning_main()];
        let bytes = crate::bytecode::chunk::serialize_qzi(&original).unwrap();
        let restored = crate::bytecode::chunk::deserialize_qzi(&bytes).unwrap();
        for chunks in [&original, &restored] {
            for start in [true, false] {
                let mut target = TargetSpec::x86_64_linux();
                target.emit_start = start;
                let output = ElfBackend.compile(chunks, &target, None, false).unwrap();
                let file = object::File::parse(output.bytes.as_slice()).unwrap();
                let marker = file
                    .section_by_name(".note.GNU-stack")
                    .expect("ELF producers must declare their stack requirement");
                assert_eq!(marker.size(), 0);
                assert_eq!(marker.flags(), object::SectionFlags::Elf { sh_flags: 0 });
                // Despite its conventional name, this is PROGBITS, not an
                // ELF note record with an owner/type/descriptor payload.
                assert_eq!(marker.kind(), object::SectionKind::Other);
                let mut target = TargetSpec::x86_64_windows();
                target.emit_start = start;
                let output = PeBackend.compile(chunks, &target, None, false).unwrap();
                let file = object::File::parse(output.bytes.as_slice()).unwrap();
                assert!(file.section_by_name(".note.GNU-stack").is_none());
            }
        }
    }

    #[test]
    fn netbsd_object_carries_allocated_abi_note_for_external_ld() {
        use object::ObjectSection as _;
        let source = vec![returning_main()];
        let output = ElfBackend
            .compile(&source, &TargetSpec::x86_64_netbsd(), None, false)
            .expect("emit NetBSD object");
        let file = object::File::parse(output.bytes.as_slice()).expect("parse ELF object");
        let note = file.section_by_name(".note.netbsd.ident").expect("NetBSD ABI note");
        assert_eq!(note.kind(), object::SectionKind::Note);
        assert_eq!(note.flags(), object::SectionFlags::Elf { sh_flags: 0x2 });
        assert_eq!(note.align(), 4);
        assert_eq!(note.data().unwrap(), &super::super::builtin_netbsd_linker::NETBSD_NOTE[..]);

        // An ELF note must not leak into Linux objects.
        let linux = ElfBackend
            .compile(&source, &TargetSpec::x86_64_linux(), None, false)
            .expect("emit Linux object");
        let linux = object::File::parse(linux.bytes.as_slice()).expect("parse Linux object");
        assert!(linux.section_by_name(".note.netbsd.ident").is_none());
    }

    #[test]
    fn portable_vtables_resolve_actual_native_names_without_source_report() {
        use crate::bytecode::ConstPoolEntry;
        use crate::bytecode::vtable::VtableLayout;
        let layout = VtableLayout {
            type_name: "T".into(),
            trait_name: "R".into(),
            methods: vec!["pkg.read".into()],
        };
        let marker = VtableLayout {
            type_name: "T".into(),
            trait_name: "Marker".into(),
            methods: vec![],
        };
        let mut main = returning_main();
        main.constants = vec![
            ConstPoolEntry::Vtable(layout.clone()),
            ConstPoolEntry::Vtable(marker.clone()),
        ];
        let mut method = returning_main();
        method.name = "pkg.read".into();
        method.native_unmangled = true;
        for target in [
            TargetSpec::x86_64_linux().without_start(),
            TargetSpec::x86_64_windows().without_start(),
        ] {
            let chunks = [main.clone(), method.clone()];
            let output = match target.os {
                Os::Linux => ElfBackend.compile(&chunks, &target, None, false),
                Os::Windows => PeBackend.compile(&chunks, &target, None, false),
                _ => unreachable!(),
            }
            .unwrap();
            let object = object::File::parse(output.bytes.as_slice()).unwrap();
            for expected in [layout.symbol(), marker.symbol()] {
                let symbol = object
                    .symbols()
                    .find(|symbol| symbol.name() == Ok(expected.as_str()))
                    .unwrap();
                assert!(!symbol.is_undefined());
                assert_eq!(symbol.size(), if target.os == Os::Linux { 8 } else { 0 });
            }
            assert!(
                object
                    .symbols()
                    .any(|symbol| symbol.name() == Ok("read") && !symbol.is_undefined())
            );
            assert!(
                !object
                    .symbols()
                    .any(|symbol| symbol.name() == Ok("pkg_read"))
            );
            use object::ObjectSection;
            assert!(
                object
                    .sections()
                    .flat_map(|section| section.relocations())
                    .any(|(_, relocation)| {
                        if let object::RelocationTarget::Symbol(index) = relocation.target() {
                            object.symbol_by_index(index).unwrap().name() == Ok("read")
                        } else {
                            false
                        }
                    })
            );
        }
    }

    #[test]
    fn executable_objects_define_platform_entry_points() {
        for (target, expected) in [
            (TargetSpec::x86_64_linux(), "_start"),
            (TargetSpec::x86_64_windows(), "mainCRTStartup"),
        ] {
            let output = match target.os {
                Os::Linux => ElfBackend.compile(&[returning_main()], &target, None, false),
                Os::Windows => PeBackend.compile(&[returning_main()], &target, None, false),
                Os::NetBsd | Os::None => unreachable!("test only covers supported native backends"),
            }
            .expect("executable object should compile");
            let object = object::File::parse(output.bytes.as_slice()).expect("valid object");
            let entry = object
                .symbols()
                .find(|symbol| symbol.name() == Ok(expected))
                .unwrap_or_else(|| panic!("missing platform entry point `{expected}`"));
            assert!(!entry.is_undefined());
        }
    }

    #[test]
    fn shared_library_objects_omit_process_entry_points() {
        for target in [
            TargetSpec::x86_64_linux().without_start(),
            TargetSpec::x86_64_windows().without_start(),
        ] {
            let output = match target.os {
                Os::Linux => ElfBackend.compile(&[returning_main()], &target, None, false),
                Os::Windows => PeBackend.compile(&[returning_main()], &target, None, false),
                Os::NetBsd | Os::None => unreachable!("test only covers supported native backends"),
            }
            .expect("shared-library object should compile");
            let object = object::File::parse(output.bytes.as_slice()).expect("valid object");
            assert!(
                object
                    .symbols()
                    .all(|symbol| { !matches!(symbol.name(), Ok("_start" | "mainCRTStartup")) })
            );
        }
    }

    #[test]
    fn package_can_disable_native_symbol_mangling() {
        let mut first = returning_main();
        first.name = "alpha.first".to_string();
        first.native_unmangled = true;
        let mut second = returning_main();
        second.name = "beta.second".to_string();
        second.native_unmangled = true;
        let target = TargetSpec::x86_64_linux().without_start();
        let output = ElfBackend
            .compile(&[first, second], &target, None, false)
            .expect("unmangled object should compile");
        let object = object::File::parse(output.bytes.as_slice()).expect("valid object");
        let symbols: std::collections::HashSet<_> = object
            .symbols()
            .filter_map(|symbol| symbol.name().ok())
            .collect();
        assert!(symbols.contains("first"));
        assert!(symbols.contains("second"));
        assert!(!symbols.contains("alpha_first"));
    }

    #[test]
    fn unmangled_native_symbol_collisions_are_errors() {
        let mut first = returning_main();
        first.name = "alpha.same".to_string();
        first.native_unmangled = true;
        let mut second = returning_main();
        second.name = "beta.same".to_string();
        second.native_unmangled = true;
        let target = TargetSpec::x86_64_linux().without_start();
        let error = ElfBackend
            .compile(&[first, second], &target, None, false)
            .err()
            .expect("duplicate bare names must fail");
        assert!(error.0.contains("native symbol collision `same`"));
    }

    #[test]
    fn export_adapter_keeps_its_symbol_when_the_wrapped_body_is_unmangled() {
        // An entry-file `@export fn twice` used as a callback: the body chunk is
        // named `twice` and its adapter exports the stable symbol `twice`.
        let mut body = returning_main();
        body.name = "twice".to_string();
        body.native_unmangled = true;
        let mut adapter = Chunk::new("__quazi_export_adapter_twice_0");
        adapter.reg_count = 1;
        adapter.export = Some(ForeignSymbol {
            symbol: "twice".to_string(),
            signature: AbiSignature {
                params: Vec::new(),
                return_type: AbiType::Void,
                variadic: false,
            },
        });
        adapter.emit(rrr(Opcode::Ret, 0, 0, 0));
        let target = TargetSpec::x86_64_linux().without_start();
        let output = ElfBackend
            .compile(&[body, adapter], &target, None, false)
            .expect("the body must not collide with its own adapter");
        let object = object::File::parse(output.bytes.as_slice()).expect("valid object");
        let symbols: std::collections::HashSet<_> = object
            .symbols()
            .filter_map(|symbol| symbol.name().ok())
            .collect();
        assert!(symbols.contains("twice"));
        assert!(symbols.contains("__quazi_export_body_twice"));
    }

    #[test]
    fn runtime_exports_stay_out_of_the_dynamic_export_table() {
        let exported = |name: &str, symbol: &str| {
            let mut chunk = returning_main();
            chunk.name = name.to_string();
            chunk.export = Some(ForeignSymbol {
                symbol: symbol.to_string(),
                signature: AbiSignature {
                    params: Vec::new(),
                    return_type: AbiType::Void,
                    variadic: false,
                },
            });
            chunk
        };
        let chunks = [
            exported("user", "quazi_add"),
            exported("runtime", "__quazi_qo_worker"),
        ];
        let target = TargetSpec::x86_64_linux().without_start();
        let output = ElfBackend.compile(&chunks, &target, None, false).expect("object");
        let object = object::File::parse(output.bytes.as_slice()).expect("valid object");
        let scope = |name: &str| {
            object
                .symbols()
                .find(|symbol| symbol.name() == Ok(name))
                .unwrap_or_else(|| panic!("missing `{name}`"))
                .scope()
        };
        assert_eq!(scope("quazi_add"), object::SymbolScope::Dynamic);
        assert_eq!(scope("__quazi_qo_worker"), object::SymbolScope::Linkage);
    }

    #[test]
    fn coff_export_adapter_defines_stable_and_callback_symbols() {
        let adapter_name = "__quazi_export_adapter_increment_0";
        let mut main = Chunk::new("main");
        main.reg_count = 1;
        let address = main.add_constant(ConstPoolEntry::FnAddr(adapter_name.to_string()));
        main.emit(ri16(Opcode::MovConst, 0, address));
        main.emit(rrr(Opcode::Ret, 0, 0, 0));

        let mut adapter = Chunk::new(adapter_name);
        adapter.reg_count = 1;
        adapter.export = Some(ForeignSymbol {
            symbol: "increment".to_string(),
            signature: AbiSignature {
                params: Vec::new(),
                return_type: AbiType::Void,
                variadic: false,
            },
        });
        adapter.emit(rrr(Opcode::Ret, 0, 0, 0));

        let target = TargetSpec {
            arch: Arch::X86_64,
            os: Os::Windows,
            abi: Abi::Win64,
            emit_start: false,
            no_crash: false,
            libc: false,
        };
        let output = PeBackend
            .compile(&[main, adapter], &target, None, false)
            .expect("COFF output should compile");
        let object = object::File::parse(output.bytes.as_slice()).expect("valid COFF object");

        for expected in ["increment", adapter_name] {
            let symbol = object
                .symbols()
                .find(|symbol| symbol.name() == Ok(expected))
                .unwrap_or_else(|| panic!("missing symbol `{expected}`"));
            assert!(
                !symbol.is_undefined(),
                "symbol `{expected}` must be defined"
            );
        }
    }

    #[test]
    fn linux_primitive_formatting_does_not_import_sprintf() {
        let mut main = Chunk::new("main");
        main.reg_count = 2;
        let value = main.add_constant(ConstPoolEntry::Float(1.5));
        main.emit(ri16(Opcode::MovConst, 0, value));
        main.emit(rrr(Opcode::PrimToStr, 1, 0, 1));
        main.emit(rrr(Opcode::Ret, 1, 0, 0));
        let target = TargetSpec {
            arch: Arch::X86_64,
            os: Os::Linux,
            abi: Abi::SysV,
            emit_start: false,
            no_crash: false,
            libc: false,
        };
        let output = ElfBackend
            .compile(&[main], &target, None, false)
            .expect("ELF output should compile");
        let object = object::File::parse(output.bytes.as_slice()).expect("valid ELF object");
        assert!(
            object
                .symbols()
                .all(|symbol| symbol.name() != Ok("sprintf"))
        );
    }

    #[test]
    fn freestanding_target_emits_elf_object_without_os_start() {
        let target = TargetSpec::x86_64_none();
        assert!(!target.emit_start);
        assert!(target.no_crash);
        assert_eq!(target.triple(), "x86_64-none");
        let output = ElfBackend
            .compile(&[returning_main()], &target, None, false)
            .expect("freestanding ELF output should compile");
        let object = object::File::parse(output.bytes.as_slice()).expect("valid ELF object");
        assert_eq!(object.format(), object::BinaryFormat::Elf);
        assert!(!object.symbols().any(|symbol| symbol.name() == Ok("_start")));
        assert!(object.symbols().any(|symbol| symbol.name() == Ok("main")));
        assert!(!object.symbols().any(|symbol| symbol.name() == Ok("malloc")));
    }

    #[test]
    fn linux_objects_embed_requested_allocator_runtime() {
        let mut main = Chunk::new("main");
        main.reg_count = 1;
        main.emit(ri16(Opcode::MovI, 0, 32));
        main.emit(ri16(Opcode::Intrinsic, 0, 3));
        main.emit(rrr(Opcode::Ret, 0, 0, 0));
        let target = TargetSpec {
            arch: Arch::X86_64,
            os: Os::Linux,
            abi: Abi::SysV,
            emit_start: false,
            no_crash: false,
            libc: false,
        };
        let output = ElfBackend
            .compile(&[main], &target, None, false)
            .expect("ELF output should compile");
        let object = object::File::parse(output.bytes.as_slice()).expect("valid ELF object");
        let malloc = object
            .symbols()
            .find(|symbol| symbol.name() == Ok("malloc"))
            .expect("malloc symbol");
        assert!(!malloc.is_undefined());
    }
}
