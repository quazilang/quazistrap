// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use super::instruction::Instruction;
use super::instruction::{ri16, rrr};
use super::opcode::Opcode;
use super::vtable::VtableLayout;
use crate::abi::{ForeignGlobal, ForeignSymbol};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QziModuleKind {
    Executable,
    Library,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QziMetadata {
    pub name: String,
    pub version: Option<String>,
    pub kind: QziModuleKind,
    pub main_takes_args: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QziCallRelocation {
    pub chunk_index: u32,
    pub instruction_index: u32,
    pub symbol: String,
}

/// Content binding for an ownership-artifact envelope. Each digest is domain
/// separated so a section cannot be substituted for another one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QziContentBinding {
    pub metadata: [u8; 32],
    pub interface: [u8; 32],
    pub relocations: [u8; 32],
    pub bytecode: [u8; 32],
}

/// Ownership-artifact state carried by a QZI module. The current compiler
/// emits `Certified` (schema 3; schema 2 still decodes); `Unverified`
/// (schema 1) modules still decode
/// but carry no effects, so consumers must treat them as opaque.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QziOwnershipArtifact {
    /// QZI v2-v9 predate ownership artifacts entirely.
    LegacyAbsent,
    /// QZI v10 and later carry a canonical, content-bound envelope without a proof.
    Unverified {
        schema_version: u16,
        binding: QziContentBinding,
    },
    /// Ownership schema 2/3 (QZI format 17+): the envelope plus one effect
    /// record per function body. Decoding recomputes every record from the
    /// retained bytecode and accepts the artifact only when the record
    /// covers it (`QziOwnershipRecord::covers`).
    Certified {
        binding: QziContentBinding,
        records: Vec<QziOwnershipRecord>,
    },
}

/// Verified parameter effects of one function body, as computed by
/// `bytecode::effects` and closed over the module's direct calls. Slot sets
/// are bit sets over parameter register slots (slots past 63 share bit 63).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QziOwnershipRecord {
    pub param_count: u16,
    pub reads: u64,
    pub writes_through: u64,
    pub returned: u64,
    pub stored: u64,
    /// Slots that reach code the analysis cannot see (indirect, foreign,
    /// intrinsic, or unresolved calls). Empty means the record is complete.
    pub unknown: u64,
    /// Subset of `stored`: slots whose value or an address computed from it
    /// is stored (not only values loaded through it). Schema 3, D-037 item 5.
    pub stored_direct: u64,
    /// Subset of `returned`: slots the result derives from directly.
    pub returned_direct: u64,
}

impl QziOwnershipRecord {
    const SET_COUNT: usize = 7;
    /// Sets written by schema 2 (no direct subsets).
    const LEGACY_SET_COUNT: usize = 5;

    pub fn is_complete(&self) -> bool {
        self.unknown == 0
    }

    /// A record for a body whose effects were not verified: every slot may
    /// reach unknown code.
    pub fn unverified(param_count: usize) -> Self {
        Self {
            param_count: u16::try_from(param_count).unwrap_or(u16::MAX),
            reads: u64::MAX,
            writes_through: u64::MAX,
            returned: u64::MAX,
            stored: u64::MAX,
            unknown: u64::MAX,
            stored_direct: u64::MAX,
            returned_direct: u64::MAX,
        }
    }

    /// Whether this (decoded) record covers the recomputed one: the legacy
    /// sets match exactly and the direct subsets claim at least what the
    /// bytecode shows. Schema 2 records carry no direct subsets and decode
    /// with the conservative `direct = full`.
    fn covers(&self, recomputed: &Self) -> bool {
        self.sets()[..Self::LEGACY_SET_COUNT] == recomputed.sets()[..Self::LEGACY_SET_COUNT]
            && self.param_count == recomputed.param_count
            && recomputed.stored_direct & !self.stored_direct == 0
            && recomputed.returned_direct & !self.returned_direct == 0
            && self.stored_direct & !self.stored == 0
            && self.returned_direct & !self.returned == 0
    }

    /// The slot sets in their canonical encoding order.
    fn sets(&self) -> [u64; Self::SET_COUNT] {
        [
            self.reads,
            self.writes_through,
            self.returned,
            self.stored,
            self.unknown,
            self.stored_direct,
            self.returned_direct,
        ]
    }
}

/// Ownership records of dependency callables by callable name. Bodies sharing
/// a name (target-specific copies, or the same name provided by several
/// dependencies) are combined conservatively. A body without a verified record
/// contributes an unverified record, so every callable of that name stays
/// unmodeled rather than inheriting another provider's record.
pub type CertifiedEffects = std::collections::BTreeMap<String, QziOwnershipRecord>;

pub fn certified_effects(module: &QziModule) -> CertifiedEffects {
    let records = match &module.ownership {
        QziOwnershipArtifact::Certified { records, .. }
            if records.len() == module.chunks.len() =>
        {
            Some(records)
        }
        _ => None,
    };
    let mut effects = CertifiedEffects::new();
    for (index, chunk) in module.chunks.iter().enumerate() {
        let record = match records {
            Some(records) => records[index].clone(),
            None => QziOwnershipRecord::unverified(chunk.param_count),
        };
        merge_certified_effect(&mut effects, chunk.name.clone(), record);
    }
    effects
}

/// Add `record` under `name`, combining it with a record already there (a
/// body of the same name from another target or dependency) so the result
/// covers both. Bodies with different parameter slot counts give their bits
/// different meanings, so their combination is unverified.
pub fn merge_certified_effect(
    effects: &mut CertifiedEffects,
    name: String,
    record: QziOwnershipRecord,
) {
    effects
        .entry(name)
        .and_modify(|known| {
            if known.param_count != record.param_count {
                let param_count = known.param_count.max(record.param_count);
                *known = QziOwnershipRecord::unverified(param_count.into());
                return;
            }
            known.reads |= record.reads;
            known.writes_through |= record.writes_through;
            known.returned |= record.returned;
            known.stored |= record.stored;
            known.unknown |= record.unknown;
            known.stored_direct |= record.stored_direct;
            known.returned_direct |= record.returned_direct;
        })
        .or_insert(record);
}

/// Compute the ownership record of every chunk. A call site resolves through
/// its relocation symbol to every body of that name (target-specific bodies
/// are combined conservatively); a symbol with no body is an unknown target.
pub fn ownership_records(
    chunks: &[Chunk],
    relocations: &[QziCallRelocation],
) -> Vec<QziOwnershipRecord> {
    use crate::bytecode::effects::{chunk_effects, compose};
    let mut grouped: std::collections::HashMap<&str, Vec<usize>> = std::collections::HashMap::new();
    for (index, chunk) in chunks.iter().enumerate() {
        grouped.entry(chunk.name.as_str()).or_default().push(index);
    }
    // Call sites share one body list per symbol instead of copying it.
    let bodies: std::collections::HashMap<&str, std::rc::Rc<[usize]>> = grouped
        .into_iter()
        .map(|(name, indices)| (name, std::rc::Rc::from(indices)))
        .collect();
    let symbols: std::collections::HashMap<(usize, usize), &str> = relocations
        .iter()
        .map(|relocation| {
            (
                (
                    relocation.chunk_index as usize,
                    relocation.instruction_index as usize,
                ),
                relocation.symbol.as_str(),
            )
        })
        .collect();
    let mut effects: Vec<_> = chunks.iter().map(chunk_effects).collect();
    compose(&mut effects, |caller, call| {
        match symbols.get(&(caller, call.instruction)) {
            Some(symbol) => bodies.get(symbol).cloned(),
            None => (usize::from(call.function) < chunks.len())
                .then(|| std::rc::Rc::from([usize::from(call.function)])),
        }
    });
    chunks
        .iter()
        .zip(effects)
        .map(|(chunk, effects)| QziOwnershipRecord {
            param_count: u16::try_from(chunk.param_count).unwrap_or(u16::MAX),
            reads: effects.reads,
            writes_through: effects.writes_through,
            returned: effects.returned,
            stored: effects.stored,
            unknown: effects.unknown,
            stored_direct: effects.stored_direct,
            returned_direct: effects.returned_direct,
        })
        .collect()
}

impl Default for QziOwnershipArtifact {
    fn default() -> Self {
        Self::Unverified {
            schema_version: QZI_OWNERSHIP_SCHEMA_VERSION,
            binding: QziContentBinding {
                metadata: [0; 32],
                interface: [0; 32],
                relocations: [0; 32],
                bytecode: [0; 32],
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct QziModule {
    /// Original storage/formatting ABI generation. Namespace transforms must retain it.
    pub ownership_abi_version: u8,
    pub metadata: QziMetadata,
    /// Quazi declarations exposed to source consumers. Sectioned QZI keeps this as
    /// UTF-8 so newer compilers can reject unsupported syntax explicitly.
    pub interface: String,
    pub call_relocations: Vec<QziCallRelocation>,
    pub ownership: QziOwnershipArtifact,
    pub chunks: Vec<Chunk>,
}

impl QziModule {
    pub fn from_chunks(chunks: Vec<Chunk>) -> Self {
        let kind = if chunks.iter().any(|chunk| chunk.name == "main") {
            QziModuleKind::Executable
        } else {
            QziModuleKind::Library
        };
        Self {
            metadata: QziMetadata {
                name: String::new(),
                version: None,
                kind,
                main_takes_args: false,
            },
            interface: String::new(),
            call_relocations: infer_call_relocations(&chunks).unwrap_or_default(),
            ownership_abi_version: QZI_MODULE_VERSION,
            ownership: QziOwnershipArtifact::default(),
            chunks,
        }
    }

    /// Old contracts must prove independence from the v12 slot-reference
    /// receiver ABI and the v11 owned-value ABI. This is compatibility metadata,
    /// not an ownership certificate; current envelopes remain unverified.
    pub fn validate_current_ownership_abi(&self) -> Result<(), String> {
        if !(2..=QZI_MODULE_VERSION).contains(&self.ownership_abi_version) {
            return Err(
                "unsupported QZI ownership ABI generation; rebuild this artifact from source"
                    .to_string(),
            );
        }
        if self.ownership_abi_version >= 12 {
            if self.metadata.kind == QziModuleKind::Library && !self.interface.is_empty() {
                crate::bytecode::interface::check_fixed_array_reference_abi(&self.interface)?;
            }
            return Ok(());
        }
        // Legacy bytecode contains no typed call-site receiver ABI facts. Only
        // retained scalar interfaces and closed direct calls establish that it
        // cannot mix a raw receiver handle with a new slot reference. Shared
        // string views retain their historical representation.
        let symbols = self
            .chunks
            .iter()
            .map(|chunk| chunk.name.as_str())
            .collect::<std::collections::HashSet<_>>();
        let opaque_calls = self
            .call_relocations
            .iter()
            .any(|relocation| !symbols.contains(relocation.symbol.as_str()))
            || self.chunks.iter().any(|chunk| {
                chunk.code.iter().any(|instruction| {
                    instruction.opcode() == Some(Opcode::CallReg)
                }) || chunk.constants.iter().any(|constant| {
                    matches!(constant, ConstPoolEntry::FnAddr(name) if !symbols.contains(name.as_str()))
                })
            });
        // Parameterized libraries need retained callable declarations even if
        // an interface section exists: an empty bundle is still unavailable.
        let requires_callable_interface = self.metadata.kind == QziModuleKind::Library
            && self.chunks.iter().any(|chunk| chunk.param_count != 0);
        let ambiguous_interface = if self.interface.is_empty() {
            requires_callable_interface
        } else {
            legacy_interface_has_ambiguous_ownership(&self.interface, requires_callable_interface)?
        };
        if opaque_calls || ambiguous_interface {
            return Err(format!(
                "QZI ownership ABI v{} cannot establish compatibility with v12 slot-reference receivers; rebuild this artifact from source with the current compiler",
                self.ownership_abi_version
            ));
        }
        if self.ownership_abi_version >= 11 {
            return Ok(());
        }
        let changed_symbol = |name: &str| {
            name.split('.').any(|part| {
                part == "free"
                    || part.starts_with("free<")
                    || part == "to_string"
                    || part.starts_with("to_string<")
            })
        };
        let incompatible_code = self
            .call_relocations
            .iter()
            .any(|relocation| changed_symbol(&relocation.symbol))
            || self.chunks.iter().any(|chunk| {
                changed_symbol(&chunk.name)
                    || chunk.constants.iter().any(|constant| match constant {
                        ConstPoolEntry::FnAddr(name) => changed_symbol(name),
                        _ => false,
                    })
                    || chunk
                        .code
                        .iter()
                        .any(|instruction| match instruction.opcode() {
                            Some(
                                Opcode::New
                                | Opcode::NewObj
                                | Opcode::StrConcat
                                | Opcode::CallReg
                                | Opcode::Move
                                | Opcode::Drop
                                | Opcode::Dup,
                            ) => true,
                            Some(Opcode::Intrinsic) => {
                                matches!(instruction.ri16().1, 3 | 4 | 5 | 14 | 15 | 16 | 24)
                            }
                            _ => false,
                        })
            });
        if incompatible_code {
            return Err(format!(
                "QZI ownership ABI v{} is incompatible with v11 owned formatting and receiver-storage cleanup; rebuild this artifact from source with the current compiler",
                self.ownership_abi_version
            ));
        }
        Ok(())
    }

    pub fn qualify_library_root_symbols(&mut self) {
        if self.metadata.kind != QziModuleKind::Library || self.metadata.name.is_empty() {
            return;
        }
        let mut renamed = std::collections::HashMap::new();
        for chunk in &mut self.chunks {
            if !chunk.name.contains('.') {
                let old = chunk.name.clone();
                chunk.name = format!("{}.{}", self.metadata.name, old);
                renamed.insert(old, chunk.name.clone());
            }
        }
        for chunk in &mut self.chunks {
            for constant in &mut chunk.constants {
                match constant {
                    ConstPoolEntry::FnAddr(name) => {
                        if let Some(replacement) = renamed.get(name) {
                            *name = replacement.clone();
                        }
                    }
                    ConstPoolEntry::Vtable(layout) => {
                        // Root qualification renames functions, not source type
                        // identities. Only actual implementation symbols follow it.
                        for method in &mut layout.methods {
                            if let Some(replacement) = renamed.get(method) {
                                *method = replacement.clone();
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        self.call_relocations = infer_call_relocations(&self.chunks).unwrap_or_default();
    }

    pub fn alias_library_namespace(&mut self, alias: &str) {
        let original = self.metadata.name.clone();
        if self.metadata.kind != QziModuleKind::Library || original.is_empty() || original == alias
        {
            return;
        }
        let rename = |symbol: &str| {
            if symbol == original {
                alias.to_string()
            } else {
                symbol
                    .strip_prefix(&format!("{original}."))
                    .map(|suffix| format!("{alias}.{suffix}"))
                    .unwrap_or_else(|| symbol.to_string())
            }
        };
        self.metadata.name = alias.to_string();
        for chunk in &mut self.chunks {
            chunk.name = rename(&chunk.name);
            for constant in &mut chunk.constants {
                match constant {
                    ConstPoolEntry::FnAddr(symbol) => *symbol = rename(symbol),
                    ConstPoolEntry::Vtable(layout) => {
                        layout.type_name = rename(&layout.type_name);
                        layout.trait_name = rename(&layout.trait_name);
                        for method in &mut layout.methods {
                            *method = rename(method);
                        }
                    }
                    ConstPoolEntry::VtableAddr(ty, tr) => {
                        *ty = rename(ty);
                        *tr = rename(tr);
                    }
                    _ => {}
                }
            }
        }
        for relocation in &mut self.call_relocations {
            relocation.symbol = rename(&relocation.symbol);
        }
        alias_interface_modules(&mut self.interface, &rename);
    }
}

fn alias_interface_modules(interface: &mut String, rename: impl Fn(&str) -> String) {
    if let Ok(mut bundle) = crate::bytecode::interface::parse_qzi_interface(interface) {
        for module in &mut bundle.modules {
            module.name = rename(&module.name);
        }
        if let Ok(encoded) = toml::to_string(&bundle) {
            *interface = encoded;
        }
    }
}

/// Constant pool value — lives alongside bytecode, referenced by MovConst.
#[derive(Debug, Clone, PartialEq)]
pub enum ConstPoolEntry {
    Int(i64),
    Float(f64),
    Str(String),
    /// Exact bytes, stored with a u64 length prefix in native read-only data.
    Bytes(Vec<u8>),
    FnAddr(String),
    /// Address of a vtable for a (type, trait) pair — tag 4.
    VtableAddr(String, String),
    /// Target-neutral ordered implementation symbols, retained in QZI v13.
    Vtable(VtableLayout),
    /// External C symbol plus its target-neutral ABI signature — tag 5.
    ForeignSymbol(ForeignSymbol),
    /// Addressable external C data symbol and its source-level ABI type — tag 7.
    ForeignGlobal(ForeignGlobal),
}

/// A single function's bytecode + its constant pool.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Chunk {
    pub code: Vec<Instruction>,
    pub constants: Vec<ConstPoolEntry>,
    pub name: String,
    pub param_count: usize,
    pub reg_count: u8,
    pub intrinsic: bool,
    pub variadic: bool,
    /// True when this is an @api function wrapping a C variadic (ends with bare `...`).
    /// Portable call-site metadata records the promoted actual argument types.
    pub c_variadic: bool,
    /// Emit this package function under its source-level name in native objects.
    /// This bit is stored in QZI so incremental and library builds preserve it.
    pub native_unmangled: bool,
    /// C-facing entry point metadata for a synthetic export adapter chunk.
    pub export: Option<ForeignSymbol>,
    /// Set when a caller attempted to allocate an unencodable constant index.
    /// Validation turns this into a compile error before bytes are emitted.
    constant_pool_overflowed: bool,
    /// Symbolic operands exist during lowering and are bound before optimization.
    pending_calls: Vec<(usize, String)>,
    /// Register blocks `(base, count)` holding one multi-slot value (a fixed
    /// array, a fat `str`): register allocation must keep them contiguous.
    /// Compile-time only; not serialized.
    pub reserved_blocks: Vec<(u8, u8)>,
    /// Cleanup-pad bookkeeping while a function body is compiled (D-041);
    /// `None` outside it. Compile-time only; not serialized.
    pub pad_tracking: Option<PadTracking>,
}

/// While a body is compiled, every Quazi call is preceded by a `SetPad`
/// placeholder naming the cleanup state active at that call; the compiler
/// emits the pads and patches the placeholders at the end of the body.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PadTracking {
    /// The cleanup state (an index into the compiler's pad states) that
    /// calls emitted now must name; `None` when nothing needs cleanup.
    pub current: Option<usize>,
    /// `(SetPad index, state)` for every placeholder emitted.
    pub sites: Vec<(usize, Option<usize>)>,
}

impl Chunk {
    /// Grow `reg_count` over every reserved multi-slot block: a block whose
    /// tail registers are never named still owns them, so the frame (and a
    /// QZI consumer validating the block) must include them.
    pub fn include_reserved_blocks(&mut self) {
        for &(base, count) in &self.reserved_blocks {
            let end = (u16::from(base) + u16::from(count)).min(u16::from(u8::MAX)) as u8;
            self.reg_count = self.reg_count.max(end);
        }
    }

    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Default::default()
        }
    }

    pub fn with_params(name: impl Into<String>, param_count: usize) -> Self {
        Self {
            name: name.into(),
            param_count,
            ..Default::default()
        }
    }

    pub fn emit(&mut self, instr: Instruction) -> usize {
        if let Some(tracking) = self.pad_tracking.as_mut()
            && (instr.opcode == Opcode::CallIdx as u8 || instr.opcode == Opcode::CallReg as u8)
        {
            tracking.sites.push((self.code.len(), tracking.current));
            self.code.push(super::instruction::ri16(Opcode::SetPad, 0, NO_PAD));
        }
        let idx = self.code.len();
        self.code.push(instr);
        idx
    }

    pub fn emit_rrr(&mut self, op: Opcode, dst: u8, src1: u8, src2: u8) -> usize {
        self.emit(rrr(op, dst, src1, src2))
    }

    pub fn emit_ri16(&mut self, op: Opcode, dst: u8, imm: u16) -> usize {
        self.emit(ri16(op, dst, imm))
    }

    pub(super) fn emit_named_call(&mut self, target: &str, dst: u8, flags: u8) {
        let mut instruction = ri16(Opcode::CallIdx, dst, 0);
        instruction.flags = flags;
        let site = self.emit(instruction);
        self.pending_calls.push((site, target.to_owned()));
    }

    pub(super) fn bind_named_calls(
        &mut self,
        function_indices: &std::collections::HashMap<String, u16>,
    ) -> Result<(), String> {
        for (site, target) in &self.pending_calls {
            let index = function_indices.get(target).ok_or_else(|| {
                format!("function `{}` calls unknown symbol `{target}`", self.name)
            })?;
            let instruction = self
                .code
                .get_mut(*site)
                .filter(|instruction| instruction.opcode() == Some(Opcode::CallIdx))
                .ok_or_else(|| format!("invalid symbolic call site in `{}`", self.name))?;
            let [lo, hi] = index.to_le_bytes();
            instruction.ops[1] = lo;
            instruction.ops[2] = hi;
        }
        self.pending_calls.clear();
        Ok(())
    }

    pub fn add_constant(&mut self, val: ConstPoolEntry) -> u16 {
        if self.constants.len() >= u16::MAX as usize {
            self.constant_pool_overflowed = true;
            return 0;
        }
        let idx = self.constants.len() as u16;
        self.constants.push(val);
        idx
    }

    /// Patch a jump target after emitting the jump.
    pub fn patch_jump(&mut self, instr_idx: usize, target: u16) {
        let [lo, hi] = target.to_le_bytes();
        self.code[instr_idx].ops[1] = lo;
        self.code[instr_idx].ops[2] = hi;
    }

    pub fn len(&self) -> usize {
        self.code.len()
    }

    pub fn is_empty(&self) -> bool {
        self.code.is_empty()
    }

    /// Serialise to flat byte stream: 6 bytes per instruction.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.code.iter().flat_map(|i| i.to_bytes()).collect()
    }

    fn serialize(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        let name_bytes = self.name.as_bytes();
        buf.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        buf.extend_from_slice(name_bytes);
        buf.extend_from_slice(&(self.param_count as u16).to_le_bytes());
        buf.push(self.reg_count);
        let mut flags = 0u8;
        if self.intrinsic {
            flags |= 1;
        }
        if self.variadic {
            flags |= 2;
        }
        if self.c_variadic {
            flags |= 4;
        }
        if self.export.is_some() {
            flags |= 8;
        }
        if self.native_unmangled {
            flags |= 16;
        }
        if !self.reserved_blocks.is_empty() {
            flags |= 32;
        }
        buf.push(flags);
        if let Some(export) = &self.export {
            export.encode(&mut buf);
        }
        if !self.reserved_blocks.is_empty() {
            // Multi-slot value blocks: register allocation of a consumer
            // that re-optimizes this body must keep them contiguous.
            buf.extend_from_slice(&(self.reserved_blocks.len() as u16).to_le_bytes());
            for &(base, count) in &self.reserved_blocks {
                buf.push(base);
                buf.push(count);
            }
        }
        buf.extend_from_slice(&(self.constants.len() as u16).to_le_bytes());
        for c in &self.constants {
            match c {
                ConstPoolEntry::Int(v) => {
                    buf.push(0);
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                ConstPoolEntry::Float(v) => {
                    buf.push(1);
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                ConstPoolEntry::Str(s) => {
                    buf.push(2);
                    let sb = s.as_bytes();
                    buf.extend_from_slice(&(sb.len() as u16).to_le_bytes());
                    buf.extend_from_slice(sb);
                }
                ConstPoolEntry::Bytes(bytes) => {
                    buf.push(6);
                    buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                    buf.extend_from_slice(bytes);
                }
                ConstPoolEntry::FnAddr(name) => {
                    buf.push(3);
                    let nb = name.as_bytes();
                    buf.extend_from_slice(&(nb.len() as u16).to_le_bytes());
                    buf.extend_from_slice(nb);
                }
                ConstPoolEntry::VtableAddr(type_name, trait_name) => {
                    buf.push(4);
                    let tn = type_name.as_bytes();
                    buf.extend_from_slice(&(tn.len() as u16).to_le_bytes());
                    buf.extend_from_slice(tn);
                    let tr = trait_name.as_bytes();
                    buf.extend_from_slice(&(tr.len() as u16).to_le_bytes());
                    buf.extend_from_slice(tr);
                }
                ConstPoolEntry::ForeignSymbol(symbol) => {
                    buf.push(5);
                    symbol.encode(&mut buf);
                }
                ConstPoolEntry::Vtable(layout) => {
                    buf.push(8);
                    layout.encode(&mut buf);
                }
                ConstPoolEntry::ForeignGlobal(global) => {
                    buf.push(7);
                    global.encode(&mut buf);
                }
            }
        }
        buf.extend_from_slice(&(self.code.len() as u32).to_le_bytes());
        buf.extend_from_slice(&self.to_bytes());
        buf
    }
}

fn deserialize_qzi_legacy(buf: &[u8], allow_vtable_layouts: bool) -> Result<Vec<Chunk>, String> {
    use super::instruction::Instruction;

    let mut pos = 0;

    if buf.len() < 4 || &buf[0..4] != QZI_MAGIC.as_slice() {
        return Err("invalid QZI magic".to_string());
    }
    pos += 4;

    if buf.len() <= pos {
        return Err("truncated QZI header".to_string());
    }
    let version = buf[pos];
    if version == 1 {
        return Err(
            "QZI version 1 cannot be loaded safely because its writer omitted parameter and register-frame metadata; rebuild the artifact from source"
                .to_string(),
        );
    }
    if !matches!(version, 2..=5) {
        return Err(format!("unsupported QZI version {}", version));
    }
    pos += 1;

    if buf.len() < pos + 4 {
        return Err("truncated QZI chunk count".to_string());
    }
    let chunk_count = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
    pos += 4;

    let min_chunk_bytes = if version >= 3 { 12 } else { 11 };
    if chunk_count > buf.len().saturating_sub(pos) / min_chunk_bytes {
        return Err("QZI chunk count exceeds remaining file size".to_string());
    }
    let mut chunks = Vec::new();
    chunks
        .try_reserve_exact(chunk_count)
        .map_err(|_| "QZI chunk count is too large".to_string())?;
    for _ in 0..chunk_count {
        if buf.len() < pos + 2 {
            return Err("truncated chunk name length".to_string());
        }
        let name_len = u16::from_le_bytes(buf[pos..pos + 2].try_into().unwrap()) as usize;
        pos += 2;

        if buf.len() < pos + name_len {
            return Err("truncated chunk name".to_string());
        }
        let name = String::from_utf8(buf[pos..pos + name_len].to_vec())
            .map_err(|_| "invalid UTF-8 in chunk name".to_string())?;
        pos += name_len;

        let mut has_blocks = false;
        let (param_count, reg_count, intrinsic, variadic, c_variadic, has_export, native_unmangled) =
            if version >= 2 {
                // v2 writes only param_count + reg_count; the chunk flags byte
                // (intrinsic/variadic/export marks) was introduced with v3, so
                // v2 artifacts default to no flags.
                let header_len = if version >= 3 { 4 } else { 3 };
                if buf.len() < pos + header_len {
                    return Err("truncated chunk params/regs/flags".to_string());
                }
                let pc = u16::from_le_bytes(buf[pos..pos + 2].try_into().unwrap()) as usize;
                if pc > u8::MAX as usize {
                    return Err(format!("QZI chunk parameter count {pc} exceeds 255"));
                }
                let rc = buf[pos + 2];
                let flags = if version >= 3 { buf[pos + 3] } else { 0 };
                pos += header_len;
                has_blocks = (flags & 32) != 0;
                (
                    pc,
                    rc,
                    (flags & 1) != 0,
                    (flags & 2) != 0,
                    (flags & 4) != 0,
                    (flags & 8) != 0,
                    (flags & 16) != 0,
                )
            } else {
                (0, 0, false, false, false, false, false)
            };

        let export = if version >= 3 && has_export {
            Some(ForeignSymbol::decode(buf, &mut pos)?)
        } else {
            None
        };
        let reserved_blocks = if has_blocks {
            if pos + 2 > buf.len() {
                return Err("truncated chunk register blocks".to_string());
            }
            let count = u16::from_le_bytes([buf[pos], buf[pos + 1]]) as usize;
            pos += 2;
            if pos + count * 2 > buf.len() {
                return Err("truncated chunk register blocks".to_string());
            }
            let blocks = (0..count)
                .map(|index| (buf[pos + index * 2], buf[pos + index * 2 + 1]))
                .collect::<Vec<_>>();
            pos += count * 2;
            // A block holds one multi-slot value inside the body's registers.
            if blocks
                .iter()
                .any(|&(base, slots)| slots < 2 || usize::from(base) + usize::from(slots) > usize::from(reg_count))
            {
                return Err(format!("chunk `{name}` has a register block outside its registers"));
            }
            blocks
        } else {
            Vec::new()
        };

        if buf.len() < pos + 2 {
            return Err("truncated chunk const count".to_string());
        }
        let const_count = u16::from_le_bytes(buf[pos..pos + 2].try_into().unwrap()) as usize;
        pos += 2;

        if const_count > buf.len().saturating_sub(pos) {
            return Err("QZI constant count exceeds remaining file size".to_string());
        }
        let mut constants = Vec::new();
        constants
            .try_reserve_exact(const_count)
            .map_err(|_| "QZI constant count is too large".to_string())?;
        for _ in 0..const_count {
            if buf.len() <= pos {
                return Err("truncated const tag".to_string());
            }
            let tag = buf[pos];
            pos += 1;
            match tag {
                0 => {
                    if buf.len() < pos + 8 {
                        return Err("truncated const int".to_string());
                    }
                    let v = i64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap());
                    pos += 8;
                    constants.push(ConstPoolEntry::Int(v));
                }
                1 => {
                    if buf.len() < pos + 8 {
                        return Err("truncated const float".to_string());
                    }
                    let v = f64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap());
                    pos += 8;
                    constants.push(ConstPoolEntry::Float(v));
                }
                2 => {
                    if buf.len() < pos + 2 {
                        return Err("truncated const str length".to_string());
                    }
                    let str_len =
                        u16::from_le_bytes(buf[pos..pos + 2].try_into().unwrap()) as usize;
                    pos += 2;
                    if buf.len() < pos + str_len {
                        return Err("truncated const str data".to_string());
                    }
                    let s = String::from_utf8(buf[pos..pos + str_len].to_vec())
                        .map_err(|_| "invalid UTF-8 in const str".to_string())?;
                    pos += str_len;
                    constants.push(ConstPoolEntry::Str(s));
                }
                3 => {
                    if buf.len() < pos + 2 {
                        return Err("truncated const fnaddr length".to_string());
                    }
                    let name_len =
                        u16::from_le_bytes(buf[pos..pos + 2].try_into().unwrap()) as usize;
                    pos += 2;
                    if buf.len() < pos + name_len {
                        return Err("truncated const fnaddr data".to_string());
                    }
                    let name = String::from_utf8(buf[pos..pos + name_len].to_vec())
                        .map_err(|_| "invalid UTF-8 in const fnaddr".to_string())?;
                    pos += name_len;
                    constants.push(ConstPoolEntry::FnAddr(name));
                }
                4 => {
                    if buf.len() < pos + 2 {
                        return Err("truncated const vtableaddr type length".to_string());
                    }
                    let tn_len = u16::from_le_bytes(buf[pos..pos + 2].try_into().unwrap()) as usize;
                    pos += 2;
                    if buf.len() < pos + tn_len {
                        return Err("truncated const vtableaddr type data".to_string());
                    }
                    let type_name = String::from_utf8(buf[pos..pos + tn_len].to_vec())
                        .map_err(|_| "invalid UTF-8 in const vtableaddr type".to_string())?;
                    pos += tn_len;
                    if buf.len() < pos + 2 {
                        return Err("truncated const vtableaddr trait length".to_string());
                    }
                    let tr_len = u16::from_le_bytes(buf[pos..pos + 2].try_into().unwrap()) as usize;
                    pos += 2;
                    if buf.len() < pos + tr_len {
                        return Err("truncated const vtableaddr trait data".to_string());
                    }
                    let trait_name = String::from_utf8(buf[pos..pos + tr_len].to_vec())
                        .map_err(|_| "invalid UTF-8 in const vtableaddr trait".to_string())?;
                    pos += tr_len;
                    constants.push(ConstPoolEntry::VtableAddr(type_name, trait_name));
                }
                5 if version >= 3 => {
                    constants.push(ConstPoolEntry::ForeignSymbol(ForeignSymbol::decode(
                        buf, &mut pos,
                    )?));
                }
                6 if version >= 4 => {
                    if buf.len() < pos + 4 {
                        return Err("truncated const bytes length".to_string());
                    }
                    let bytes_len =
                        u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
                    pos += 4;
                    if buf.len() < pos + bytes_len {
                        return Err("truncated const bytes data".to_string());
                    }
                    constants.push(ConstPoolEntry::Bytes(buf[pos..pos + bytes_len].to_vec()));
                    pos += bytes_len;
                }
                7 if version >= 5 => {
                    constants.push(ConstPoolEntry::ForeignGlobal(ForeignGlobal::decode(
                        buf, &mut pos,
                    )?));
                }
                8 if allow_vtable_layouts => {
                    constants.push(ConstPoolEntry::Vtable(VtableLayout::decode(buf, &mut pos)?));
                }
                _ => return Err(format!("unknown const tag {}", tag)),
            }
        }

        if buf.len() < pos + 4 {
            return Err("truncated instr count".to_string());
        }
        let instr_count = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;

        let instr_bytes = instr_count
            .checked_mul(Instruction::SIZE)
            .ok_or_else(|| "QZI instruction byte count overflow".to_string())?;
        if buf.len() < pos + instr_bytes {
            return Err("truncated instructions".to_string());
        }
        let mut code = Vec::new();
        code.try_reserve_exact(instr_count)
            .map_err(|_| "QZI instruction count is too large".to_string())?;
        for _ in 0..instr_count {
            let mut arr = [0u8; 6];
            arr.copy_from_slice(&buf[pos..pos + 6]);
            let instruction = Instruction::from_bytes(arr);
            if instruction.opcode().is_none() {
                return Err(format!("unknown QZI opcode 0x{:02x}", instruction.opcode));
            }
            code.push(instruction);
            pos += 6;
        }

        chunks.push(Chunk {
            name,
            param_count,
            reg_count,
            intrinsic,
            variadic,
            c_variadic,
            native_unmangled,
            export,
            constants,
            code,
            constant_pool_overflowed: false,
            pending_calls: Vec::new(),
            pad_tracking: None,
            reserved_blocks,
        });
    }

    if pos != buf.len() {
        return Err(format!("QZI has {} trailing byte(s)", buf.len() - pos));
    }
    validate_qzi_chunks(&chunks)?;
    Ok(chunks)
}

pub(crate) fn validate_qzi_chunks(chunks: &[Chunk]) -> Result<(), String> {
    use super::opcode::Opcode;

    for (chunk_index, chunk) in chunks.iter().enumerate() {
        if !chunk.pending_calls.is_empty() {
            return Err(format!("function `{}` has unbound symbolic calls", chunk.name));
        }
        if chunk.constant_pool_overflowed {
            return Err(format!(
                "chunk `{}` exceeded the QZI constant-pool limit",
                chunk.name
            ));
        }
        if chunk.param_count > u8::MAX as usize {
            return Err(format!("chunk `{}` has too many parameters", chunk.name));
        }
        if chunk.param_count > chunk.reg_count as usize {
            return Err(format!(
                "chunk `{}` has fewer register slots than parameters",
                chunk.name
            ));
        }
        for (instruction_index, instruction) in chunk.code.iter().enumerate() {
            let opcode = instruction
                .opcode()
                .ok_or_else(|| format!("unknown opcode in chunk `{}`", chunk.name))?;
            let fail = |message: &str| {
                Err(format!(
                    "invalid QZI chunk `{}` instruction {}: {}",
                    chunk.name, instruction_index, message
                ))
            };
            if opcode == Opcode::Pow
                && !super::instruction::valid_float_power_flags(instruction.flags)
            {
                return fail(
                    "Power requires typed floating operand flags; rebuild this artifact from source with the current compiler",
                );
            }
            if opcode == Opcode::Lea
                && instruction.flags != 0
                && instruction.ops[1]
                    .checked_add(instruction.flags - 1)
                    .is_none()
            {
                return fail("contiguous register block wraps past r255");
            }
            if opcode == Opcode::ContiguousElementAddr && instruction.flags == 0 {
                return fail("checked contiguous-element address has a zero slot stride");
            }
            for register in crate::bytecode::regalloc::instruction_registers(instruction) {
                // A zero-register void function still carries `Ret r0` by the
                // historical QZI convention. The backend reserves that return slot.
                let legacy_void_return =
                    chunk.reg_count == 0 && opcode == Opcode::Ret && register == 0;
                if !legacy_void_return && register as usize >= chunk.reg_count as usize {
                    return fail(&format!(
                        "register r{register} is outside the declared frame ({} slots) in {:?}",
                        chunk.reg_count,
                        instruction.opcode()
                    ));
                }
            }
            if matches!(
                opcode,
                Opcode::Jmp
                    | Opcode::Je
                    | Opcode::Jne
                    | Opcode::Jg
                    | Opcode::Jge
                    | Opcode::Jl
                    | Opcode::Jle
                    | Opcode::Ja
                    | Opcode::Jb
                    | Opcode::Jz
                    | Opcode::Jnz
            ) && instruction.ri16().1 as usize > chunk.code.len()
            {
                return fail("jump target is outside the chunk");
            }
            if opcode == Opcode::SetPad {
                let target = instruction.ri16().1;
                if target != NO_PAD
                    && chunk.code.get(target as usize).and_then(Instruction::opcode) != Some(Opcode::PadBegin)
                {
                    return fail("cleanup pad target is not a PadBegin");
                }
            }
            if matches!(opcode, Opcode::MovConst | Opcode::Syscall | Opcode::CallExt)
                && instruction.ri16().1 as usize >= chunk.constants.len()
            {
                return fail("constant-pool index is out of bounds");
            }
            if opcode == Opcode::CallExt {
                let constant = &chunk.constants[instruction.ri16().1 as usize];
                if !matches!(
                    constant,
                    ConstPoolEntry::Str(_) | ConstPoolEntry::ForeignSymbol(_)
                ) {
                    return fail("external call metadata has the wrong constant-pool kind");
                }
            }
            if opcode == Opcode::Syscall {
                let constant = &chunk.constants[instruction.ri16().1 as usize];
                let valid = match constant {
                    ConstPoolEntry::Str(_) => true,
                    ConstPoolEntry::Int(value) => *value >= 0,
                    _ => false,
                };
                if !valid {
                    return fail("syscall metadata must be a name or non-negative number");
                }
            }
            if opcode == Opcode::CallCReg
                && instruction.call_c_reg_parts().2 as usize >= chunk.constants.len()
            {
                return fail("C callback signature index is out of bounds");
            }
            if opcode == Opcode::CallCReg {
                let constant = &chunk.constants[instruction.call_c_reg_parts().2 as usize];
                if !matches!(constant, ConstPoolEntry::ForeignSymbol(_)) {
                    return fail("C callback signature metadata has the wrong constant-pool kind");
                }
            }
            if opcode == Opcode::CallIdx && instruction.ri16().1 as usize >= chunks.len() {
                return fail("function-table index is out of bounds");
            }
            if matches!(opcode, Opcode::Intrinsic | Opcode::Syscall) {
                let start = instruction.ops[0] as usize;
                let count = instruction.flags as usize;
                if start + count > u8::MAX as usize {
                    return fail("consecutive argument register range overflows QZI slots");
                }
            }
            if opcode == Opcode::Intrinsic {
                let id = instruction.ri16().1;
                if !matches!(id, 0..=70) {
                    return fail("unknown intrinsic id");
                }
            }
        }
        let _ = chunk_index;
    }
    Ok(())
}

pub const QZI_MAGIC: &[u8; 4] = b"\x00QZI";
pub const QZI_MODULE_VERSION: u8 = 14;
const QZI_LEGACY_VERSION: u8 = 5;
const QZI_FIRST_SECTIONED_VERSION: u8 = 6;
/// Schema 1: content-bound envelope only (state 0, unverified).
const QZI_OWNERSHIP_SCHEMA_VERSION: u16 = 1;
/// Schema 2: envelope plus per-body effect records (state 1, certified).
const QZI_OWNERSHIP_CERTIFIED_SCHEMA_VERSION: u16 = 2;
/// Schema 3 (D-037 item 5): records add the direct subsets `stored_direct`
/// and `returned_direct`. Schema 2 certificates still decode, with
/// `direct = full`.
const QZI_OWNERSHIP_DIRECT_SCHEMA_VERSION: u16 = 3;

fn chunks_use_preownership_function_values(chunks: &[Chunk]) -> bool {
    chunks.iter().any(|chunk| {
        chunk.name.starts_with("__quazi_closure_")
            || chunk.name.starts_with("__quazi_fwd_")
            || chunk.constants.iter().any(
                |constant| matches!(constant, ConstPoolEntry::FnAddr(name) if name.starts_with("__quazi_closure_") || name.starts_with("__quazi_fwd_")),
            )
    })
}

fn serialize_qzi_legacy(chunks: &[Chunk]) -> Result<Vec<u8>, String> {
    validate_qzi_chunks(chunks)?;
    if chunks.len() > u32::MAX as usize {
        return Err("too many QZI chunks".to_string());
    }
    for chunk in chunks {
        if chunk.name.len() > u16::MAX as usize {
            return Err(format!("QZI chunk name `{}` is too long", chunk.name));
        }
        if chunk.param_count > u16::MAX as usize {
            return Err(format!(
                "QZI chunk `{}` has too many parameters",
                chunk.name
            ));
        }
        if chunk.constants.len() > u16::MAX as usize {
            return Err(format!("QZI chunk `{}` has too many constants", chunk.name));
        }
        if chunk.code.len() > u32::MAX as usize {
            return Err(format!(
                "QZI chunk `{}` has too many instructions",
                chunk.name
            ));
        }
        for constant in &chunk.constants {
            match constant {
                ConstPoolEntry::Str(value) | ConstPoolEntry::FnAddr(value)
                    if value.len() > u16::MAX as usize =>
                {
                    return Err(format!(
                        "QZI string constant in `{}` is too long",
                        chunk.name
                    ));
                }
                ConstPoolEntry::VtableAddr(type_name, trait_name)
                    if type_name.len() > u16::MAX as usize
                        || trait_name.len() > u16::MAX as usize =>
                {
                    return Err(format!("QZI vtable name in `{}` is too long", chunk.name));
                }
                ConstPoolEntry::Bytes(value) if value.len() > u32::MAX as usize => {
                    return Err(format!(
                        "QZI byte constant in `{}` is too large",
                        chunk.name
                    ));
                }
                ConstPoolEntry::ForeignSymbol(symbol) => validate_foreign_symbol(symbol)?,
                ConstPoolEntry::Vtable(layout) => layout.validate()?,
                ConstPoolEntry::ForeignGlobal(global) => {
                    if global.symbol.len() > u16::MAX as usize {
                        return Err("QZI foreign-global symbol is too long".to_string());
                    }
                    validate_abi_type(&global.ty, 0)?;
                }
                _ => {}
            }
        }
        if let Some(export) = &chunk.export {
            validate_foreign_symbol(export)?;
        }
    }
    let mut buf = Vec::new();
    buf.extend_from_slice(QZI_MAGIC);
    buf.push(QZI_LEGACY_VERSION);
    buf.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    for chunk in chunks {
        buf.extend_from_slice(&chunk.serialize());
    }
    Ok(buf)
}

const QZI_SECTION_METADATA: u8 = 1;
const QZI_SECTION_INTERFACE: u8 = 2;
const QZI_SECTION_CALL_RELOCATIONS: u8 = 3;
const QZI_SECTION_BYTECODE: u8 = 4;
const QZI_SECTION_OWNERSHIP: u8 = 5;
const QZI_SECTION_ENTRY_SIZE: usize = 12;

fn ownership_section_digest(label: &[u8], payload: &[u8]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"quazi.qzi.ownership.binding.v1\0");
    digest.update(
        u16::try_from(label.len())
            .expect("ownership digest label is bounded")
            .to_le_bytes(),
    );
    digest.update(label);
    digest.update(
        u64::try_from(payload.len())
            .expect("QZI payload length fits u64")
            .to_le_bytes(),
    );
    digest.update(payload);
    digest.finalize().into()
}

fn qzi_content_binding(
    metadata: &[u8],
    interface: &[u8],
    relocations: &[u8],
    bytecode: &[u8],
) -> QziContentBinding {
    QziContentBinding {
        metadata: ownership_section_digest(b"metadata", metadata),
        interface: ownership_section_digest(b"interface", interface),
        relocations: ownership_section_digest(b"relocations", relocations),
        bytecode: ownership_section_digest(b"bytecode", bytecode),
    }
}

fn encode_ownership_artifact(
    binding: &QziContentBinding,
    records: &[QziOwnershipRecord],
) -> Result<Vec<u8>, String> {
    let count =
        u32::try_from(records.len()).map_err(|_| "too many QZI ownership records".to_string())?;
    let mut bytes = Vec::with_capacity(2 + 1 + 4 * 32 + 4 + records.len() * 3);
    bytes.extend_from_slice(&QZI_OWNERSHIP_DIRECT_SCHEMA_VERSION.to_le_bytes());
    bytes.push(1);
    for digest in [
        binding.metadata,
        binding.interface,
        binding.relocations,
        binding.bytecode,
    ] {
        bytes.extend_from_slice(&digest);
    }
    bytes.extend_from_slice(&count.to_le_bytes());
    for record in records {
        // A presence byte names the non-empty sets; only those follow, so the
        // common effect-free record takes three bytes.
        let sets = record.sets();
        let present = sets.iter().enumerate().fold(0u8, |mask, (index, set)| {
            mask | (u8::from(*set != 0) << index)
        });
        bytes.extend_from_slice(&record.param_count.to_le_bytes());
        bytes.push(present);
        for set in sets.into_iter().filter(|set| *set != 0) {
            bytes.extend_from_slice(&set.to_le_bytes());
        }
    }
    Ok(bytes)
}

/// Decode the ownership section and check its content binding. Certified
/// records are returned unverified here; `verify_ownership_certificate` checks
/// them once the bytecode is decoded.
fn decode_ownership_artifact(
    bytes: &[u8],
    expected_binding: &QziContentBinding,
) -> Result<QziOwnershipArtifact, String> {
    const ENVELOPE_LEN: usize = 2 + 1 + 4 * 32;
    if bytes.len() < ENVELOPE_LEN {
        return Err("invalid QZI ownership envelope length".to_string());
    }
    let schema_version = u16::from_le_bytes(bytes[..2].try_into().unwrap());
    let expected_state = match schema_version {
        QZI_OWNERSHIP_SCHEMA_VERSION => 0,
        QZI_OWNERSHIP_CERTIFIED_SCHEMA_VERSION | QZI_OWNERSHIP_DIRECT_SCHEMA_VERSION => 1,
        _ => {
            return Err(format!(
                "unsupported QZI ownership schema version {schema_version}"
            ));
        }
    };
    if bytes[2] != expected_state {
        return Err(format!(
            "unsupported QZI ownership envelope state {}",
            bytes[2]
        ));
    }
    let mut pos = 3;
    let mut read_digest = || {
        let digest = bytes[pos..pos + 32].try_into().unwrap();
        pos += 32;
        digest
    };
    let binding = QziContentBinding {
        metadata: read_digest(),
        interface: read_digest(),
        relocations: read_digest(),
        bytecode: read_digest(),
    };
    if &binding != expected_binding {
        return Err(
            "QZI ownership envelope does not match metadata, interface, relocations, or bytecode; rebuild the artifact from source"
                .to_string(),
        );
    }
    if schema_version == QZI_OWNERSHIP_SCHEMA_VERSION {
        if bytes.len() != ENVELOPE_LEN {
            return Err("invalid QZI ownership envelope length".to_string());
        }
        return Ok(QziOwnershipArtifact::Unverified {
            schema_version,
            binding,
        });
    }
    let records_bytes = &bytes[ENVELOPE_LEN..];
    if records_bytes.len() < 4 {
        return Err("truncated QZI ownership certificate".to_string());
    }
    let count = u32::from_le_bytes(records_bytes[..4].try_into().unwrap()) as usize;
    let invalid = || "invalid QZI ownership certificate length".to_string();
    let mut body = &records_bytes[4..];
    // Every record takes at least three bytes; bound the allocation first.
    if count > body.len() / 3 {
        return Err(invalid());
    }
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        let (header, rest) = body.split_at_checked(3).ok_or_else(invalid)?;
        let present = header[2];
        let set_count = if schema_version == QZI_OWNERSHIP_DIRECT_SCHEMA_VERSION {
            QziOwnershipRecord::SET_COUNT
        } else {
            QziOwnershipRecord::LEGACY_SET_COUNT
        };
        if present >> set_count != 0 {
            return Err("invalid QZI ownership record".to_string());
        }
        let mut sets = [0u64; QziOwnershipRecord::SET_COUNT];
        let mut rest = rest;
        for (index, set) in sets.iter_mut().enumerate() {
            if present & (1 << index) == 0 {
                continue;
            }
            let (value, tail) = rest.split_at_checked(8).ok_or_else(invalid)?;
            *set = u64::from_le_bytes(value.try_into().unwrap());
            if *set == 0 {
                return Err("non-canonical QZI ownership record".to_string());
            }
            rest = tail;
        }
        let [reads, writes_through, returned, stored, unknown, stored_direct, returned_direct] = sets;
        let legacy = schema_version != QZI_OWNERSHIP_DIRECT_SCHEMA_VERSION;
        records.push(QziOwnershipRecord {
            param_count: u16::from_le_bytes(header[..2].try_into().unwrap()),
            reads,
            writes_through,
            returned,
            stored,
            unknown,
            stored_direct: if legacy { stored } else { stored_direct },
            returned_direct: if legacy { returned } else { returned_direct },
        });
        body = rest;
    }
    if !body.is_empty() {
        return Err(invalid());
    }
    Ok(QziOwnershipArtifact::Certified { binding, records })
}

/// Helpers for tests elsewhere in the crate that need artifacts written by
/// earlier compilers.
#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;

    /// Serialize `module` as a pre-certificate compiler did: the current
    /// sectioned layout with the schema 1 (unverified) ownership envelope.
    pub(crate) fn serialize_uncertified(module: &QziModule) -> Vec<u8> {
        let current = serialize_qzi_module(module).unwrap();
        let count = u16::from_le_bytes(current[5..7].try_into().unwrap()) as usize;
        let mut sections: Vec<(u8, Vec<u8>)> = (0..count)
            .map(|entry| {
                let pos = 7 + entry * QZI_SECTION_ENTRY_SIZE;
                let offset =
                    u32::from_le_bytes(current[pos + 4..pos + 8].try_into().unwrap()) as usize;
                let len =
                    u32::from_le_bytes(current[pos + 8..pos + 12].try_into().unwrap()) as usize;
                (current[pos], current[offset..offset + len].to_vec())
            })
            .collect();
        let binding = qzi_content_binding(
            &sections[0].1,
            &sections[1].1,
            &sections[2].1,
            &sections[4].1,
        );
        let mut envelope = QZI_OWNERSHIP_SCHEMA_VERSION.to_le_bytes().to_vec();
        envelope.push(0);
        for digest in [
            binding.metadata,
            binding.interface,
            binding.relocations,
            binding.bytecode,
        ] {
            envelope.extend_from_slice(&digest);
        }
        assert_eq!(sections[3].0, QZI_SECTION_OWNERSHIP);
        sections[3].1 = envelope;
        let mut bytes = current[..7].to_vec();
        let mut offset = 7 + count * QZI_SECTION_ENTRY_SIZE;
        for (kind, payload) in &sections {
            bytes.push(*kind);
            bytes.extend_from_slice(&[0, 0, 0]);
            bytes.extend_from_slice(&(offset as u32).to_le_bytes());
            bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            offset += payload.len();
        }
        for (_, payload) in sections {
            bytes.extend_from_slice(&payload);
        }
        bytes
    }
}

/// Recompute certified records from the decoded bytecode. Any difference
/// (stale, forged or produced by a different analysis) rejects the artifact.
fn verify_ownership_certificate(
    ownership: &QziOwnershipArtifact,
    chunks: &[Chunk],
    relocations: &[QziCallRelocation],
) -> Result<(), String> {
    let QziOwnershipArtifact::Certified { records, .. } = ownership else {
        return Ok(());
    };
    if records.len() != chunks.len() {
        return Err(
            "QZI ownership certificate does not cover every function body; rebuild the artifact from source"
                .to_string(),
        );
    }
    // Bodies sharing a name have disjoint target masks, so a well-formed
    // module has at most one per target. Rejecting more also bounds the
    // composition work an untrusted file can demand.
    let mut per_name: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for chunk in chunks {
        let count = per_name.entry(chunk.name.as_str()).or_default();
        *count += 1;
        if *count > 8 {
            return Err(format!(
                "QZI has more than eight bodies named `{}`; rebuild the artifact from source",
                chunk.name
            ));
        }
    }
    let recomputed = ownership_records(chunks, relocations);
    if let Some(index) = (0..records.len()).find(|&index| !records[index].covers(&recomputed[index])) {
        return Err(format!(
            "QZI ownership certificate for `{}` does not match its bytecode; rebuild the artifact from source",
            chunks[index].name
        ));
    }
    Ok(())
}

pub(crate) fn infer_call_relocations(chunks: &[Chunk]) -> Result<Vec<QziCallRelocation>, String> {
    let mut relocations = Vec::new();
    for (chunk_index, chunk) in chunks.iter().enumerate() {
        for (instruction_index, instruction) in chunk.code.iter().enumerate() {
            if instruction.opcode == Opcode::CallIdx as u8 {
                let target = instruction.ri16().1 as usize;
                let target_chunk = chunks.get(target).ok_or_else(|| {
                    format!(
                        "QZI call in `{}` references missing function index {}",
                        chunk.name, target
                    )
                })?;
                relocations.push(QziCallRelocation {
                    chunk_index: u32::try_from(chunk_index)
                        .map_err(|_| "too many QZI chunks".to_string())?,
                    instruction_index: u32::try_from(instruction_index)
                        .map_err(|_| "QZI function has too many instructions".to_string())?,
                    symbol: target_chunk.name.clone(),
                });
            }
        }
    }
    Ok(relocations)
}

fn encode_qzi_metadata(metadata: &QziMetadata) -> Result<Vec<u8>, String> {
    if metadata.kind == QziModuleKind::Library && metadata.main_takes_args {
        return Err("QZI library cannot declare an executable entry signature".to_string());
    }
    if metadata.name.len() > u16::MAX as usize {
        return Err("QZI module name is too long".to_string());
    }
    let version = metadata.version.as_deref().unwrap_or("");
    if version.len() > u16::MAX as usize {
        return Err("QZI module version is too long".to_string());
    }
    let mut bytes = Vec::new();
    bytes.push(match metadata.kind {
        QziModuleKind::Executable => 0,
        QziModuleKind::Library => 1,
    });
    bytes.push(u8::from(metadata.main_takes_args));
    bytes.extend_from_slice(&(metadata.name.len() as u16).to_le_bytes());
    bytes.extend_from_slice(metadata.name.as_bytes());
    bytes.extend_from_slice(&(version.len() as u16).to_le_bytes());
    bytes.extend_from_slice(version.as_bytes());
    Ok(bytes)
}

fn decode_qzi_metadata(bytes: &[u8]) -> Result<QziMetadata, String> {
    let mut pos = 0usize;
    let kind = match read_u8(bytes, &mut pos, "QZI module kind")? {
        0 => QziModuleKind::Executable,
        1 => QziModuleKind::Library,
        value => return Err(format!("unknown QZI module kind {value}")),
    };
    let main_takes_args = match read_u8(bytes, &mut pos, "QZI entry flags")? {
        0 => false,
        1 => true,
        value => return Err(format!("invalid QZI entry flags {value}")),
    };
    let name = read_short_string(bytes, &mut pos, "QZI module name")?;
    let version = read_short_string(bytes, &mut pos, "QZI module version")?;
    if pos != bytes.len() {
        return Err("QZI metadata has trailing bytes".to_string());
    }
    Ok(QziMetadata {
        name,
        version: (!version.is_empty()).then_some(version),
        kind,
        main_takes_args,
    })
}

fn encode_call_relocations(relocations: &[QziCallRelocation]) -> Result<Vec<u8>, String> {
    if relocations.len() > u32::MAX as usize {
        return Err("too many QZI call relocations".to_string());
    }
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&(relocations.len() as u32).to_le_bytes());
    for relocation in relocations {
        if relocation.symbol.len() > u16::MAX as usize {
            return Err("QZI relocation symbol is too long".to_string());
        }
        bytes.extend_from_slice(&relocation.chunk_index.to_le_bytes());
        bytes.extend_from_slice(&relocation.instruction_index.to_le_bytes());
        bytes.extend_from_slice(&(relocation.symbol.len() as u16).to_le_bytes());
        bytes.extend_from_slice(relocation.symbol.as_bytes());
    }
    Ok(bytes)
}

fn decode_call_relocations(bytes: &[u8]) -> Result<Vec<QziCallRelocation>, String> {
    let mut pos = 0usize;
    let count = read_u32(bytes, &mut pos, "QZI relocation count")? as usize;
    if count > bytes.len().saturating_sub(pos) / 10 {
        return Err("QZI relocation count exceeds section size".to_string());
    }
    let mut relocations = Vec::new();
    relocations
        .try_reserve_exact(count)
        .map_err(|_| "QZI relocation count is too large".to_string())?;
    for _ in 0..count {
        let chunk_index = read_u32(bytes, &mut pos, "QZI relocation chunk")?;
        let instruction_index = read_u32(bytes, &mut pos, "QZI relocation instruction")?;
        let symbol = read_short_string(bytes, &mut pos, "QZI relocation symbol")?;
        relocations.push(QziCallRelocation {
            chunk_index,
            instruction_index,
            symbol,
        });
    }
    if pos != bytes.len() {
        return Err("QZI relocation section has trailing bytes".to_string());
    }
    Ok(relocations)
}

fn read_u8(bytes: &[u8], pos: &mut usize, what: &str) -> Result<u8, String> {
    let value = *bytes.get(*pos).ok_or_else(|| format!("truncated {what}"))?;
    *pos += 1;
    Ok(value)
}

fn read_u16(bytes: &[u8], pos: &mut usize, what: &str) -> Result<u16, String> {
    let end = pos
        .checked_add(2)
        .ok_or_else(|| format!("truncated {what}"))?;
    let slice = bytes
        .get(*pos..end)
        .ok_or_else(|| format!("truncated {what}"))?;
    *pos = end;
    Ok(u16::from_le_bytes(slice.try_into().unwrap()))
}

fn read_u32(bytes: &[u8], pos: &mut usize, what: &str) -> Result<u32, String> {
    let end = pos
        .checked_add(4)
        .ok_or_else(|| format!("truncated {what}"))?;
    let slice = bytes
        .get(*pos..end)
        .ok_or_else(|| format!("truncated {what}"))?;
    *pos = end;
    Ok(u32::from_le_bytes(slice.try_into().unwrap()))
}

fn read_short_string(bytes: &[u8], pos: &mut usize, what: &str) -> Result<String, String> {
    let len = read_u16(bytes, pos, what)? as usize;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| format!("truncated {what}"))?;
    let slice = bytes
        .get(*pos..end)
        .ok_or_else(|| format!("truncated {what}"))?;
    *pos = end;
    String::from_utf8(slice.to_vec()).map_err(|_| format!("invalid UTF-8 in {what}"))
}

pub fn serialize_qzi_module(module: &QziModule) -> Result<Vec<u8>, String> {
    // The sole current envelope state is deliberately regenerated from the
    // final transformed payloads. Keep this match exhaustive: adding a future
    // verified certificate must force this path to choose a proof-preserving
    // transformation instead of silently rebinding it.
    // Certificates are a function of the bytecode and relocations, so every
    // state is regenerated below from the final payloads; a transformed module
    // (namespace aliasing, target projection) is re-certified, never rebound.
    match &module.ownership {
        QziOwnershipArtifact::LegacyAbsent
        | QziOwnershipArtifact::Unverified { .. }
        | QziOwnershipArtifact::Certified { .. } => {}
    }
    validate_qzi_chunks(&module.chunks)?;
    if module
        .chunks
        .iter()
        .flat_map(|chunk| &chunk.code)
        .any(|instruction| instruction.opcode() == Some(Opcode::Lea) && instruction.flags == 0)
    {
        return Err(
            "QZI v7 requires explicit register-block metadata on every `Lea`; rebuild codegen output before serialization"
                .to_string(),
        );
    }
    if module.interface.len() > u32::MAX as usize {
        return Err("QZI interface is too large".to_string());
    }
    let mut relocation_map = std::collections::BTreeMap::new();
    for relocation in infer_call_relocations(&module.chunks)? {
        relocation_map.insert(
            (relocation.chunk_index, relocation.instruction_index),
            relocation,
        );
    }
    for relocation in &module.call_relocations {
        relocation_map.insert(
            (relocation.chunk_index, relocation.instruction_index),
            relocation.clone(),
        );
    }
    let relocations: Vec<_> = relocation_map.into_values().collect();
    let records = ownership_records(&module.chunks, &relocations);
    if !(2..=QZI_MODULE_VERSION).contains(&module.ownership_abi_version) {
        return Err("unsupported QZI ownership ABI generation".to_string());
    }
    let mut metadata = encode_qzi_metadata(&module.metadata)?;
    metadata.push(module.ownership_abi_version);
    let interface = module.interface.as_bytes().to_vec();
    let relocations = encode_call_relocations(&relocations)?;
    let bytecode = serialize_qzi_legacy(&module.chunks)?;
    let binding = qzi_content_binding(&metadata, &interface, &relocations, &bytecode);
    let ownership = encode_ownership_artifact(&binding, &records)?;
    // QZI v10 section order is part of the ownership envelope's canonical
    // representation. Do not derive it from a map or caller-provided order.
    let sections = [
        (QZI_SECTION_METADATA, metadata),
        (QZI_SECTION_INTERFACE, interface),
        (QZI_SECTION_CALL_RELOCATIONS, relocations),
        (QZI_SECTION_OWNERSHIP, ownership),
        (QZI_SECTION_BYTECODE, bytecode),
    ];
    let directory_len = sections
        .len()
        .checked_mul(QZI_SECTION_ENTRY_SIZE)
        .ok_or_else(|| "QZI section directory overflow".to_string())?;
    let mut offset = 7usize
        .checked_add(directory_len)
        .ok_or_else(|| "QZI section directory overflow".to_string())?;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(QZI_MAGIC);
    bytes.push(QZI_MODULE_VERSION);
    bytes.extend_from_slice(&(sections.len() as u16).to_le_bytes());
    for (kind, payload) in &sections {
        let section_offset = u32::try_from(offset)
            .map_err(|_| "QZI file exceeds the 4 GiB section limit".to_string())?;
        let section_len = u32::try_from(payload.len())
            .map_err(|_| "QZI section exceeds the 4 GiB limit".to_string())?;
        bytes.push(*kind);
        bytes.extend_from_slice(&[0, 0, 0]);
        bytes.extend_from_slice(&section_offset.to_le_bytes());
        bytes.extend_from_slice(&section_len.to_le_bytes());
        offset = offset
            .checked_add(payload.len())
            .ok_or_else(|| "QZI file size overflow".to_string())?;
    }
    for (_, payload) in sections {
        bytes.extend_from_slice(&payload);
    }
    Ok(bytes)
}

pub fn serialize_qzi(chunks: &[Chunk]) -> Result<Vec<u8>, String> {
    serialize_qzi_module(&QziModule::from_chunks(chunks.to_vec()))
}

/// Retired format 15: one complete program per operating system in a
/// container. A project now compiles to one QZI (format 19); such
/// files are rejected with a request to rebuild.
const QZI_RETIRED_PER_OS_VERSION: u8 = 15;

/// Retired format 17: the same layout, but its trait objects were 16-byte
/// (value, vtable) blocks without the destroy word that format 18 and later
/// code reads. Rejected with a rebuild request.
const QZI_TWO_WORD_DYN_VERSION: u8 = 17;

/// Retired format 16: the same layout as 17, but its module carried only the
/// unverified ownership envelope (schema 1). Rejected with a rebuild request.
const QZI_UNCERTIFIED_VERSION: u8 = 16;

/// QZI (format 19): ONE program or library. Every
/// function body appears once with the set of target operating systems it
/// applies to: platform-independent functions apply to all of them, and the
/// `@cfg(target_os)` alternatives of a function are separate bodies with
/// disjoint target sets. Calls are resolved by name when a target is
/// selected, so shared code links to that target's implementation.
///
/// Layout: magic, 21, u8 target count and u8-length target names; a u32-length
/// module in the format 14 sectioned layout holding every distinct function
/// body (metadata, interface, call relocations, ownership certificate in
/// schema 3 (schema 2 is still read), bytecode);
/// a u32 count and one target-mask byte per function body; a u8 count of
/// interface overrides, each a target mask and a u32-length interface; then a
/// SHA-256 of all preceding bytes.
pub const QZI_VERSION: u8 = 21;

/// Retired format 20: the same layout as 21, from compilers whose direct
/// calls passed no register for a `void` parameter while the callee bound
/// one (plan C20ea). Rejected with a rebuild request.
const QZI_ZERO_REGISTER_VOID_VERSION: u8 = 20;

/// `SetPad` operand clearing the frame's cleanup pad (D-041).
pub const NO_PAD: u16 = 0xFFFF;

/// Retired format 18: the same layout as 19, from compilers whose `str` was
/// one machine word (before D-030's `{ptr, len}`). Rejected with a rebuild
/// request.
const QZI_ONE_WORD_STR_VERSION: u8 = 18;

/// Decoded QZI: target names, the module of all function bodies,
/// each body's target mask, and interface overrides.
#[derive(Debug)]
pub struct Qzi {
    pub targets: Vec<String>,
    pub module: QziModule,
    pub masks: Vec<u8>,
    pub interface_overrides: Vec<(u8, String)>,
}

impl Qzi {
    pub(crate) fn interface_for_target(&self, index: usize) -> &str {
        let bit = 1u8 << index;
        self.interface_overrides
            .iter()
            .find(|(mask, _)| mask & bit != 0)
            .map(|(_, interface)| interface.as_str())
            .unwrap_or(&self.module.interface)
    }

    pub fn alias_library_namespace(&mut self, alias: &str) {
        let original = self.module.metadata.name.clone();
        if self.module.metadata.kind != QziModuleKind::Library || original.is_empty() || original == alias {
            return;
        }
        self.module.alias_library_namespace(alias);
        let prefix = format!("{original}.");
        for (_, interface) in &mut self.interface_overrides {
            alias_interface_modules(interface, |name| {
                if name == original {
                    alias.to_string()
                } else if let Some(suffix) = name.strip_prefix(&prefix) {
                    format!("{alias}.{suffix}")
                } else {
                    name.to_string()
                }
            });
        }
    }

    /// Serialize target-masked bodies and interfaces in the v17 layout.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let target_count = self.targets.len();
        if !(1..=8).contains(&target_count) {
            return Err("a QZI needs between one and eight targets".to_string());
        }
        let supported = (u16::from(u8::MAX) >> (8 - target_count)) as u8;
        if self.masks.len() != self.module.chunks.len()
            || self.masks.iter().any(|mask| *mask == 0 || mask & !supported != 0)
        {
            return Err("invalid QZI body masks".to_string());
        }
        let mut bodies = std::collections::HashMap::new();
        for (chunk, mask) in self.module.chunks.iter().zip(&self.masks) {
            let available = bodies.entry(chunk.name.as_str()).or_insert(0);
            if *available & mask != 0 {
                return Err(format!("QZI has overlapping bodies for `{}`", chunk.name));
            }
            *available |= mask;
        }
        if self.module.metadata.kind == QziModuleKind::Executable {
            let entry_mask = bodies.get("main").copied().unwrap_or(0);
            for (index, target) in self.targets.iter().enumerate() {
                if entry_mask & (1 << index) == 0 {
                    return Err(format!("QZI executable is missing an entry for {target}"));
                }
            }
        }
        let mut override_targets = 0;
        for (mask, _) in &self.interface_overrides {
            if *mask == 0 || mask & !supported != 0 || mask & override_targets != 0 {
                return Err("invalid QZI interface override mask".to_string());
            }
            override_targets |= mask;
        }

        let module = serialize_qzi_module(&self.module)?;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(QZI_MAGIC);
        bytes.push(QZI_VERSION);
        bytes.push(target_count as u8);
        let mut seen_targets = std::collections::HashSet::new();
        for target in &self.targets {
            if !seen_targets.insert(target) {
                return Err(format!("duplicate QZI target `{target}`"));
            }
            let length = u8::try_from(target.len())
                .map_err(|_| "QZI target name too long".to_string())?;
            bytes.push(length);
            bytes.extend_from_slice(target.as_bytes());
        }
        let module_length = u32::try_from(module.len())
            .map_err(|_| "QZI module exceeds 4 GiB".to_string())?;
        bytes.extend_from_slice(&module_length.to_le_bytes());
        let body_count = u32::try_from(self.masks.len())
            .map_err(|_| "too many QZI body masks".to_string())?;
        bytes.extend_from_slice(&module);
        bytes.extend_from_slice(&body_count.to_le_bytes());
        bytes.extend_from_slice(&self.masks);
        bytes.push(self.interface_overrides.len() as u8);
        for (mask, interface) in &self.interface_overrides {
            let length = u32::try_from(interface.len())
                .map_err(|_| "QZI interface exceeds 4 GiB".to_string())?;
            bytes.push(*mask);
            bytes.extend_from_slice(&length.to_le_bytes());
            bytes.extend_from_slice(interface.as_bytes());
        }
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        bytes.extend_from_slice(&digest);
        Ok(bytes)
    }
}

pub fn decode_qzi(bytes: &[u8]) -> Result<Qzi, String> {
    let malformed = |what: &str| format!("malformed QZI: {what}");
    if bytes.len() < 6 + 32 || &bytes[..4] != QZI_MAGIC || bytes[4] != QZI_VERSION {
        return Err(malformed("header"));
    }
    let (content, digest) = bytes.split_at(bytes.len() - 32);
    let expected: [u8; 32] = Sha256::digest(content).into();
    if expected != digest {
        return Err(malformed("integrity digest does not match"));
    }
    let mut offset = 5usize;
    let take = |offset: &mut usize, length: usize| -> Result<&[u8], String> {
        let slice = content
            .get(*offset..*offset + length)
            .ok_or_else(|| malformed("truncated section"))?;
        *offset += length;
        Ok(slice)
    };
    let count = take(&mut offset, 1)?[0] as usize;
    if count == 0 || count > 8 {
        return Err(malformed("target count"));
    }
    let mut targets = Vec::with_capacity(count);
    for _ in 0..count {
        let length = take(&mut offset, 1)?[0] as usize;
        let name = std::str::from_utf8(take(&mut offset, length)?)
            .map_err(|_| malformed("target name"))?;
        if targets.iter().any(|known: &String| known == name) {
            return Err(malformed("duplicate target"));
        }
        targets.push(name.to_string());
    }
    let module_length = u32::from_le_bytes(take(&mut offset, 4)?.try_into().unwrap()) as usize;
    let module = deserialize_qzi_module(take(&mut offset, module_length)?)?;
    if !matches!(module.ownership, QziOwnershipArtifact::Certified { .. }) {
        return Err(malformed("the module has no ownership certificate"));
    }
    let body_count = u32::from_le_bytes(take(&mut offset, 4)?.try_into().unwrap()) as usize;
    if body_count != module.chunks.len() {
        return Err(malformed("target masks do not match the function bodies"));
    }
    let all = if count == 8 { u8::MAX } else { (1u8 << count) - 1 };
    let masks = take(&mut offset, body_count)?.to_vec();
    if masks.iter().any(|mask| *mask == 0 || mask & !all != 0) {
        return Err(malformed("target mask"));
    }
    let override_count = take(&mut offset, 1)?[0] as usize;
    let mut interface_overrides = Vec::with_capacity(override_count);
    for _ in 0..override_count {
        let mask = take(&mut offset, 1)?[0];
        let length = u32::from_le_bytes(take(&mut offset, 4)?.try_into().unwrap()) as usize;
        let interface = std::str::from_utf8(take(&mut offset, length)?)
            .map_err(|_| malformed("interface override"))?
            .to_string();
        if mask == 0 || mask & !all != 0 {
            return Err(malformed("interface override mask"));
        }
        interface_overrides.push((mask, interface));
    }
    if offset != content.len() {
        return Err(malformed("trailing bytes"));
    }
    // Each target sees each function name at most once.
    for bit in 0..count {
        let mut seen = std::collections::HashSet::new();
        for (chunk, mask) in module.chunks.iter().zip(&masks) {
            if mask & (1 << bit) != 0 && !seen.insert(chunk.name.as_str()) {
                return Err(malformed(&format!(
                    "`{}` has two bodies for {}",
                    chunk.name, targets[bit]
                )));
            }
        }
    }
    Ok(Qzi {
        targets,
        module,
        masks,
        interface_overrides,
    })
}

/// The program as compiled for `os`: its function bodies, calls re-linked by
/// name, and its interface.
pub(crate) fn project_qzi_for_target(qzi: Qzi, os: &str) -> Result<QziModule, String> {
    let Some(bit) = qzi.targets.iter().position(|target| target == os) else {
        return Err(format!(
            "this QZI has no `{os}` target (it supports: {}); the program did not compile for {os} when the QZI was built",
            qzi.targets.join(", ")
        ));
    };
    let bit = 1u8 << bit;
    let Qzi {
        module,
        masks,
        interface_overrides,
        ..
    } = qzi;
    let callee_names: Vec<String> = module.chunks.iter().map(|chunk| chunk.name.clone()).collect();
    let mut kept: Vec<Chunk> = Vec::new();
    for (chunk, mask) in module.chunks.into_iter().zip(&masks) {
        if mask & bit != 0 {
            kept.push(chunk);
        }
    }
    let index_of: std::collections::HashMap<String, usize> = kept
        .iter()
        .enumerate()
        .map(|(index, chunk)| (chunk.name.clone(), index))
        .collect();
    for chunk in &mut kept {
        for instruction in &mut chunk.code {
            if instruction.opcode != Opcode::CallIdx as u8 {
                continue;
            }
            let name = &callee_names[instruction.ri16().1 as usize];
            let target = *index_of.get(name).ok_or_else(|| {
                format!("`{}` calls `{name}`, which has no implementation for {os}", chunk.name)
            })?;
            let [lo, hi] = (target as u16).to_le_bytes();
            instruction.ops[1] = lo;
            instruction.ops[2] = hi;
        }
    }
    let interface = interface_overrides
        .into_iter()
        .find(|(mask, _)| mask & bit != 0)
        .map(|(_, interface)| interface)
        .unwrap_or(module.interface);
    let call_relocations = infer_call_relocations(&kept)?;
    // The target's bodies are re-certified: records of the projection are
    // recomputed from its bytecode (calls now name one body each), and the
    // binding stays that of the verified container module.
    let ownership = match module.ownership {
        QziOwnershipArtifact::Certified { binding, .. } => QziOwnershipArtifact::Certified {
            binding,
            records: ownership_records(&kept, &call_relocations),
        },
        other => other,
    };
    Ok(QziModule {
        ownership_abi_version: module.ownership_abi_version,
        metadata: module.metadata,
        interface,
        call_relocations,
        ownership,
        chunks: kept,
    })
}

static SELECTED_QZI_TARGET: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// The operating system a QZI is compiled for (set by
/// the driver from `--target`; otherwise the host).
pub fn select_qzi_target(os: &str) {
    if let Ok(mut selected) = SELECTED_QZI_TARGET.write() {
        *selected = Some(os.to_string());
    }
}

fn selected_qzi_target() -> String {
    if let Ok(selected) = SELECTED_QZI_TARGET.read()
        && let Some(os) = selected.as_ref()
    {
        return os.clone();
    }
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "netbsd") {
        "netbsd"
    } else {
        "linux"
    }
    .to_string()
}

pub fn deserialize_qzi_module(bytes: &[u8]) -> Result<QziModule, String> {
    if bytes.len() > 4 && &bytes[..4] == QZI_MAGIC.as_slice() && bytes[4] == QZI_VERSION {
        return project_qzi_for_target(decode_qzi(bytes)?, &selected_qzi_target());
    }
    if bytes.len() > 4 && &bytes[..4] == QZI_MAGIC.as_slice() && bytes[4] == QZI_ZERO_REGISTER_VOID_VERSION
    {
        return Err(
            "QZI format 20 passes no register for a `void` parameter; rebuild it from source with this compiler"
                .to_string(),
        );
    }
    if bytes.len() > 4 && &bytes[..4] == QZI_MAGIC.as_slice() && bytes[4] == QZI_ONE_WORD_STR_VERSION
    {
        return Err(
            "QZI format 18 passes `str` as one word (before D-030's {ptr, len}); rebuild it from source with this compiler"
                .to_string(),
        );
    }
    if bytes.len() > 4 && &bytes[..4] == QZI_MAGIC.as_slice() && bytes[4] == QZI_TWO_WORD_DYN_VERSION
    {
        return Err(
            "QZI format 17 lays out trait objects without a destructor; rebuild it from source with this compiler"
                .to_string(),
        );
    }
    if bytes.len() > 4 && &bytes[..4] == QZI_MAGIC.as_slice() && bytes[4] == QZI_UNCERTIFIED_VERSION
    {
        return Err(
            "QZI format 16 predates ownership certificates; rebuild it from source with this compiler"
                .to_string(),
        );
    }
    if bytes.len() > 4 && &bytes[..4] == QZI_MAGIC.as_slice() && bytes[4] == QZI_RETIRED_PER_OS_VERSION {
        return Err(
            "QZI format 15 (one program copy per operating system) is no longer supported; rebuild it from source"
                .to_string(),
        );
    }
    if bytes.len() < 5 || &bytes[..4] != QZI_MAGIC.as_slice() {
        return Err("invalid QZI magic".to_string());
    }
    let version = bytes[4];
    if version <= QZI_LEGACY_VERSION {
        let chunks = deserialize_qzi_legacy(bytes, false)?;
        reject_legacy_power(version, &chunks)?;
        reject_implicit_lea_metadata(version, &chunks)?;
        if chunks_use_preownership_function_values(&chunks) {
            return Err(format!(
                "QZI v{version} contains function values compiled before affine closure ownership; rebuild this dependency with QZI v7 or publish it as source"
            ));
        }
        let relocations = infer_call_relocations(&chunks)?;
        return Ok(QziModule {
            metadata: QziMetadata {
                name: String::new(),
                version: None,
                kind: if chunks.iter().any(|chunk| chunk.name == "main") {
                    QziModuleKind::Executable
                } else {
                    QziModuleKind::Library
                },
                main_takes_args: false,
            },
            interface: String::new(),
            call_relocations: relocations,
            ownership_abi_version: version,
            ownership: QziOwnershipArtifact::LegacyAbsent,
            chunks,
        });
    }
    if !(QZI_FIRST_SECTIONED_VERSION..=QZI_MODULE_VERSION).contains(&version) {
        return Err(format!("unsupported QZI version {version}"));
    }
    let mut pos = 5usize;
    let section_count = read_u16(bytes, &mut pos, "QZI section count")? as usize;
    let directory_end = pos
        .checked_add(
            section_count
                .checked_mul(QZI_SECTION_ENTRY_SIZE)
                .ok_or_else(|| "QZI section count overflow".to_string())?,
        )
        .ok_or_else(|| "QZI section directory overflow".to_string())?;
    if directory_end > bytes.len() {
        return Err("truncated QZI section directory".to_string());
    }
    let mut sections = std::collections::HashMap::new();
    let mut section_kinds = Vec::with_capacity(section_count);
    let mut section_ranges = Vec::with_capacity(section_count);
    for _ in 0..section_count {
        let kind = read_u8(bytes, &mut pos, "QZI section kind")?;
        section_kinds.push(kind);
        pos += 3;
        let offset = read_u32(bytes, &mut pos, "QZI section offset")? as usize;
        let len = read_u32(bytes, &mut pos, "QZI section length")? as usize;
        let end = offset
            .checked_add(len)
            .ok_or_else(|| "QZI section range overflow".to_string())?;
        if offset < directory_end || end > bytes.len() {
            return Err("QZI section is outside the file".to_string());
        }
        section_ranges.push((offset, end));
        if sections.insert(kind, &bytes[offset..end]).is_some() {
            return Err(format!("duplicate QZI section {kind}"));
        }
    }
    section_ranges.sort_unstable();
    let mut expected_offset = directory_end;
    for (offset, end) in section_ranges {
        if offset != expected_offset {
            return Err("QZI sections contain a gap or overlap".to_string());
        }
        expected_offset = end;
    }
    if expected_offset != bytes.len() {
        return Err(format!(
            "QZI has {} trailing byte(s)",
            bytes.len() - expected_offset
        ));
    }
    if version >= 10 && !sections.contains_key(&QZI_SECTION_OWNERSHIP) {
        return Err("QZI v10 ownership envelope is missing".to_string());
    }
    if version >= 10
        && section_kinds
            != [
                QZI_SECTION_METADATA,
                QZI_SECTION_INTERFACE,
                QZI_SECTION_CALL_RELOCATIONS,
                QZI_SECTION_OWNERSHIP,
                QZI_SECTION_BYTECODE,
            ]
    {
        return Err("QZI v10 sections are not in canonical ownership-envelope order".to_string());
    }
    let metadata_payload = sections
        .remove(&QZI_SECTION_METADATA)
        .ok_or_else(|| "QZI metadata section is missing".to_string())?;
    let interface_payload = sections.remove(&QZI_SECTION_INTERFACE).unwrap_or_default();
    let relocation_payload = sections
        .remove(&QZI_SECTION_CALL_RELOCATIONS)
        .ok_or_else(|| "QZI relocation section is missing".to_string())?;
    let ownership_payload = sections.remove(&QZI_SECTION_OWNERSHIP);
    let bytecode_payload = sections
        .remove(&QZI_SECTION_BYTECODE)
        .ok_or_else(|| "QZI bytecode section is missing".to_string())?;
    let ownership = if version >= 10 {
        let binding = qzi_content_binding(
            metadata_payload,
            interface_payload,
            relocation_payload,
            bytecode_payload,
        );
        decode_ownership_artifact(
            ownership_payload.ok_or_else(|| "QZI v10 ownership envelope is missing".to_string())?,
            &binding,
        )?
    } else {
        if ownership_payload.is_some() {
            return Err("QZI ownership envelope requires QZI v10".to_string());
        }
        QziOwnershipArtifact::LegacyAbsent
    };
    if !sections.is_empty() {
        return Err("QZI contains an unknown section".to_string());
    }
    let (metadata_payload, ownership_abi_version) = if version >= 11 {
        let (&origin, metadata) = metadata_payload
            .split_last()
            .ok_or_else(|| "QZI ownership ABI generation is missing".to_string())?;
        if !(2..=QZI_MODULE_VERSION).contains(&origin) {
            return Err("unsupported QZI ownership ABI generation".to_string());
        }
        (metadata, origin)
    } else {
        (metadata_payload, version)
    };
    let metadata = decode_qzi_metadata(metadata_payload)?;
    let interface = String::from_utf8(interface_payload.to_vec())
        .map_err(|_| "invalid UTF-8 in QZI interface".to_string())?;
    if version == 6
        && !interface.is_empty()
        && crate::bytecode::interface::qzi_v6_interface_has_ambiguous_trait_receivers(&interface)?
    {
        return Err(
            "QZI v6 trait interfaces do not preserve explicit receiver names safely; rebuild this dependency with QZI v7 or publish it as source"
                .to_string(),
        );
    }
    if version == 6
        && !interface.is_empty()
        && crate::bytecode::interface::qzi_v6_interface_has_owned_function_values(&interface)?
    {
        return Err(
            "QZI v6 public interface uses function values compiled before affine closure ownership; rebuild this dependency with QZI v7 or publish it as source"
                .to_string(),
        );
    }
    if version == 6
        && !interface.is_empty()
        && crate::bytecode::interface::qzi_v6_interface_has_runtime_any(&interface)?
    {
        return Err(
            "QZI v6 public interface contains runtime `any`, which has no portable representation; rebuild this dependency with QZI v7 after migrating the API or publish it as source"
                .to_string(),
        );
    }
    let call_relocations = decode_call_relocations(relocation_payload)?;
    let chunks = deserialize_qzi_legacy(bytecode_payload, version >= 13)?;
    reject_legacy_power(version, &chunks)?;
    reject_implicit_lea_metadata(version, &chunks)?;
    if version < 7 && chunks_use_preownership_function_values(&chunks) {
        return Err(
            "QZI v6 contains function values compiled before affine closure ownership; rebuild this dependency with QZI v7 or publish it as source"
                .to_string(),
        );
    }
    if version < 7
        && chunks
            .iter()
            .flat_map(|chunk| &chunk.code)
            .any(|instruction| {
                instruction.flags & crate::bytecode::instruction::UNSIGNED_FLAG != 0
                    && matches!(
                        instruction.opcode(),
                        Some(
                            Opcode::Div
                                | Opcode::Mod
                                | Opcode::Jg
                                | Opcode::Jge
                                | Opcode::Jl
                                | Opcode::Jle
                        )
                    )
            })
    {
        return Err("QZI v6 cannot contain v7 unsigned-integer instruction flags".to_string());
    }
    if version < 7
        && chunks
            .iter()
            .flat_map(|chunk| &chunk.code)
            .any(|instruction| {
                instruction.opcode() == Some(Opcode::Trap)
                    || (instruction.opcode() == Some(Opcode::Lea) && instruction.flags != 0)
            })
    {
        return Err(
            "QZI v6 cannot contain v7 safety opcodes or register-block metadata".to_string(),
        );
    }
    for relocation in &call_relocations {
        let chunk = chunks
            .get(relocation.chunk_index as usize)
            .ok_or_else(|| "QZI relocation references a missing chunk".to_string())?;
        let instruction = chunk
            .code
            .get(relocation.instruction_index as usize)
            .ok_or_else(|| "QZI relocation references a missing instruction".to_string())?;
        if instruction.opcode != Opcode::CallIdx as u8 {
            return Err("QZI call relocation does not reference CallIdx".to_string());
        }
    }
    verify_ownership_certificate(&ownership, &chunks, &call_relocations)?;
    Ok(QziModule {
        metadata,
        interface,
        call_relocations,
        ownership_abi_version,
        ownership,
        chunks,
    })
}

/// Only primitive and raw-pointer legacy interfaces are proven independent of
/// the changed owned-value ABI. Resolve transparent aliases before deciding;
/// unresolved or recursive names require source rebuilding rather than guessing.
fn legacy_interface_has_ambiguous_ownership(
    interface: &str,
    requires_callable: bool,
) -> Result<bool, String> {
    use crate::parser::ast::{ItemKind, TypeKind};
    let bundle = crate::bytecode::interface::parse_qzi_interface(interface)
        .map_err(|error| format!("{error}; rebuild this artifact from source"))?;
    let mut programs = Vec::new();
    let mut aliases = std::collections::HashMap::new();
    for module in bundle.modules {
        let mut lexer = crate::lexer::Lexer::new(&module.source);
        let program = crate::parser::Parser::new(lexer.tokenize()).parse()
            .map_err(|error| format!("cannot check legacy QZI interface ownership: {error}; rebuild this artifact from source"))?;
        for item in &program.items {
            if let ItemKind::TypeAlias {
                name,
                generic_params,
                aliased_type,
                ..
            } = &item.node
                && generic_params.is_empty()
            {
                aliases.insert(
                    format!("{}.{}", module.name, name),
                    aliased_type.node.clone(),
                );
            }
        }
        programs.push((module.name, program));
    }
    fn ambiguous<'a>(
        mut ty: &'a TypeKind,
        mut module: &'a str,
        aliases: &'a std::collections::HashMap<String, TypeKind>,
    ) -> bool {
        let mut active = std::collections::HashSet::new();
        let mut shared_reference = false;
        // This is a bounded acceptance check, not a second alias-expansion
        // engine: no generic substitution or resolved type trees are built.
        for _ in 0..crate::type_resolution::MAX_TYPE_DEPTH {
            match ty {
                TypeKind::Named { name, type_args } if type_args.is_empty() => {
                    let qualified = if name.contains('.') {
                        name.clone()
                    } else {
                        format!("{module}.{name}")
                    };
                    if !active.insert(qualified.clone()) {
                        return true;
                    }
                    let Some((key, alias)) = aliases.get_key_value(&qualified) else {
                        return true;
                    };
                    module = key.rsplit_once('.').map_or(module, |(owner, _)| owner);
                    ty = alias;
                }
                TypeKind::RawPtr { .. } => return shared_reference,
                TypeKind::Ref { inner } if !shared_reference => {
                    shared_reference = true;
                    ty = &inner.node;
                }
                TypeKind::Str => return false,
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
                | TypeKind::Float16
                | TypeKind::Float32
                | TypeKind::Float64
                | TypeKind::Bool
                | TypeKind::Bytes
                | TypeKind::Void
                | TypeKind::Never => return shared_reference,
                _ => return true,
            }
        }
        true
    }
    let mut has_callable = false;
    for (module, program) in &programs {
        let check = |ty: &TypeKind| ambiguous(ty, module, &aliases);
        for item in &program.items {
            let incompatible = match &item.node {
                ItemKind::Fn {
                    name,
                    params,
                    return_ty,
                    pub_fn,
                    ..
                } => {
                    has_callable |= *pub_fn;
                    name.rsplit('.').next() == Some("to_string")
                        || params.iter().any(|param| check(&param.ty.node))
                        || check(&return_ty.node)
                }
                ItemKind::TypeAlias { aliased_type, .. } => check(&aliased_type.node),
                ItemKind::ForeignGlobal { ty, .. } => check(&ty.node),
                ItemKind::Import(_) => false,
                _ => true,
            };
            if incompatible {
                return Ok(true);
            }
        }
    }
    Ok(requires_callable && !has_callable)
}

fn reject_legacy_power(version: u8, chunks: &[Chunk]) -> Result<(), String> {
    if version < 14
        && chunks
            .iter()
            .flat_map(|chunk| &chunk.code)
            .any(|instruction| instruction.opcode() == Some(Opcode::Pow))
    {
        return Err(format!(
            "QZI v{version} Power predates typed floating operands and checked integer power; rebuild this artifact from source with the current compiler"
        ));
    }
    Ok(())
}

fn reject_implicit_lea_metadata(version: u8, chunks: &[Chunk]) -> Result<(), String> {
    if chunks
        .iter()
        .flat_map(|chunk| &chunk.code)
        .any(|instruction| instruction.opcode() == Some(Opcode::Lea) && instruction.flags == 0)
    {
        return Err(format!(
            "QZI v{version} contains `Lea` without address-taken register metadata; rebuild this dependency from source with the current compiler"
        ));
    }
    Ok(())
}

pub fn deserialize_qzi(bytes: &[u8]) -> Result<Vec<Chunk>, String> {
    Ok(deserialize_qzi_module(bytes)?.chunks)
}

pub fn link_qzi_modules(modules: &[QziModule]) -> Result<Vec<Chunk>, String> {
    let mut symbols = std::collections::HashMap::new();
    let mut chunk_maps = Vec::with_capacity(modules.len());
    let mut linked = Vec::new();
    for module in modules {
        module.validate_current_ownership_abi()?;
        let mut chunk_map = Vec::with_capacity(module.chunks.len());
        for chunk in &module.chunks {
            let global_index = if let Some(&existing) = symbols.get(&chunk.name) {
                if !equivalent_relocatable_chunks(&linked[existing as usize], chunk) {
                    return Err(format!(
                        "conflicting QZI definitions for symbol `{}`",
                        chunk.name
                    ));
                }
                existing
            } else {
                let index = u16::try_from(linked.len())
                    .map_err(|_| "linked QZI exceeds the function-table limit".to_string())?;
                symbols.insert(chunk.name.clone(), index);
                linked.push(chunk.clone());
                index
            };
            chunk_map.push(global_index);
        }
        chunk_maps.push(chunk_map);
    }

    let mut patched_targets = std::collections::HashMap::new();
    for (module_index, module) in modules.iter().enumerate() {
        for relocation in &module.call_relocations {
            let target = symbols
                .get(&relocation.symbol)
                .copied()
                .ok_or_else(|| format!("unresolved QZI symbol `{}`", relocation.symbol))?;
            let source = *chunk_maps[module_index]
                .get(relocation.chunk_index as usize)
                .ok_or_else(|| "QZI relocation source is out of bounds".to_string())?;
            let patch_key = (source, relocation.instruction_index);
            if let Some(previous) = patched_targets.insert(patch_key, target)
                && previous != target
            {
                return Err(format!(
                    "conflicting QZI relocations in symbol `{}`",
                    linked[source as usize].name
                ));
            }
            let instruction = linked
                .get_mut(source as usize)
                .and_then(|chunk| chunk.code.get_mut(relocation.instruction_index as usize))
                .ok_or_else(|| "QZI relocation target is out of bounds".to_string())?;
            let [lo, hi] = target.to_le_bytes();
            instruction.ops[1] = lo;
            instruction.ops[2] = hi;
        }
    }
    validate_qzi_chunks(&linked)?;
    super::vtable::validate_vtable_targets(&linked)?;
    Ok(linked)
}

/// Remove the cleanup pads (D-041) of a whole program in which no panic can
/// be isolated: no qoroutine entry or isolated thread survived tree shaking.
/// Returns whether pads were removed.
pub fn strip_unused_pads(chunks: &mut [Chunk]) -> bool {
    let isolates = chunks
        .iter()
        .any(|chunk| chunk.name.ends_with("__qo_entry") || chunk.name.ends_with("__qo_isolate"));
    if isolates {
        return false;
    }
    for chunk in chunks {
        if let Some(area) = chunk.code.iter().position(|instr| instr.opcode == Opcode::PadBegin as u8) {
            chunk.code.truncate(area);
        }
        for instr in &mut chunk.code {
            if instr.opcode == Opcode::SetPad as u8 {
                *instr = Instruction::nop();
            }
        }
    }
    true
}

pub(crate) fn equivalent_relocatable_chunks(left: &Chunk, right: &Chunk) -> bool {
    let mut left = left.clone();
    let mut right = right.clone();
    for chunk in [&mut left, &mut right] {
        for instruction in &mut chunk.code {
            if instruction.opcode == Opcode::CallIdx as u8 {
                instruction.ops[1] = 0;
                instruction.ops[2] = 0;
            }
        }
        // Cleanup-pad drop glue is named by the hash of its action (D-041);
        // a library qualifies it with its root namespace like any root
        // symbol, so a shared body (a prelude function) names the same glue
        // as `lib.__quazi_pad_drop_H` in one module and bare in another.
        for constant in &mut chunk.constants {
            if let ConstPoolEntry::FnAddr(name) = constant
                && let Some(position) = name.find(".__quazi_pad_drop_")
            {
                name.replace_range(..=position, "");
            }
        }
    }
    left == right
}

fn validate_foreign_symbol(symbol: &crate::abi::ForeignSymbol) -> Result<(), String> {
    if symbol.symbol.len() > u16::MAX as usize {
        return Err("QZI foreign symbol is too long".to_string());
    }
    if symbol.signature.params.len() > u16::MAX as usize {
        return Err("QZI ABI signature has too many parameters".to_string());
    }
    for ty in &symbol.signature.params {
        validate_abi_type(ty, 0)?;
    }
    validate_abi_type(&symbol.signature.return_type, 0)
}

fn validate_abi_type(ty: &crate::abi::AbiType, depth: usize) -> Result<(), String> {
    if depth > 64 {
        return Err("QZI ABI type nesting exceeds 64 levels".to_string());
    }
    match ty {
        crate::abi::AbiType::Integer { bytes, .. } if !matches!(*bytes, 1 | 2 | 4 | 8) => {
            return Err(format!("QZI ABI integer has invalid width {bytes}"));
        }
        crate::abi::AbiType::Aggregate {
            size,
            align,
            fields,
        } => {
            if *align == 0 || !align.is_power_of_two() {
                return Err(format!("QZI ABI aggregate has invalid alignment {align}"));
            }
            if fields.len() > u16::MAX as usize {
                return Err("QZI ABI aggregate has too many fields".to_string());
            }
            for field in fields {
                validate_abi_type(&field.ty, depth + 1)?;
                if field.offset as usize + field.ty.size() > *size as usize {
                    return Err("QZI ABI field extends past aggregate size".to_string());
                }
            }
        }
        _ => {}
    }
    Ok(())
}

impl std::fmt::Display for Chunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "\x1b[1;36mfn\x1b[0m \x1b[1m{}\x1b[0m  \x1b[2m({} instrs · {} params · {} regs)\x1b[0m",
            self.name,
            self.code.len(),
            self.param_count,
            self.reg_count
        )?;
        if !self.constants.is_empty() {
            writeln!(f, "\x1b[2m  consts:\x1b[0m")?;
            for (i, c) in self.constants.iter().enumerate() {
                let val = match c {
                    ConstPoolEntry::Int(v) => format!("\x1b[33m{v}\x1b[0m"),
                    ConstPoolEntry::Float(v) => format!("\x1b[33m{v}\x1b[0m"),
                    ConstPoolEntry::Str(s) => format!("\x1b[32m{s:?}\x1b[0m"),
                    ConstPoolEntry::Bytes(bytes) => {
                        format!("\x1b[32mbytes({bytes:?})\x1b[0m")
                    }
                    ConstPoolEntry::FnAddr(name) => format!("\x1b[36m{name}\x1b[0m"),
                    ConstPoolEntry::VtableAddr(tn, tr) => {
                        format!("\x1b[35mvtable({tn}::{tr})\x1b[0m")
                    }
                    ConstPoolEntry::Vtable(layout) => {
                        format!(
                            "\x1b[35mvtable({}::{}, {:?})\x1b[0m",
                            layout.type_name, layout.trait_name, layout.methods
                        )
                    }
                    ConstPoolEntry::ForeignSymbol(symbol) => {
                        format!("\x1b[35mforeign({})\x1b[0m", symbol.symbol)
                    }
                    ConstPoolEntry::ForeignGlobal(global) => {
                        format!("\x1b[35mglobal({})\x1b[0m", global.symbol)
                    }
                };
                writeln!(f, "  \x1b[2m[{i:>2}]\x1b[0m  {val}")?;
            }
        }

        // Pass 1: annotate each callarg with (arg_index, callee_name).
        // callarg* sequences are always immediately followed by callidx/callext/callreg.
        let mut callarg_info: Vec<Option<(usize, String)>> = vec![None; self.code.len()];
        {
            let mut pending: Vec<usize> = Vec::new();
            for (i, instr) in self.code.iter().enumerate() {
                match instr.opcode() {
                    Some(Opcode::CallArg) => pending.push(i),
                    Some(Opcode::CallIdx) => {
                        let (_, idx) = instr.ri16();
                        let callee = format!("fn[{}]", idx);
                        for (pos, &pi) in pending.iter().enumerate() {
                            callarg_info[pi] = Some((pos, callee.clone()));
                        }
                        pending.clear();
                    }
                    Some(Opcode::CallExt) => {
                        let (_, idx) = instr.ri16();
                        let callee = self
                            .constants
                            .get(idx as usize)
                            .and_then(|c| {
                                if let ConstPoolEntry::Str(s) = c {
                                    Some(s.clone())
                                } else {
                                    None
                                }
                            })
                            .unwrap_or_else(|| format!("ext[{}]", idx));
                        for (pos, &pi) in pending.iter().enumerate() {
                            callarg_info[pi] = Some((pos, callee.clone()));
                        }
                        pending.clear();
                    }
                    Some(Opcode::CallReg) => {
                        let (_, src, _) = instr.rrr();
                        let callee = format!("r{}", src);
                        for (pos, &pi) in pending.iter().enumerate() {
                            callarg_info[pi] = Some((pos, callee.clone()));
                        }
                        pending.clear();
                    }
                    Some(Opcode::CallCReg) => {
                        let (_, source, _) = instr.call_c_reg_parts();
                        let callee = format!("C r{}", source);
                        for (pos, &pi) in pending.iter().enumerate() {
                            callarg_info[pi] = Some((pos, callee.clone()));
                        }
                        pending.clear();
                    }
                    _ => {
                        pending.clear();
                    }
                }
            }
        }

        // Pass 2: display with inline annotations.
        for (i, instr) in self.code.iter().enumerate() {
            let line = instr.disasm(&self.constants);
            if let Some((pos, callee)) = &callarg_info[i] {
                writeln!(
                    f,
                    "  \x1b[2m{i:04} │\x1b[0m  {line}  \x1b[2m; arg {pos} → {callee}\x1b[0m"
                )?;
            } else {
                writeln!(f, "  \x1b[2m{i:04} │\x1b[0m  {line}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn library_qualified_pad_glue_keeps_shared_bodies_equivalent() {
        let body = |glue: &str| {
            let mut chunk = Chunk::new("panic.panic");
            chunk.constants.push(ConstPoolEntry::FnAddr(glue.to_string()));
            chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
            chunk
        };
        let bare = body("__quazi_pad_drop_00000000000000aa");
        assert!(equivalent_relocatable_chunks(&bare, &body("lib.__quazi_pad_drop_00000000000000aa")));
        assert!(!equivalent_relocatable_chunks(&bare, &body("lib.__quazi_pad_drop_00000000000000bb")));
        assert!(!equivalent_relocatable_chunks(
            &body("__quazi_closure_1"),
            &body("lib.__quazi_closure_1")
        ));
    }

    #[test]
    fn lowered_calls_bind_to_each_function_table_without_changing_flags() {
        let mut lowered = Chunk::new("main");
        lowered.reg_count = 1;
        lowered.emit_named_call("callee", 0, 1);
        lowered.emit(rrr(Opcode::Ret, 0, 0, 0));
        assert!(
            validate_qzi_chunks(std::slice::from_ref(&lowered))
                .unwrap_err()
                .contains("unbound symbolic calls")
        );
        for index in [1, 257] {
            let mut body = lowered.clone();
            body.bind_named_calls(&std::collections::HashMap::from([("callee".to_owned(), index)]))
                .unwrap();
            assert_eq!(body.code[0].ri16(), (0, index));
            assert_eq!(body.code[0].flags, 1);
            assert!(body.pending_calls.is_empty());
        }
    }

    use super::*;
    use crate::abi::{AbiSignature, AbiType, ForeignGlobal, ForeignSymbol};

    /// Produces a real pre-envelope sectioned fixture from current payloads so
    /// compatibility tests do not pretend a v10 directory is a v6 artifact.
    fn qzi_v9_fixture(bytes: &[u8]) -> Vec<u8> {
        assert_eq!(bytes[4], QZI_MODULE_VERSION);
        let count = u16::from_le_bytes(bytes[5..7].try_into().unwrap()) as usize;
        let mut payloads = std::collections::BTreeMap::new();
        for entry in 0..count {
            let pos = 7 + entry * QZI_SECTION_ENTRY_SIZE;
            let kind = bytes[pos];
            let offset = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let len = u32::from_le_bytes(bytes[pos + 8..pos + 12].try_into().unwrap()) as usize;
            payloads.insert(kind, bytes[offset..offset + len].to_vec());
        }
        payloads.get_mut(&QZI_SECTION_METADATA).unwrap().pop();
        let kinds = [
            QZI_SECTION_METADATA,
            QZI_SECTION_INTERFACE,
            QZI_SECTION_CALL_RELOCATIONS,
            QZI_SECTION_BYTECODE,
        ];
        let mut output = Vec::new();
        output.extend_from_slice(QZI_MAGIC);
        output.push(9);
        output.extend_from_slice(&(kinds.len() as u16).to_le_bytes());
        let mut offset = 7 + kinds.len() * QZI_SECTION_ENTRY_SIZE;
        for kind in kinds {
            let payload = payloads.get(&kind).expect("v10 required section");
            output.push(kind);
            output.extend_from_slice(&[0, 0, 0]);
            output.extend_from_slice(&(offset as u32).to_le_bytes());
            output.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            offset += payload.len();
        }
        for kind in kinds {
            output.extend_from_slice(payloads.remove(&kind).unwrap().as_slice());
        }
        output
    }

    /// The schema 1 envelope written by QZI module versions 10-14 before
    /// certificates existed.
    fn encode_unverified_envelope(binding: &QziContentBinding) -> Vec<u8> {
        let mut bytes = QZI_OWNERSHIP_SCHEMA_VERSION.to_le_bytes().to_vec();
        bytes.push(0);
        for digest in [
            binding.metadata,
            binding.interface,
            binding.relocations,
            binding.bytecode,
        ] {
            bytes.extend_from_slice(&digest);
        }
        bytes
    }

    fn legacy_abi_library(source: &str) -> QziModule {
        let mut chunk = Chunk::new("old.answer");
        chunk.reg_count = 1;
        chunk.emit(ri16(Opcode::MovI, 0, 42));
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        let mut module = QziModule::from_chunks(vec![chunk]);
        module.metadata.name = "old".to_string();
        module.ownership_abi_version = 10;
        module.interface = toml::to_string(&crate::bytecode::interface::QziInterfaceBundle {
            heap_fixed_array_refs: false,
            modules: vec![crate::bytecode::interface::QziInterfaceModule {
                name: "old".to_string(),
                exports: vec!["answer".to_string()],
                source: source.to_string(),
            }],
        })
        .unwrap();
        module
    }

    #[test]
    fn qzi_v10_origin_is_retained_after_current_reserialization() {
        // A genuine v10 metadata payload has no ABI-origin byte. Rebuild its
        // envelope over those historical payloads, not a relabeled v11 file.
        let module = legacy_abi_library("pub fn answer() i32;");
        let current = serialize_qzi_module(&module).unwrap();
        let count = u16::from_le_bytes(current[5..7].try_into().unwrap()) as usize;
        let mut sections = Vec::new();
        for entry in 0..count {
            let pos = 7 + entry * QZI_SECTION_ENTRY_SIZE;
            let kind = current[pos];
            let offset = u32::from_le_bytes(current[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let len = u32::from_le_bytes(current[pos + 8..pos + 12].try_into().unwrap()) as usize;
            let mut payload = current[offset..offset + len].to_vec();
            if kind == QZI_SECTION_METADATA {
                payload.pop();
            }
            sections.push((kind, payload));
        }
        let binding = qzi_content_binding(
            &sections[0].1,
            &sections[1].1,
            &sections[2].1,
            &sections[4].1,
        );
        sections[3].1 = encode_unverified_envelope(&binding);
        let mut historical = Vec::from(QZI_MAGIC.as_slice());
        historical.push(10);
        historical.extend_from_slice(&(count as u16).to_le_bytes());
        let mut offset = 7 + count * QZI_SECTION_ENTRY_SIZE;
        for (kind, payload) in &sections {
            historical.push(*kind);
            historical.extend_from_slice(&[0, 0, 0]);
            historical.extend_from_slice(&(offset as u32).to_le_bytes());
            historical.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            offset += payload.len();
        }
        for (_, payload) in sections {
            historical.extend_from_slice(&payload);
        }
        let old = deserialize_qzi_module(&historical).unwrap();
        assert_eq!(old.ownership_abi_version, 10);
        let migrated = deserialize_qzi_module(&serialize_qzi_module(&old).unwrap()).unwrap();
        assert_eq!(migrated.ownership_abi_version, 10);
        migrated.validate_current_ownership_abi().unwrap();
    }

    #[test]
    fn qzi_legacy_abi_origin_survives_namespace_and_serialization() {
        let mut old = legacy_abi_library("pub type Text = String; pub fn answer() Text;");
        old.alias_library_namespace("renamed");
        let encoded = serialize_qzi_module(&old).unwrap();
        let decoded = deserialize_qzi_module(&encoded).unwrap();
        let mut tampered = encoded.clone();
        let metadata_offset = u32::from_le_bytes(encoded[11..15].try_into().unwrap()) as usize;
        let metadata_len = u32::from_le_bytes(encoded[15..19].try_into().unwrap()) as usize;
        tampered[metadata_offset + metadata_len - 1] = QZI_MODULE_VERSION;
        assert!(
            deserialize_qzi_module(&tampered)
                .unwrap_err()
                .contains("ownership envelope does not match")
        );
        assert_eq!(decoded.ownership_abi_version, 10);
        assert_eq!(decoded.metadata.name, "renamed");
        let error = decoded.validate_current_ownership_abi().unwrap_err();
        assert!(error.contains("rebuild this artifact from source"));
        assert!(link_qzi_modules(&[decoded]).is_err());
    }

    #[test]
    fn qzi_legacy_owning_contracts_require_source_rebuild() {
        for source in [
            "pub type Text = String; pub type Alias = Text; pub fn answer() Alias;",
            "pub struct Thing { value: i32, } pub fn answer() Thing;",
            "pub enum Maybe { Some(i32), None, } pub fn answer() Maybe;",
            "pub type Loop = Loop; pub fn answer() Loop;",
            "pub fn answer() fn() i32;",
            "pub type Text = str; pub fn to_string() Text;",
        ] {
            let module = legacy_abi_library(source);
            let error = module.validate_current_ownership_abi().expect_err(source);
            assert!(
                error.contains("rebuild this artifact from source"),
                "{error}"
            );
        }
        for opcode in [Opcode::New, Opcode::NewObj, Opcode::StrConcat] {
            let mut module = legacy_abi_library("pub fn answer() i32;");
            module.chunks[0].code.insert(0, rrr(opcode, 0, 0, 0));
            assert!(module.validate_current_ownership_abi().is_err());
        }
        for intrinsic in [3, 4, 5, 14, 15, 16, 24] {
            let mut module = legacy_abi_library("pub fn answer() i32;");
            module.chunks[0]
                .code
                .insert(0, ri16(Opcode::Intrinsic, 0, intrinsic));
            assert!(module.validate_current_ownership_abi().is_err());
        }
        let mut module = legacy_abi_library("pub fn answer() i32;");
        module.chunks[0].name = "old.Thing.free".to_string();
        assert!(module.validate_current_ownership_abi().is_err());
        let mut module = legacy_abi_library("pub fn answer() str;");
        module.chunks[0].name = "old.Bool.to_string".to_string();
        assert!(module.validate_current_ownership_abi().is_err());
        module.chunks[0].name = "old.Bool.to_str".to_string();
        module.validate_current_ownership_abi().unwrap();
        module.call_relocations.push(QziCallRelocation {
            chunk_index: 0,
            instruction_index: 0,
            symbol: "std.Bool.to_string".to_string(),
        });
        assert!(module.validate_current_ownership_abi().is_err());
        module.call_relocations.clear();
        module.chunks[0]
            .constants
            .push(ConstPoolEntry::FnAddr("std.Bool.to_string".to_string()));
        assert!(module.validate_current_ownership_abi().is_err());
        let mut module = legacy_abi_library("pub fn answer() i32;");
        module.interface.clear();
        module.chunks[0].param_count = 1;
        assert!(module.validate_current_ownership_abi().is_err());
        module.metadata.kind = QziModuleKind::Executable;
        module.validate_current_ownership_abi().unwrap();
    }

    #[test]
    fn qzi_legacy_scalar_aliases_link_under_current_abi() {
        let mut module = legacy_abi_library(
            "pub type Number = i32; pub type Alias = Number; pub fn answer() Alias;",
        );
        module.alias_library_namespace("numbers");
        let decoded = deserialize_qzi_module(&serialize_qzi_module(&module).unwrap()).unwrap();
        decoded.validate_current_ownership_abi().unwrap();
        assert_eq!(
            link_qzi_modules(&[decoded]).unwrap()[0].name,
            "numbers.answer"
        );
    }

    #[test]
    fn qzi_legacy_alias_acceptance_is_bounded() {
        let mut source = String::new();
        for index in 0..crate::type_resolution::MAX_TYPE_DEPTH + 1 {
            source.push_str(&format!("pub type A{index} = A{};\n", index + 1));
        }
        source.push_str(&format!(
            "pub type A{} = i32; pub fn answer() A0;",
            crate::type_resolution::MAX_TYPE_DEPTH + 1
        ));
        let module = legacy_abi_library(&source);
        let error = module.validate_current_ownership_abi().unwrap_err();
        assert!(error.contains("rebuild this artifact from source"));
    }

    #[test]
    fn qzi_v11_reference_and_aggregate_contracts_require_slot_abi_rebuild() {
        for source in [
            "pub fn answer(value: &i32) i32;",
            "pub fn answer(value: &i32!) i32;",
            "pub type Number = i32; pub type Loan = &Number; pub fn answer(value: Loan) i32;",
            "pub type Number = i32; pub fn answer() &Number;",
            "pub struct Owner { value: i32, } impl Owner { pub fn answer(self: &Owner) i32; }",
            "pub struct Owner { value: i32, } impl Owner { pub fn answer(self: &Owner!) i32; }",
            "pub fn answer(value: &*i32) i32;",
            "pub fn answer(value: & &str) i32;",
        ] {
            let mut module = legacy_abi_library(source);
            module.ownership_abi_version = 11;
            let error = module.validate_current_ownership_abi().expect_err(source);
            assert!(error.contains("v12 slot-reference receivers"), "{error}");
            assert!(
                error.contains("rebuild this artifact from source"),
                "{error}"
            );
        }
    }

    #[test]
    fn qzi_v11_scalar_and_shared_string_contracts_remain_compatible() {
        for source in [
            "pub fn answer(value: i32) i32;",
            "pub fn answer(value: *i32) *i32;",
            "pub fn answer(value: &str) str;",
            "pub type Text = str; pub type View = &Text; pub fn answer(value: View) Text;",
        ] {
            let mut module = legacy_abi_library(source);
            module.ownership_abi_version = 11;
            // V11 and v12 use the same section encoding. A v11 stream retains
            // its original origin when read and reserialized by the new writer.
            let mut old = serialize_qzi_module(&module).unwrap();
            old[4] = 11;
            let decoded = deserialize_qzi_module(&old).unwrap();
            assert_eq!(decoded.ownership_abi_version, 11);
            decoded.validate_current_ownership_abi().expect(source);
            link_qzi_modules(&[decoded]).expect(source);
        }
    }

    #[test]
    fn qzi_v11_opaque_outbound_calls_require_slot_abi_rebuild() {
        let mut base = legacy_abi_library("pub fn answer() i32;");
        base.ownership_abi_version = 11;
        let mut relocated = base.clone();
        relocated.call_relocations.push(QziCallRelocation {
            chunk_index: 0,
            instruction_index: 0,
            symbol: "other.Owner.read".to_string(),
        });
        let mut addressed = base.clone();
        addressed.chunks[0]
            .constants
            .push(ConstPoolEntry::FnAddr("other.Owner.read".to_string()));
        let mut indirect = base.clone();
        indirect.chunks[0]
            .code
            .insert(0, rrr(Opcode::CallReg, 0, 0, 0));
        let mut unavailable = base.clone();
        unavailable.interface.clear();
        unavailable.chunks[0].param_count = 1;
        for module in [relocated, addressed, indirect, unavailable] {
            let error = module.validate_current_ownership_abi().unwrap_err();
            assert!(error.contains("v12 slot-reference receivers"), "{error}");
        }
        // A known internal target preserves the old module's own convention.
        base.call_relocations.push(QziCallRelocation {
            chunk_index: 0,
            instruction_index: 0,
            symbol: base.chunks[0].name.clone(),
        });
        base.validate_current_ownership_abi().unwrap();
    }

    #[test]
    fn qzi_legacy_parameterized_libraries_require_retained_callable_declarations() {
        use crate::bytecode::interface::{QziInterfaceBundle, QziInterfaceModule};
        let interfaces = [
            String::new(),
            toml::to_string(&QziInterfaceBundle {
                heap_fixed_array_refs: false,
                modules: Vec::new(),
            })
            .unwrap(),
            toml::to_string(&QziInterfaceBundle {
                heap_fixed_array_refs: false,
                modules: vec![QziInterfaceModule {
                    name: "old".to_string(),
                    exports: Vec::new(),
                    source: String::new(),
                }],
            })
            .unwrap(),
            toml::to_string(&QziInterfaceBundle {
                heap_fixed_array_refs: false,
                modules: vec![QziInterfaceModule {
                    name: "old".to_string(),
                    exports: vec!["Number".to_string()],
                    source: "pub type Number = i32;".to_string(),
                }],
            })
            .unwrap(),
        ];
        for origin in [10, 11] {
            for interface in &interfaces {
                let mut module = legacy_abi_library("pub fn answer(value: i32) i32;");
                module.ownership_abi_version = origin;
                module.chunks[0].param_count = 1;
                module.interface = interface.clone();
                let encoded = serialize_qzi_module(&module).unwrap();
                let decoded = deserialize_qzi_module(&encoded).unwrap();
                let error = decoded.validate_current_ownership_abi().unwrap_err();
                assert!(
                    error.contains("rebuild this artifact from source"),
                    "{error}"
                );
                assert!(link_qzi_modules(&[decoded]).is_err());
            }
            let mut declared = legacy_abi_library("pub fn answer(value: i32) i32;");
            declared.ownership_abi_version = origin;
            declared.chunks[0].param_count = 1;
            declared.validate_current_ownership_abi().unwrap();
        }
    }

    #[test]
    fn qzi_v11_receiver_origin_survives_namespace_and_reserialization() {
        let mut module = legacy_abi_library("pub fn answer(value: &i32) i32;");
        module.ownership_abi_version = 11;
        module.alias_library_namespace("renamed");
        module.qualify_library_root_symbols();
        let encoded = serialize_qzi_module(&module).unwrap();
        assert_eq!(encoded[4], QZI_MODULE_VERSION);
        let decoded = deserialize_qzi_module(&encoded).unwrap();
        assert_eq!(decoded.ownership_abi_version, 11);
        assert_eq!(decoded.metadata.name, "renamed");
        assert!(decoded.validate_current_ownership_abi().is_err());
        assert!(link_qzi_modules(&[decoded]).is_err());
        let mut tampered = encoded.clone();
        let metadata_offset = u32::from_le_bytes(encoded[11..15].try_into().unwrap()) as usize;
        let metadata_len = u32::from_le_bytes(encoded[15..19].try_into().unwrap()) as usize;
        tampered[metadata_offset + metadata_len - 1] = 12;
        assert!(
            deserialize_qzi_module(&tampered)
                .unwrap_err()
                .contains("ownership envelope does not match")
        );
    }

    #[test]
    fn golden_v11_receiver_requires_source_rebuild_at_current_link_boundary() {
        let bytes = include_bytes!("fixtures/qzi/v11-shared-receiver.qzi");
        assert_eq!(&bytes[..5], b"\0QZI\x0b");
        let module = deserialize_qzi_module(bytes).expect("real v11 receiver fixture must decode");
        assert_eq!(module.ownership_abi_version, 11);
        let receiver = module
            .chunks
            .iter()
            .find(|chunk| chunk.name.ends_with("Counter.read"))
            .unwrap();
        assert!(
            receiver
                .code
                .iter()
                .any(|instruction| instruction.opcode() == Some(Opcode::FieldLoad))
        );
        assert!(
            !receiver
                .code
                .iter()
                .any(|instruction| instruction.opcode() == Some(Opcode::Load)),
            "historical receiver read its raw handle without a slot load"
        );
        let error = module.validate_current_ownership_abi().unwrap_err();
        assert!(
            error.contains("rebuild this artifact from source"),
            "{error}"
        );
        assert!(
            link_qzi_modules(&[module])
                .unwrap_err()
                .contains("v12 slot-reference receivers")
        );
    }

    #[test]
    fn qzi_v12_receiver_contract_roundtrip_is_certified() {
        let mut module = legacy_abi_library(
            "pub struct Owner { value: i32, } impl Owner { pub fn answer(self: &Owner) i32; }",
        );
        module.ownership_abi_version = 12;
        let encoded = serialize_qzi_module(&module).unwrap();
        assert_eq!(encoded[4], QZI_MODULE_VERSION);
        let decoded = deserialize_qzi_module(&encoded).unwrap();
        assert_eq!(decoded.ownership_abi_version, 12);
        assert!(matches!(
            decoded.ownership,
            QziOwnershipArtifact::Certified { .. }
        ));
        decoded.validate_current_ownership_abi().unwrap();
        link_qzi_modules(&[decoded]).unwrap();
    }

    fn vtable_module(caller: &str) -> QziModule {
        let mut chunk = Chunk::new(caller);
        chunk.reg_count = 1;
        let constant = chunk.add_constant(ConstPoolEntry::Vtable(VtableLayout {
            type_name: "library.Counter".into(),
            trait_name: "library.Readable".into(),
            methods: vec!["library.Counter.z".into(), "library.Counter.a".into()],
        }));
        chunk.emit(ri16(Opcode::MovConst, 0, constant));
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        QziModule::from_chunks(vec![chunk])
    }

    #[test]
    fn vtable_layout_roundtrip_binds_content_and_requires_generation_13() {
        let module = vtable_module("main");
        let encoded = serialize_qzi_module(&module).unwrap();
        let decoded = deserialize_qzi_module(&encoded).unwrap();
        assert_eq!(decoded.chunks, module.chunks);
        assert!(matches!(
            decoded.ownership,
            QziOwnershipArtifact::Certified { .. }
        ));
        // Partial cache units can retain descriptors before target chunks exist.
        assert!(
            link_qzi_modules(&[decoded])
                .unwrap_err()
                .contains("unresolved QZI vtable method")
        );
        let mut downgraded = encoded.clone();
        downgraded[4] = 12;
        assert!(
            deserialize_qzi_module(&downgraded)
                .unwrap_err()
                .contains("unknown const tag 8")
        );
        let mut tampered = encoded.clone();
        let pos = tampered
            .windows(b"library.Counter.z".len())
            .position(|bytes| bytes == b"library.Counter.z")
            .unwrap();
        tampered[pos] = b'x';
        assert!(
            deserialize_qzi_module(&tampered)
                .unwrap_err()
                .contains("ownership envelope does not match")
        );
        for end in 0..encoded.len() {
            assert!(
                deserialize_qzi_module(&encoded[..end]).is_err(),
                "prefix {end}"
            );
        }
    }

    #[test]
    fn vtable_linking_resolves_targets_across_modules_and_rejects_conflicts() {
        let left = vtable_module("left");
        let right = vtable_module("right");
        let targets = QziModule::from_chunks(
            ["library.Counter.z", "library.Counter.a"]
                .iter()
                .map(|name| {
                    let mut chunk = Chunk::new(*name);
                    chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
                    chunk
                })
                .collect(),
        );
        let linked = link_qzi_modules(&[left.clone(), right.clone(), targets.clone()]).unwrap();
        assert_eq!(
            super::super::vtable::collect_vtable_layouts(&linked)
                .unwrap()
                .len(),
            1
        );
        let mut conflict = right;
        let ConstPoolEntry::Vtable(layout) = &mut conflict.chunks[0].constants[0] else {
            unreachable!()
        };
        layout.methods.reverse();
        assert!(
            link_qzi_modules(&[left, conflict, targets])
                .unwrap_err()
                .contains("conflicting QZI vtable layouts")
        );
    }

    #[test]
    fn vtable_namespace_rewriting_preserves_order_and_origin() {
        let mut module = vtable_module("factory");
        module.metadata.name = "library".into();
        module.metadata.kind = QziModuleKind::Library;
        module.ownership_abi_version = 12;
        module.chunks.extend(
            ["library.Counter.z", "library.Counter.a"]
                .iter()
                .map(|name| {
                    let mut chunk = Chunk::new(*name);
                    chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
                    chunk
                }),
        );
        module.qualify_library_root_symbols();
        module.alias_library_namespace("renamed");
        let encoded = serialize_qzi_module(&module).unwrap();
        let decoded = deserialize_qzi_module(&encoded).unwrap();
        assert_eq!(decoded.ownership_abi_version, 12);
        assert_eq!(decoded.chunks[0].name, "renamed.factory");
        let ConstPoolEntry::Vtable(layout) = &decoded.chunks[0].constants[0] else {
            unreachable!()
        };
        assert_eq!(layout.type_name, "renamed.Counter");
        assert_eq!(layout.trait_name, "renamed.Readable");
        assert_eq!(layout.methods, ["renamed.Counter.z", "renamed.Counter.a"]);
        link_qzi_modules(&[decoded]).unwrap();
        // A directly named implementation follows the exact root function map.
        let mut root = vtable_module("method");
        root.metadata.name = "library".into();
        root.metadata.kind = QziModuleKind::Library;
        let ConstPoolEntry::Vtable(layout) = &mut root.chunks[0].constants[0] else {
            unreachable!()
        };
        layout.methods = vec!["method".into()];
        root.qualify_library_root_symbols();
        let ConstPoolEntry::Vtable(layout) = &root.chunks[0].constants[0] else {
            unreachable!()
        };
        assert_eq!(layout.methods, ["library.method"]);
        link_qzi_modules(&[root]).unwrap();
    }

    #[test]
    fn legacy_vtable_addresses_decode_but_require_source_rebuild_when_linked() {
        let mut module = vtable_module("main");
        module.ownership_abi_version = 12;
        module.chunks[0].constants[0] =
            ConstPoolEntry::VtableAddr("Counter".into(), "Readable".into());
        let mut encoded = serialize_qzi_module(&module).unwrap();
        encoded[4] = 12;
        let decoded = deserialize_qzi_module(&encoded).unwrap();
        assert!(
            link_qzi_modules(&[decoded])
                .unwrap_err()
                .contains("rebuild this artifact from source")
        );
    }

    #[test]
    fn qzi_current_owned_contract_roundtrip_is_certified() {
        let mut module = legacy_abi_library("pub type Text = String; pub fn answer() Text;");
        module.ownership_abi_version = QZI_MODULE_VERSION;
        module.chunks[0].name = "old.String.free".to_string();
        let decoded = deserialize_qzi_module(&serialize_qzi_module(&module).unwrap()).unwrap();
        assert_eq!(decoded.ownership_abi_version, QZI_MODULE_VERSION);
        assert!(matches!(
            decoded.ownership,
            QziOwnershipArtifact::Certified { .. }
        ));
        decoded.validate_current_ownership_abi().unwrap();
        link_qzi_modules(&[decoded]).unwrap();
    }

    #[test]
    fn emit_and_patch_jump() {
        let mut chunk = Chunk::new("test");
        let jump_idx = chunk.emit_ri16(Opcode::Jmp, 0, 0xFFFF);
        let _ = chunk.emit_rrr(Opcode::Add, 0, 1, 2);
        let target = chunk.len() as u16;
        chunk.patch_jump(jump_idx, target);
        let (_, imm) = chunk.code[jump_idx].ri16();
        assert_eq!(imm, target);
    }

    #[test]
    fn constant_pool_index() {
        let mut chunk = Chunk::new("test");
        let idx = chunk.add_constant(ConstPoolEntry::Int(42));
        assert_eq!(idx, 0);
        assert_eq!(chunk.constants[0], ConstPoolEntry::Int(42));
    }

    #[test]
    fn to_bytes_length() {
        let mut chunk = Chunk::new("test");
        chunk.emit_rrr(Opcode::Add, 0, 1, 2);
        chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
        assert_eq!(chunk.to_bytes().len(), 12); // 2 * 6
    }

    #[test]
    fn current_qzi_preserves_v5_chunk_metadata_bytes_and_globals() {
        let signature = AbiSignature {
            params: vec![AbiType::Float64],
            return_type: AbiType::Float64,
            variadic: false,
        };
        let mut chunk = Chunk::with_params("sin_adapter", 1);
        chunk.reg_count = 1;
        chunk.export = Some(ForeignSymbol {
            symbol: "quazi_sin".to_string(),
            signature: signature.clone(),
        });
        chunk
            .constants
            .push(ConstPoolEntry::ForeignSymbol(ForeignSymbol {
                symbol: "sin".to_string(),
                signature,
            }));
        chunk
            .constants
            .push(ConstPoolEntry::Bytes(vec![0, 0xff, 1]));
        chunk
            .constants
            .push(ConstPoolEntry::ForeignGlobal(ForeignGlobal {
                symbol: "native_counter".to_string(),
                ty: AbiType::Integer {
                    bytes: 4,
                    signed: true,
                },
            }));
        chunk.emit_rrr(Opcode::Ret, 0, 0, 0);

        let encoded = serialize_qzi(&[chunk]).expect("current QZI should encode");
        let decoded = deserialize_qzi(&encoded).expect("current QZI should decode");
        assert_eq!(decoded[0].export.as_ref().unwrap().symbol, "quazi_sin");
        assert!(matches!(
            decoded[0].constants.as_slice(),
            [ConstPoolEntry::ForeignSymbol(symbol), ConstPoolEntry::Bytes(bytes), ConstPoolEntry::ForeignGlobal(global)]
                if symbol.symbol == "sin" && bytes == &[0, 0xff, 1] && global.symbol == "native_counter"
        ));
    }

    #[test]
    fn current_qzi_roundtrips_module_metadata_and_interface() {
        let mut chunk = Chunk::new("math.add");
        chunk.reg_count = 1;
        chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
        let module = QziModule {
            metadata: QziMetadata {
                name: "math".to_string(),
                version: Some("1.2.3".to_string()),
                kind: QziModuleKind::Executable,
                main_takes_args: true,
            },
            interface: "pub fn add(a: i32, b: i32) i32;".to_string(),
            call_relocations: Vec::new(),
            ownership_abi_version: QZI_MODULE_VERSION,
            ownership: Default::default(),
            chunks: vec![chunk],
        };

        let encoded = serialize_qzi_module(&module).expect("serialize current QZI module");
        assert_eq!(encoded[4], QZI_MODULE_VERSION);
        let decoded = deserialize_qzi_module(&encoded).expect("deserialize current QZI module");
        assert_eq!(decoded.metadata, module.metadata);
        assert_eq!(decoded.interface, module.interface);
        assert_eq!(decoded.chunks[0].name, "math.add");
        assert!(matches!(
            &decoded.ownership,
            QziOwnershipArtifact::Certified {
                binding: QziContentBinding { metadata, interface, relocations, bytecode },
                records,
            } if records.len() == 1
                && *metadata != [0; 32]
                && *interface != [0; 32]
                && *relocations != [0; 32]
                && *bytecode != [0; 32]
        ));
    }

    /// A library whose `set` writes through its reference parameter and whose
    /// `relay` reaches that write only through a call.
    fn certified_library() -> QziModule {
        let source = r#"
struct Pair { left: i32, right: i32 }
pub fn set(pair: &Pair!) void { pair.left = 1; }
pub fn relay(pair: &Pair!) void { set(pair); }
pub fn first(pair: &Pair) &i32 { ret &pair.left; }
fn main() i32 {
    var pair = Pair { left: 0, right: 0 };
    relay(&pair!);
    ret *first(&pair);
}
"#;
        let program = crate::parser::Parser::new(crate::lexer::Lexer::new(source).tokenize())
            .parse()
            .unwrap();
        let mut report = crate::semantic::Analyzer::new().analyze_program(&program);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        report.inline_candidates.clear();
        let chunks = crate::bytecode::codegen::Codegen::new(&report)
            .compile_program(&program, &[])
            .unwrap();
        QziModule::from_chunks(chunks)
    }

    fn ownership_section(encoded: &[u8]) -> std::ops::Range<usize> {
        let entry = 7 + 3 * QZI_SECTION_ENTRY_SIZE;
        assert_eq!(encoded[entry], QZI_SECTION_OWNERSHIP);
        let offset = u32::from_le_bytes(encoded[entry + 4..entry + 8].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(encoded[entry + 8..entry + 12].try_into().unwrap()) as usize;
        offset..offset + len
    }

    #[test]
    fn ownership_certificate_records_composed_bytecode_effects() {
        let module = certified_library();
        let encoded = serialize_qzi_module(&module).unwrap();
        let decoded = deserialize_qzi_module(&encoded).unwrap();
        let QziOwnershipArtifact::Certified { records, .. } = &decoded.ownership else {
            panic!("current QZI must be certified: {:?}", decoded.ownership);
        };
        assert_eq!(records.len(), decoded.chunks.len());
        let record = |name: &str| {
            let index = decoded
                .chunks
                .iter()
                .position(|chunk| chunk.name == name)
                .unwrap();
            &records[index]
        };
        // `relay` inherits `set`'s write through its first parameter slot.
        assert_eq!(record("set").writes_through & 1, 1);
        assert_eq!(record("relay").writes_through & 1, 1);
        assert_eq!(record("first").returned & 1, 1);
        assert_eq!(record("first").writes_through, 0);
        assert!(record("relay").is_complete());
        // Re-serializing the decoded module reproduces the same bytes.
        assert_eq!(serialize_qzi_module(&decoded).unwrap(), encoded);
    }

    #[test]
    fn certificate_direct_sets_may_only_overclaim() {
        // D-037 item 5: a record must match the recomputed legacy sets
        // exactly; its direct subsets may claim more (schema 2 records decode
        // with `direct = full`) but never less than the bytecode shows.
        let recomputed = QziOwnershipRecord {
            param_count: 2,
            reads: 0b11,
            writes_through: 0b01,
            returned: 0b10,
            stored: 0b10,
            unknown: 0,
            stored_direct: 0b10,
            returned_direct: 0,
        };
        assert!(recomputed.covers(&recomputed));
        let legacy = QziOwnershipRecord { stored_direct: 0b10, returned_direct: 0b10, ..recomputed.clone() };
        assert!(legacy.covers(&recomputed));
        let understated = QziOwnershipRecord { stored_direct: 0, ..recomputed.clone() };
        assert!(!understated.covers(&recomputed));
        let outside = QziOwnershipRecord { returned_direct: 0b01, ..recomputed.clone() };
        assert!(!outside.covers(&recomputed), "a direct set must stay within its full set");
        let changed = QziOwnershipRecord { stored: 0b11, stored_direct: 0b11, ..recomputed.clone() };
        assert!(!changed.covers(&recomputed));
    }

    #[test]
    fn ownership_certificate_must_match_recomputed_effects() {
        let encoded = serialize_qzi_module(&certified_library()).unwrap();
        let section = ownership_section(&encoded);
        // Clear the first record's set of returned slots: its presence bit
        // goes and the eight bytes after the earlier present sets are removed.
        let records = section.start + 2 + 1 + 4 * 32 + 4;
        let decoded = deserialize_qzi_module(&encoded).unwrap();
        let QziOwnershipArtifact::Certified {
            records: certified, ..
        } = &decoded.ownership
        else {
            panic!("certified");
        };
        let index = certified
            .iter()
            .position(|record| record.returned != 0)
            .unwrap();
        let mut at = records;
        for record in &certified[..index] {
            at += 3 + 8 * record.sets().iter().filter(|set| **set != 0).count();
        }
        let before = certified[index].sets()[..2]
            .iter()
            .filter(|set| **set != 0)
            .count();
        let mut forged = encoded[..at + 2].to_vec();
        forged.push(encoded[at + 2] & !0b100);
        forged.extend_from_slice(&encoded[at + 3..at + 3 + 8 * before]);
        forged.extend_from_slice(&encoded[at + 3 + 8 * (before + 1)..section.end]);
        let length = u32::try_from(section.len() - 8).unwrap().to_le_bytes();
        let entry = 7 + 3 * QZI_SECTION_ENTRY_SIZE;
        forged[entry + 8..entry + 12].copy_from_slice(&length);
        let bytecode_entry = 7 + 4 * QZI_SECTION_ENTRY_SIZE;
        let bytecode_offset = u32::from_le_bytes(
            forged[bytecode_entry + 4..bytecode_entry + 8]
                .try_into()
                .unwrap(),
        ) - 8;
        forged[bytecode_entry + 4..bytecode_entry + 8]
            .copy_from_slice(&bytecode_offset.to_le_bytes());
        forged.extend_from_slice(&encoded[section.end..]);
        let error = deserialize_qzi_module(&forged).expect_err("a forged record must be rejected");
        assert!(error.contains("does not match its bytecode"), "{error}");

        let mut zero = encoded.clone();
        let first_set = at + 3;
        zero[first_set..first_set + 8].fill(0);
        let error =
            deserialize_qzi_module(&zero).expect_err("an empty present set is not canonical");
        assert!(error.contains("non-canonical"), "{error}");

        let mut truncated = encoded[..section.end - 1].to_vec();
        truncated.extend_from_slice(&encoded[section.end..]);
        assert!(deserialize_qzi_module(&truncated).is_err());

        let mut count = encoded.clone();
        let count_at = section.start + 2 + 1 + 4 * 32;
        count[count_at] = count[count_at].wrapping_add(1);
        let error = deserialize_qzi_module(&count).expect_err("record count must match");
        assert!(error.contains("certificate length"), "{error}");
    }

    #[test]
    fn target_projection_keeps_a_recomputed_certificate() {
        let module = certified_library();
        let masks = vec![0b111; module.chunks.len()];
        let qzi = Qzi {
            targets: vec!["linux".into(), "windows".into(), "netbsd".into()],
            module,
            masks,
            interface_overrides: Vec::new(),
        };
        let decoded = decode_qzi(&qzi.encode().unwrap()).unwrap();
        let projected = project_qzi_for_target(decoded, "linux").unwrap();
        let QziOwnershipArtifact::Certified { records, .. } = &projected.ownership else {
            panic!(
                "projection dropped the certificate: {:?}",
                projected.ownership
            );
        };
        assert_eq!(
            *records,
            ownership_records(&projected.chunks, &projected.call_relocations)
        );
        let relay = projected
            .chunks
            .iter()
            .position(|chunk| chunk.name == "relay")
            .unwrap();
        assert_eq!(records[relay].writes_through & 1, 1);
    }

    #[test]
    fn ownership_verification_bounds_bodies_per_name() {
        let chunks: Vec<Chunk> = (0..9)
            .map(|_| {
                let mut chunk = Chunk::new("f");
                chunk.reg_count = 1;
                chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
                chunk
            })
            .collect();
        let records = ownership_records(&chunks, &[]);
        let ownership = QziOwnershipArtifact::Certified {
            binding: QziContentBinding {
                metadata: [0; 32],
                interface: [0; 32],
                relocations: [0; 32],
                bytecode: [0; 32],
            },
            records,
        };
        let error = verify_ownership_certificate(&ownership, &chunks, &[]).unwrap_err();
        assert!(error.contains("more than eight bodies"), "{error}");
        assert!(verify_ownership_certificate(&ownership, &chunks[..0], &[]).is_err());
    }

    #[test]
    fn certified_effects_of_same_named_bodies_combine() {
        let record = |writes_through, param_count| QziOwnershipRecord {
            param_count,
            reads: 0,
            writes_through,
            returned: 0,
            stored: 0,
            unknown: 0,
            stored_direct: 0,
            returned_direct: 0,
        };
        let mut effects = CertifiedEffects::new();
        merge_certified_effect(&mut effects, "dep.f".into(), record(0b01, 2));
        merge_certified_effect(&mut effects, "dep.f".into(), record(0b10, 2));
        assert_eq!(effects["dep.f"], record(0b11, 2));
        // Different slot layouts cannot be combined bit by bit.
        merge_certified_effect(&mut effects, "dep.f".into(), record(0b01, 3));
        assert!(!effects["dep.f"].is_complete());
        // A verified record does not hide an unverified body of the same name.
        merge_certified_effect(&mut effects, "dep.g".into(), record(0, 1));
        merge_certified_effect(&mut effects, "dep.g".into(), QziOwnershipRecord::unverified(1));
        assert!(!effects["dep.g"].is_complete());
    }

    #[test]
    fn qzi_format_20_requires_a_rebuild_for_void_parameters() {
        let mut bytes = Vec::from(QZI_MAGIC.as_slice());
        bytes.push(QZI_ZERO_REGISTER_VOID_VERSION);
        bytes.extend_from_slice(&[0; 40]);
        let error = deserialize_qzi_module(&bytes).expect_err("format 20 is retired");
        assert!(error.contains("`void` parameter"), "{error}");
    }

    #[test]
    fn qzi_format_17_requires_a_rebuild_for_trait_object_destructors() {
        let mut bytes = Vec::from(QZI_MAGIC.as_slice());
        bytes.push(QZI_TWO_WORD_DYN_VERSION);
        bytes.extend_from_slice(&[0; 40]);
        let error = deserialize_qzi_module(&bytes).expect_err("format 17 is retired");
        assert!(error.contains("without a destructor"), "{error}");
    }

    #[test]
    fn qzi_format_16_requires_a_certified_rebuild() {
        let mut bytes = Vec::from(QZI_MAGIC.as_slice());
        bytes.push(QZI_UNCERTIFIED_VERSION);
        bytes.extend_from_slice(&[0; 40]);
        let error = deserialize_qzi_module(&bytes).expect_err("format 16 is retired");
        assert!(error.contains("predates ownership certificates"), "{error}");
    }

    #[test]
    fn qzi_v10_rejects_tampered_or_noncanonical_ownership_envelopes() {
        let module = QziModule {
            metadata: QziMetadata {
                name: "bound".to_string(),
                version: None,
                kind: QziModuleKind::Library,
                main_takes_args: false,
            },
            interface: "pub fn answer() i32;".to_string(),
            call_relocations: Vec::new(),
            ownership_abi_version: QZI_MODULE_VERSION,
            ownership: Default::default(),
            chunks: vec![{
                let mut chunk = Chunk::new("bound.answer");
                chunk.reg_count = 1;
                chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
                chunk
            }],
        };
        let encoded = serialize_qzi_module(&module).expect("serialize bound QZI");

        let interface_entry = 7 + QZI_SECTION_ENTRY_SIZE;
        let interface_offset = u32::from_le_bytes(
            encoded[interface_entry + 4..interface_entry + 8]
                .try_into()
                .unwrap(),
        ) as usize;
        let mut tampered = encoded.clone();
        tampered[interface_offset] ^= 1;
        let error = deserialize_qzi_module(&tampered).expect_err("binding must reject tampering");
        assert!(error.contains("ownership envelope does not match"));

        let ownership_entry = 7 + 3 * QZI_SECTION_ENTRY_SIZE;
        let ownership_offset = u32::from_le_bytes(
            encoded[ownership_entry + 4..ownership_entry + 8]
                .try_into()
                .unwrap(),
        ) as usize;
        let mut malformed = encoded.clone();
        malformed[ownership_offset + 2] = 0;
        let error = deserialize_qzi_module(&malformed)
            .expect_err("unknown ownership envelope state must be rejected");
        assert!(error.contains("unsupported QZI ownership envelope state"));

        for (name, entry) in [("metadata", 0usize), ("relocations", 2usize)] {
            let directory = 7 + entry * QZI_SECTION_ENTRY_SIZE;
            let offset =
                u32::from_le_bytes(encoded[directory + 4..directory + 8].try_into().unwrap())
                    as usize;
            let mut tampered = encoded.clone();
            tampered[offset] ^= 1;
            let error = deserialize_qzi_module(&tampered)
                .expect_err(&format!("binding must reject {name} tampering"));
            assert!(
                error.contains("ownership envelope does not match"),
                "{error}"
            );
        }

        let relocation_entry = 7 + 2 * QZI_SECTION_ENTRY_SIZE;
        let mut reordered = encoded.clone();
        let relocation =
            reordered[relocation_entry..relocation_entry + QZI_SECTION_ENTRY_SIZE].to_vec();
        let ownership =
            reordered[ownership_entry..ownership_entry + QZI_SECTION_ENTRY_SIZE].to_vec();
        reordered[relocation_entry..relocation_entry + QZI_SECTION_ENTRY_SIZE]
            .copy_from_slice(&ownership);
        reordered[ownership_entry..ownership_entry + QZI_SECTION_ENTRY_SIZE]
            .copy_from_slice(&relocation);
        let error = deserialize_qzi_module(&reordered)
            .expect_err("v10 ownership section order must be canonical");
        assert!(error.contains("canonical ownership-envelope order"));

        let mut missing = qzi_v9_fixture(
            &serialize_qzi_module(&module).expect("serialize missing-envelope fixture"),
        );
        missing[4] = QZI_MODULE_VERSION;
        let error =
            deserialize_qzi_module(&missing).expect_err("v10 must require its ownership envelope");
        assert!(error.contains("ownership envelope is missing"));
    }

    #[test]
    fn qzi_v9_decodes_as_an_ownership_legacy_artifact() {
        let bytes = qzi_v9_fixture(&serialize_qzi(&[Chunk::new("legacy")]).unwrap());
        let module = deserialize_qzi_module(&bytes).expect("decode v9 compatibility fixture");
        assert_eq!(module.ownership, QziOwnershipArtifact::LegacyAbsent);
    }

    #[test]
    fn current_qzi_reader_accepts_v6_sectioned_modules() {
        let mut chunk = Chunk::new("main");
        chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
        let mut encoded = qzi_v9_fixture(&serialize_qzi(&[chunk]).expect("serialize current QZI"));
        encoded[4] = 6;

        let decoded = deserialize_qzi(&encoded).expect("read QZI v6 module");
        assert_eq!(decoded[0].name, "main");
    }

    #[test]
    fn qzi_v6_function_values_require_an_ownership_rebuild() {
        let mut chunk = Chunk::new("__quazi_fwd_one");
        chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
        let mut encoded = qzi_v9_fixture(&serialize_qzi(&[chunk]).expect("serialize current QZI"));
        encoded[4] = 6;

        let error = deserialize_qzi(&encoded)
            .expect_err("pre-ownership function values must require a source rebuild");
        assert!(error.contains("before affine closure ownership"));
        assert!(error.contains("rebuild this dependency with QZI v7"));
    }

    #[test]
    fn qzi_v6_public_function_value_contracts_require_rebuild() {
        let mut chunk = Chunk::new("legacy.consume");
        chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
        let interface = toml::to_string(&crate::bytecode::interface::QziInterfaceBundle {
            heap_fixed_array_refs: false,
            modules: vec![crate::bytecode::interface::QziInterfaceModule {
                name: "legacy".to_string(),
                exports: vec!["consume".to_string()],
                source: "pub fn consume(callback: fn() i32) void;\n".to_string(),
            }],
        })
        .expect("serialize legacy interface");
        let module = QziModule {
            metadata: QziMetadata {
                name: "legacy".to_string(),
                version: Some("1.0.0".to_string()),
                kind: QziModuleKind::Library,
                main_takes_args: false,
            },
            interface,
            call_relocations: Vec::new(),
            ownership_abi_version: QZI_MODULE_VERSION,
            ownership: Default::default(),
            chunks: vec![chunk],
        };
        let mut encoded =
            qzi_v9_fixture(&serialize_qzi_module(&module).expect("serialize sectioned module"));
        encoded[4] = 6;

        let error = deserialize_qzi_module(&encoded)
            .expect_err("pre-ownership callable API must require a source rebuild");
        assert!(error.contains("public interface uses function values"));
        assert!(error.contains("rebuild this dependency with QZI v7"));
    }

    #[test]
    fn qzi_v1_requires_source_rebuild_instead_of_guessing_frame_metadata() {
        let bytes = [0, b'Q', b'Z', b'I', 1, 0, 0, 0, 0];
        let error = deserialize_qzi_module(&bytes)
            .expect_err("v1 omitted frame metadata and must fail explicitly");
        assert!(error.contains("omitted parameter and register-frame metadata"));
        assert!(error.contains("rebuild the artifact from source"));
    }

    #[test]
    fn qzi_v6_trait_interfaces_with_parameters_require_rebuild() {
        let mut chunk = Chunk::new("main");
        chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
        let interface = toml::to_string(&crate::bytecode::interface::QziInterfaceBundle {
            heap_fixed_array_refs: false,
            modules: vec![crate::bytecode::interface::QziInterfaceModule {
                name: "legacy".to_string(),
                exports: vec!["Write".to_string()],
                // QZI v6 rendered every trait parameter as argN, losing the
                // distinction between an explicit `self` receiver and an
                // ordinary first argument.
                source: "pub trait Write { fn write(arg0: Self, arg1: str) void; }\n".to_string(),
            }],
        })
        .expect("serialize legacy interface");
        let module = QziModule {
            metadata: QziMetadata {
                name: "legacy".to_string(),
                version: Some("1.0.0".to_string()),
                kind: QziModuleKind::Library,
                main_takes_args: false,
            },
            interface,
            call_relocations: Vec::new(),
            ownership_abi_version: QZI_MODULE_VERSION,
            ownership: Default::default(),
            chunks: vec![chunk],
        };
        let mut encoded =
            qzi_v9_fixture(&serialize_qzi_module(&module).expect("serialize sectioned module"));
        encoded[4] = 6;

        let error = deserialize_qzi_module(&encoded)
            .expect_err("ambiguous v6 trait receiver metadata must not be guessed");
        assert!(error.contains("do not preserve explicit receiver names safely"));
        assert!(error.contains("rebuild this dependency with QZI v7"));
    }

    #[test]
    fn qzi_v6_public_runtime_any_interfaces_require_rebuild() {
        let mut chunk = Chunk::new("legacy.erase");
        chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
        let interface = toml::to_string(&crate::bytecode::interface::QziInterfaceBundle {
            heap_fixed_array_refs: false,
            modules: vec![crate::bytecode::interface::QziInterfaceModule {
                name: "legacy".to_string(),
                exports: vec!["erase".to_string()],
                source: "pub fn erase(value: any) any;\n".to_string(),
            }],
        })
        .expect("serialize legacy interface");
        let module = QziModule {
            metadata: QziMetadata {
                name: "legacy".to_string(),
                version: Some("1.0.0".to_string()),
                kind: QziModuleKind::Library,
                main_takes_args: false,
            },
            interface,
            call_relocations: Vec::new(),
            ownership_abi_version: QZI_MODULE_VERSION,
            ownership: Default::default(),
            chunks: vec![chunk],
        };
        let mut encoded =
            qzi_v9_fixture(&serialize_qzi_module(&module).expect("serialize sectioned module"));
        encoded[4] = 6;

        let error = deserialize_qzi_module(&encoded)
            .expect_err("v6 runtime-any interfaces must not enter semantic analysis");
        assert!(error.contains("runtime `any`, which has no portable representation"));
        assert!(error.contains("rebuild this dependency with QZI v7"));
    }

    #[test]
    fn current_qzi_roundtrips_unsigned_flags_and_v6_rejects_them() {
        let mut chunk = Chunk::with_params("divide", 2);
        chunk.reg_count = 3;
        let mut division = crate::bytecode::instruction::rrr(Opcode::Div, 2, 0, 1);
        division.flags |= crate::bytecode::instruction::UNSIGNED_FLAG;
        chunk.emit(division);
        chunk.emit_rrr(Opcode::Ret, 2, 0, 0);
        let encoded = serialize_qzi(&[chunk]).expect("serialize current QZI unsigned division");

        let decoded = deserialize_qzi(&encoded).expect("read current QZI unsigned division");
        assert_ne!(
            decoded[0].code[0].flags & crate::bytecode::instruction::UNSIGNED_FLAG,
            0
        );

        let mut downgraded = qzi_v9_fixture(&encoded);
        downgraded[4] = 6;
        let error = deserialize_qzi(&downgraded).expect_err("v6 must reject v7 flags");
        assert!(error.contains("v7 unsigned-integer instruction flags"));
    }

    #[test]
    fn qzi_v6_rejects_v7_checked_indexing_instructions() {
        for instruction in [
            crate::bytecode::instruction::rrr(Opcode::Trap, 0, 0, 0),
            crate::bytecode::instruction::mem_lea_block(0, 1, 0, 1),
        ] {
            let mut chunk = Chunk::new("checked");
            chunk.reg_count = 2;
            chunk.emit(instruction);
            chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
            let mut encoded =
                qzi_v9_fixture(&serialize_qzi(&[chunk]).expect("serialize current QZI"));
            encoded[4] = 6;
            let error = deserialize_qzi(&encoded).expect_err("v6 must reject v7 safety data");
            assert!(error.contains("v7 safety"));
        }
    }

    #[test]
    fn qzi_linker_resolves_symbolic_calls_between_modules() {
        let mut main = Chunk::new("main");
        main.reg_count = 1;
        main.emit_ri16(Opcode::CallIdx, 0, 0);
        main.emit_rrr(Opcode::Ret, 0, 0, 0);
        let app = QziModule {
            metadata: QziMetadata {
                name: "app".to_string(),
                version: None,
                kind: QziModuleKind::Executable,
                main_takes_args: false,
            },
            interface: String::new(),
            call_relocations: vec![QziCallRelocation {
                chunk_index: 0,
                instruction_index: 0,
                symbol: "math.add".to_string(),
            }],
            ownership_abi_version: QZI_MODULE_VERSION,
            ownership: Default::default(),
            chunks: vec![main],
        };
        let mut add = Chunk::new("math.add");
        add.reg_count = 1;
        add.emit_rrr(Opcode::Ret, 0, 0, 0);
        let math = QziModule {
            metadata: QziMetadata {
                name: "math".to_string(),
                version: None,
                kind: QziModuleKind::Library,
                main_takes_args: false,
            },
            interface: String::new(),
            call_relocations: Vec::new(),
            ownership_abi_version: QZI_MODULE_VERSION,
            ownership: Default::default(),
            chunks: vec![add],
        };

        let linked = link_qzi_modules(&[app, math]).expect("link QZI modules");
        assert_eq!(linked[0].code[0].ri16().1, 1);
    }

    #[test]
    fn qzi_linker_deduplicates_equivalent_dependency_chunks() {
        let ret_chunk = |name: &str| {
            let mut chunk = Chunk::new(name);
            chunk.reg_count = 1;
            chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
            chunk
        };
        let mut main = Chunk::new("main");
        main.reg_count = 1;
        main.emit_ri16(Opcode::CallIdx, 0, 1);
        main.emit_rrr(Opcode::Ret, 0, 0, 0);
        let mut shared_from_app = Chunk::new("std.shared");
        shared_from_app.reg_count = 1;
        shared_from_app.emit_ri16(Opcode::CallIdx, 0, 2);
        shared_from_app.emit_rrr(Opcode::Ret, 0, 0, 0);
        let mut shared_from_library = shared_from_app.clone();
        shared_from_library.code[0] = ri16(Opcode::CallIdx, 0, 1);

        let app = QziModule::from_chunks(vec![main, shared_from_app, ret_chunk("std.helper")]);
        let library = QziModule::from_chunks(vec![shared_from_library, ret_chunk("std.helper")]);
        let linked = link_qzi_modules(&[app, library]).expect("deduplicate shared chunks");
        assert_eq!(linked.len(), 3);
        assert_eq!(linked[0].code[0].ri16().1, 1);
        assert_eq!(linked[1].code[0].ri16().1, 2);
    }

    #[test]
    fn qzi_rejects_unknown_opcodes_and_trailing_bytes() {
        let mut chunk = Chunk::new("main");
        chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
        let encoded = serialize_qzi(&[chunk]).expect("valid QZI should encode");

        let mut unknown_opcode = encoded.clone();
        let instruction_start = unknown_opcode.len() - 6;
        unknown_opcode[instruction_start] = 0xff;
        assert!(deserialize_qzi(&unknown_opcode).is_err());

        let mut trailing = encoded;
        trailing.push(0);
        assert!(deserialize_qzi(&trailing).is_err());
    }

    #[test]
    fn qzi_rejects_registers_outside_the_declared_frame() {
        let mut chunk = Chunk::new("bad");
        chunk.reg_count = 1;
        chunk.emit_rrr(Opcode::Add, 0, 0, 1);
        chunk.emit_rrr(Opcode::Ret, 0, 0, 0);
        let error = serialize_qzi(&[chunk]).expect_err("invalid frame must be rejected");
        assert!(error.contains("outside the declared frame"));
    }

    #[test]
    fn qzi_rejects_wrapping_contiguous_register_blocks() {
        let mut chunk = Chunk::new("bad_block");
        chunk.reg_count = u8::MAX;
        chunk.emit(crate::bytecode::instruction::mem_lea_block(250, 0, 0, 10));
        let error = serialize_qzi(&[chunk]).expect_err("wrapping block must be rejected");
        assert!(error.contains("wraps past r255"));
    }

    #[test]
    fn qzi_rejects_zero_stride_checked_contiguous_element_addresses() {
        let mut chunk = Chunk::new("bad_checked_address");
        chunk.reg_count = 4;
        chunk.emit(Instruction::new(
            Opcode::ContiguousElementAddr,
            [0, 1, 2, 3],
            0,
        ));
        let error = serialize_qzi(&[chunk]).expect_err("zero stride must be rejected");
        assert!(error.contains("zero slot stride"));
    }

    #[test]
    fn qzi_rejects_missing_address_taken_register_metadata() {
        let mut chunk = Chunk::new("borrow");
        chunk.reg_count = 2;
        chunk.emit(ri16(Opcode::MovI, 0, 7));
        chunk.emit(crate::bytecode::instruction::mem_lea_block(0, 1, 0, 1));
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        let mut encoded = serialize_qzi(&[chunk]).expect("explicit Lea metadata is valid");
        let encoded_lea = [Opcode::Lea as u8, 1, 0, 0, 0, 1];
        let offset = encoded
            .windows(encoded_lea.len())
            .position(|window| window == encoded_lea)
            .expect("serialized Lea instruction");
        encoded[offset + 5] = 0;

        let error = deserialize_qzi_module(&encoded)
            .expect_err("tampered bytecode must invalidate the ownership envelope");
        assert!(error.contains("ownership envelope does not match"));
        assert!(error.contains("rebuild the artifact from source"));
    }

    #[test]
    fn legacy_qzi_rejects_missing_address_taken_register_metadata() {
        let mut chunk = Chunk::new("borrow");
        chunk.reg_count = 2;
        chunk.emit(ri16(Opcode::MovI, 0, 7));
        chunk.emit(crate::bytecode::instruction::mem_lea_block(0, 1, 0, 1));
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        let mut encoded = serialize_qzi_legacy(&[chunk]).expect("valid legacy QZI");
        let encoded_lea = [Opcode::Lea as u8, 1, 0, 0, 0, 1];
        let offset = encoded
            .windows(encoded_lea.len())
            .position(|window| window == encoded_lea)
            .expect("serialized Lea instruction");
        encoded[offset + 5] = 0;

        let error = deserialize_qzi_module(&encoded)
            .expect_err("legacy implicit address metadata must require a source rebuild");
        assert!(error.contains("QZI v5"));
        assert!(error.contains("without address-taken register metadata"));
    }

    fn floating_power_chunk(flags: u8) -> Chunk {
        let mut chunk = Chunk::new("power");
        chunk.param_count = 2;
        chunk.reg_count = 3;
        let mut power = rrr(Opcode::Pow, 2, 0, 1);
        power.flags = flags;
        chunk.emit(power);
        chunk.emit(rrr(Opcode::Ret, 2, 0, 0));
        chunk
    }

    #[test]
    fn qzi_typed_floating_power_roundtrips_all_operand_representations() {
        // f64/signed, f64/unsigned, signed/f64, unsigned/f64, f64/f64.
        for flags in [0x03, 0x13, 0x09, 0x0d, 0x0b] {
            let chunk = floating_power_chunk(flags);
            let encoded = serialize_qzi(std::slice::from_ref(&chunk)).unwrap();
            assert_eq!(encoded[4], 14);
            let decoded = deserialize_qzi_module(&encoded).unwrap();
            assert_eq!(decoded.chunks[0].code, chunk.code);
            assert!(matches!(
                decoded.ownership,
                QziOwnershipArtifact::Certified { .. }
            ));
        }
    }

    #[test]
    fn qzi_power_rejects_untyped_and_malformed_flags_on_write_and_read() {
        for flags in 0..=u8::MAX {
            if [0x03, 0x13, 0x09, 0x0d, 0x0b].contains(&flags) {
                continue;
            }
            let error = serialize_qzi(&[floating_power_chunk(flags)]).unwrap_err();
            assert!(
                error.contains("typed floating operand flags"),
                "{flags:#x}: {error}"
            );
            assert!(error.contains("rebuild this artifact from source"));

            // Legacy payloads have no content envelope. Changing their actual
            // instruction bytes reaches reader validation, rather than failing
            // only the current container's content digest.
            let mut encoded = serialize_qzi_legacy(&[floating_power_chunk(0x03)]).unwrap();
            let instruction = [Opcode::Pow as u8, 2, 0, 1, 0, 0x03];
            let offset = encoded
                .windows(Instruction::SIZE)
                .position(|window| window == instruction)
                .unwrap();
            encoded[offset + 5] = flags;
            let error = deserialize_qzi_module(&encoded).unwrap_err();
            assert!(
                error.contains("typed floating operand flags"),
                "{flags:#x}: {error}"
            );
            assert!(error.contains("rebuild this artifact from source"));
        }
    }

    #[test]
    fn qzi_pre_v14_power_requires_source_rebuild_even_with_new_flags() {
        let mut encoded = serialize_qzi(&[floating_power_chunk(0x03)]).unwrap();
        encoded[4] = 13;
        let error = deserialize_qzi_module(&encoded).unwrap_err();
        assert!(error.contains("QZI v13 Power"), "{error}");
        assert!(error.contains("rebuild this artifact from source"));
    }

    #[test]
    fn qzi_v13_without_power_preserves_ownership_origin_on_migration() {
        let mut chunk = Chunk::new("answer");
        chunk.reg_count = 1;
        chunk.emit(ri16(Opcode::MovI, 0, 42));
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
        let mut module = QziModule::from_chunks(vec![chunk]);
        module.ownership_abi_version = 13;
        let mut encoded = serialize_qzi_module(&module).unwrap();
        // V13 and V14 share the section and chunk layouts. The difference is
        // the interpretation of Pow, absent in this compatible scalar module.
        encoded[4] = 13;
        let decoded = deserialize_qzi_module(&encoded).unwrap();
        assert_eq!(decoded.ownership_abi_version, 13);
        decoded.validate_current_ownership_abi().unwrap();
        let migrated = serialize_qzi_module(&decoded).unwrap();
        assert_eq!(migrated[4], 14);
        let restored = deserialize_qzi_module(&migrated).unwrap();
        assert_eq!(restored.ownership_abi_version, 13);
        assert!(matches!(
            restored.ownership,
            QziOwnershipArtifact::Certified { .. }
        ));
    }

    #[test]
    fn qzi_rejects_impossible_chunk_counts_before_allocating() {
        let mut encoded = Vec::from(QZI_MAGIC.as_slice());
        encoded.push(QZI_MODULE_VERSION);
        encoded.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(deserialize_qzi(&encoded).is_err());
    }

    #[test]
    fn qzi_rejects_a_constant_pool_that_overflowed_during_codegen() {
        let mut chunk = Chunk::new("overflowed");
        chunk.constant_pool_overflowed = true;
        let error = serialize_qzi(&[chunk]).expect_err("overflow must not be serialized");
        assert!(error.contains("constant-pool limit"));
    }

    #[test]
    fn qzi_rejects_opcode_metadata_with_the_wrong_constant_kind() {
        let mut external = Chunk::new("bad_external");
        external.reg_count = 1;
        external.constants.push(ConstPoolEntry::Int(7));
        external.emit_ri16(Opcode::CallExt, 0, 0);
        external.emit_rrr(Opcode::Ret, 0, 0, 0);
        let error = serialize_qzi(&[external]).expect_err("CallExt metadata must be validated");
        assert!(error.contains("wrong constant-pool kind"));

        let mut syscall = Chunk::new("bad_syscall");
        syscall.reg_count = 1;
        syscall.constants.push(ConstPoolEntry::Int(-1));
        syscall.emit_ri16(Opcode::Syscall, 0, 0);
        syscall.emit_rrr(Opcode::Ret, 0, 0, 0);
        let error = serialize_qzi(&[syscall]).expect_err("syscall metadata must be validated");
        assert!(error.contains("non-negative number"));
    }

    // --- Historical golden fixtures ------------------------------------
    // Immutable artifacts produced by historical compiler writers (provenance
    // and regeneration instructions: fixtures/qzi/README.md). They lock the
    // documented compatible-QZI v2-v6 reading paths against real evidence
    // instead of synthetic header edits.

    const GOLDEN_V2_MAIN: &[u8] = include_bytes!("fixtures/qzi/v2/main.qzi");
    const GOLDEN_V2_LEA: &[u8] = include_bytes!("fixtures/qzi/v2/lea.qzi");
    const GOLDEN_V3_MAIN: &[u8] = include_bytes!("fixtures/qzi/v3/main.qzi");
    const GOLDEN_V3_LEA: &[u8] = include_bytes!("fixtures/qzi/v3/lea.qzi");
    const GOLDEN_V3_FFI: &[u8] = include_bytes!("fixtures/qzi/v3/ffi.qzi");
    const GOLDEN_V4_MAIN: &[u8] = include_bytes!("fixtures/qzi/v4/main.qzi");
    const GOLDEN_V4_LEA: &[u8] = include_bytes!("fixtures/qzi/v4/lea.qzi");
    const GOLDEN_V4_FFI: &[u8] = include_bytes!("fixtures/qzi/v4/ffi.qzi");
    const GOLDEN_V5_MAIN: &[u8] = include_bytes!("fixtures/qzi/v5/main.qzi");
    const GOLDEN_V5_LEA: &[u8] = include_bytes!("fixtures/qzi/v5/lea.qzi");
    const GOLDEN_V5_FFI: &[u8] = include_bytes!("fixtures/qzi/v5/ffi.qzi");
    const GOLDEN_V6_MAIN: &[u8] = include_bytes!("fixtures/qzi/v6/main.qzi");
    const GOLDEN_V6_LEA: &[u8] = include_bytes!("fixtures/qzi/v6/lea.qzi");
    const GOLDEN_V6_FFI: &[u8] = include_bytes!("fixtures/qzi/v6/ffi.qzi");
    const GOLDEN_V6_LIB: &[u8] = include_bytes!("fixtures/qzi/v6/lib.qzi");

    fn golden_chunk_names(module: &QziModule) -> Vec<&str> {
        module
            .chunks
            .iter()
            .map(|chunk| chunk.name.as_str())
            .collect()
    }

    fn golden_has_foreign_symbol(module: &QziModule, symbol: &str) -> bool {
        module.chunks.iter().any(|chunk| {
            chunk.constants.iter().any(
                |constant| matches!(constant, ConstPoolEntry::ForeignSymbol(foreign) if foreign.symbol == symbol),
            )
        })
    }

    #[test]
    fn golden_v2_main_decodes_with_synthesized_metadata() {
        let module = deserialize_qzi_module(GOLDEN_V2_MAIN).expect("v2 main should decode");
        assert_eq!(module.metadata.kind, QziModuleKind::Executable);
        assert!(module.metadata.name.is_empty());
        assert!(module.metadata.version.is_none());
        assert!(module.interface.is_empty());
        let names = golden_chunk_names(&module);
        for expected in ["main", "unwrap_or", "Pair.new", "Pair.sum", "identity<i32>"] {
            assert!(names.contains(&expected), "missing v2 chunk `{expected}`");
        }
        assert!(module.chunks.iter().any(|chunk| {
            chunk.constants.iter().any(
                |constant| matches!(constant, ConstPoolEntry::Str(value) if value == "qzi-golden-v2"),
            )
        }));
        assert!(!module.call_relocations.is_empty());
    }

    #[test]
    fn golden_legacy_main_artifacts_decode() {
        for (version, bytes) in [
            (3, GOLDEN_V3_MAIN),
            (4, GOLDEN_V4_MAIN),
            (5, GOLDEN_V5_MAIN),
        ] {
            let module = deserialize_qzi_module(bytes)
                .unwrap_or_else(|error| panic!("v{version} main should decode: {error}"));
            assert_eq!(module.metadata.kind, QziModuleKind::Executable);
            assert!(golden_chunk_names(&module).contains(&"main"));
        }
        for (version, bytes) in [(4, GOLDEN_V4_MAIN), (5, GOLDEN_V5_MAIN)] {
            let module = deserialize_qzi_module(bytes).expect("byte-string fixture decodes");
            assert!(
                module.chunks.iter().any(|chunk| {
                    chunk
                        .constants
                        .iter()
                        .any(|constant| matches!(constant, ConstPoolEntry::Bytes(_)))
                }),
                "v{version} main should carry a Bytes constant"
            );
        }
    }

    #[test]
    fn golden_v3_ffi_keeps_legacy_string_call_metadata() {
        // Authentic v3 behavior: @api symbols are plain `Str` constants (the
        // `ForeignSymbol` ABI metadata arrived with v4) and @export names are
        // not persisted at all. The backend retains a scalar-only legacy
        // `CallExt` lowering for these artifacts, matching v3's scalar/pointer
        // FFI phase.
        let module = deserialize_qzi_module(GOLDEN_V3_FFI).expect("v3 ffi should decode");
        assert!(module.chunks.iter().any(|chunk| {
            chunk.constants.iter().any(
                |constant| matches!(constant, ConstPoolEntry::Str(value) if value == "qzi_golden_ext"),
            )
        }));
        assert!(module.chunks.iter().all(|chunk| {
            chunk
                .constants
                .iter()
                .all(|constant| !matches!(constant, ConstPoolEntry::ForeignSymbol(_)))
        }));
        assert!(module.chunks.iter().all(|chunk| chunk.export.is_none()));
    }

    #[test]
    fn golden_v4_ffi_preserves_export_metadata() {
        let module = deserialize_qzi_module(GOLDEN_V4_FFI).expect("v4 ffi should decode");
        assert!(golden_has_foreign_symbol(&module, "qzi_golden_ext"));
        assert!(golden_chunk_names(&module).contains(&"__quazi_export_adapter_sum_scalars_3"));
        assert!(module.chunks.iter().any(|chunk| {
            matches!(&chunk.export, Some(export) if export.symbol == "quazi_golden_sum")
        }));
    }

    #[test]
    fn golden_v5_ffi_preserves_foreign_globals() {
        let module = deserialize_qzi_module(GOLDEN_V5_FFI).expect("v5 ffi should decode");
        assert!(module.chunks.iter().any(|chunk| {
            chunk.constants.iter().any(
                |constant| matches!(constant, ConstPoolEntry::ForeignGlobal(global) if global.symbol == "qzi_golden_counter"),
            )
        }));
    }

    #[test]
    fn golden_v6_executables_decode_through_the_sectioned_reader() {
        for bytes in [GOLDEN_V6_MAIN, GOLDEN_V6_FFI] {
            let module = deserialize_qzi_module(bytes).expect("v6 executable should decode");
            assert_eq!(module.metadata.kind, QziModuleKind::Executable);
            assert!(golden_chunk_names(&module).contains(&"main"));
            assert!(!module.call_relocations.is_empty());
        }
    }

    #[test]
    fn golden_v6_library_decodes_metadata_interface_and_relocations() {
        let module = deserialize_qzi_module(GOLDEN_V6_LIB).expect("v6 library should decode");
        assert_eq!(module.metadata.name, "goldenlib");
        assert_eq!(module.metadata.version.as_deref(), Some("0.1.0"));
        assert_eq!(module.metadata.kind, QziModuleKind::Library);
        assert!(module.interface.contains("pub fn add(a: i64, b: i64) i64;"));
        assert!(golden_chunk_names(&module).contains(&"goldenlib.demo"));
        // The v6 writer inlined and tree-shook every callee, so this artifact's
        // relocation section is legitimately empty; non-empty relocations are
        // covered by the v6 executable fixtures above.
        assert!(
            module
                .call_relocations
                .iter()
                .all(|relocation| (relocation.chunk_index as usize) < module.chunks.len())
        );
    }

    #[test]
    fn golden_legacy_lea_artifacts_require_a_source_rebuild() {
        for (version, bytes) in [
            (2, GOLDEN_V2_LEA),
            (3, GOLDEN_V3_LEA),
            (4, GOLDEN_V4_LEA),
            (5, GOLDEN_V5_LEA),
            (6, GOLDEN_V6_LEA),
        ] {
            let error = deserialize_qzi_module(bytes)
                .expect_err("legacy implicit address metadata must be rejected");
            assert!(
                error.contains("without address-taken register metadata"),
                "v{version} lea fixture failed with an unexpected error: {error}"
            );
            assert!(error.contains(&format!("QZI v{version}")));
        }
    }
}
