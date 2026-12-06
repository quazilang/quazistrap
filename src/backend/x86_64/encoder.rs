// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

// QZI → x86-64 binary encoding via iced-x86 CodeAssembler.
//
// Relocation strategy:
//   - Cross-function calls (CallIdx, CallExt, string ops) emit `call fn_start` as
//     a dummy near-relative call (E8 rel32). After assembly, we zero the 4-byte
//     displacement and record a PLT32 relocation pointing to the real target.
//   - RIP-relative data loads (MovConst/Str, PrimToStr) emit `lea reg, [rip+fn_start]`
//     as dummy. After assembly, we zero the 4-byte displacement and record a PC32
//     relocation pointing to the real data symbol.
//   - Local jumps within the function use iced-x86 labels directly.

use std::collections::HashMap;

use iced_x86::code_asm::*;
#[path = "float_power.rs"]
mod float_power;
#[path = "numeric_cast.rs"]
mod numeric_cast;

use crate::abi::{AbiSignature, AbiType, ForeignSymbol};
use crate::backend::{BackendError, TargetSpec, target::Abi};
use crate::bytecode::{Chunk, ConstPoolEntry, Opcode, instruction::MemWidth};

use super::relocations::{PendingReloc, RelocKind};
use super::sysv_abi::{EightbyteClass, TypeClass, classify};

// ── Calling-convention register tables ──────────────────────────────────────

const SYSV_REGS: [AsmRegister64; 6] = [rdi, rsi, rdx, rcx, r8, r9];
const SYSV_XMM_REGS: [AsmRegisterXmm; 8] = [xmm0, xmm1, xmm2, xmm3, xmm4, xmm5, xmm6, xmm7];
const SYSCALL_REGS: [AsmRegister64; 6] = [rdi, rsi, rdx, r10, r8, r9];
// Win64: first 4 integer args in rcx/rdx/r8/r9; args 5-6 on stack.
const WIN64_REGS: [AsmRegister64; 4] = [rcx, rdx, r8, r9];
const WIN64_XMM_REGS: [AsmRegisterXmm; 4] = [xmm0, xmm1, xmm2, xmm3];

// ── helpers ──────────────────────────────────────────────────────────────────

/// The frame's cleanup-pad slot (D-041): the address of the landing pad that
/// destroys this frame's live locals during an isolated panic, or 0.
pub(crate) const PAD_SLOT_DISP: i32 = -8;

thread_local! {
    /// Bytes below `rbp` before the first register slot: 8 (the pad slot)
    /// while encoding a program with cleanup pads, else 0. Set per function
    /// by `FnEncoder::encode`.
    static REGISTER_BASE: std::cell::Cell<i32> = const { std::cell::Cell::new(8) };
}

/// The first 4 bytes of every cleanup pad: `nop dword [rax+0x51]` ("Q").
/// The unwinder trusts a frame's pad slot only when the address it holds
/// starts with them.
pub(crate) const PAD_MAGIC: [u8; 4] = [0x0F, 0x1F, 0x40, 0x51];

/// Displacement of QZI register N from `rbp`.
fn slot_disp(reg: u8) -> i32 {
    -(REGISTER_BASE.with(std::cell::Cell::get) + (reg as i32 + 1) * 8)
}

/// QZI register N → `qword ptr [rbp - base - (N+1)*8]` (base: the pad slot, if any).
fn slot(reg: u8) -> AsmMemoryOperand {
    qword_ptr(rbp + slot_disp(reg))
}

fn round_to_16(n: usize) -> usize {
    (n + 15) & !15
}

fn round_to_8(n: usize) -> usize {
    (n + 7) & !7
}

#[derive(Debug, Clone)]
enum SysvPiece {
    Gp(usize),
    Sse(usize),
}

#[derive(Debug, Clone)]
enum SysvArgLocation {
    Registers(Vec<SysvPiece>),
    Stack { offset: usize },
}

#[derive(Debug)]
struct SysvCallPlan {
    args: Vec<SysvArgLocation>,
    stack_size: usize,
    sse_used: usize,
}

fn plan_sysv_call(signature: &AbiSignature) -> SysvCallPlan {
    let return_in_memory = matches!(classify(&signature.return_type), TypeClass::Memory);
    let mut gp = usize::from(return_in_memory);
    let mut sse = 0usize;
    let mut stack_size = 0usize;
    let mut args = Vec::with_capacity(signature.params.len());

    for ty in &signature.params {
        let classification = classify(ty);
        let TypeClass::Registers(classes) = &classification else {
            let offset = stack_size;
            stack_size += round_to_8(ty.size());
            args.push(SysvArgLocation::Stack { offset });
            continue;
        };
        let needed_gp = classes
            .iter()
            .filter(|class| **class == EightbyteClass::Integer)
            .count();
        let needed_sse = classes.len() - needed_gp;
        if gp + needed_gp > SYSV_REGS.len() || sse + needed_sse > SYSV_XMM_REGS.len() {
            let offset = stack_size;
            stack_size += round_to_8(ty.size());
            args.push(SysvArgLocation::Stack { offset });
            continue;
        }
        let mut pieces = Vec::with_capacity(classes.len());
        for class in classes {
            match class {
                EightbyteClass::Integer => {
                    pieces.push(SysvPiece::Gp(gp));
                    gp += 1;
                }
                EightbyteClass::Sse => {
                    pieces.push(SysvPiece::Sse(sse));
                    sse += 1;
                }
            }
        }
        args.push(SysvArgLocation::Registers(pieces));
    }

    SysvCallPlan {
        args,
        stack_size: round_to_16(stack_size),
        sse_used: sse,
    }
}

fn emit_mem_copy(
    asm: &mut CodeAssembler,
    dst_base: AsmRegister64,
    dst_disp: i32,
    src_base: AsmRegister64,
    src_disp: i32,
    size: usize,
) -> Result<(), BackendError> {
    let err = |error: IcedError| BackendError(error.to_string());
    let mut offset = 0usize;
    while offset + 8 <= size {
        asm.mov(rax, qword_ptr(src_base + (src_disp + offset as i32)))
            .map_err(err)?;
        asm.mov(qword_ptr(dst_base + (dst_disp + offset as i32)), rax)
            .map_err(err)?;
        offset += 8;
    }
    if offset + 4 <= size {
        asm.mov(eax, dword_ptr(src_base + (src_disp + offset as i32)))
            .map_err(err)?;
        asm.mov(dword_ptr(dst_base + (dst_disp + offset as i32)), eax)
            .map_err(err)?;
        offset += 4;
    }
    if offset + 2 <= size {
        asm.mov(ax, word_ptr(src_base + (src_disp + offset as i32)))
            .map_err(err)?;
        asm.mov(word_ptr(dst_base + (dst_disp + offset as i32)), ax)
            .map_err(err)?;
        offset += 2;
    }
    if offset < size {
        asm.mov(al, byte_ptr(src_base + (src_disp + offset as i32)))
            .map_err(err)?;
        asm.mov(byte_ptr(dst_base + (dst_disp + offset as i32)), al)
            .map_err(err)?;
    }
    Ok(())
}

#[derive(Debug)]
struct AbiFrameLayout {
    frame_size: i32,
    export_aggregate_disps: Vec<Option<i32>>,
    export_sret_disp: Option<i32>,
    foreign_result_disp: Option<i32>,
}

fn abi_frame_layout(chunk: &Chunk, num_regs: usize, is_win64: bool) -> AbiFrameLayout {
    let mut used = REGISTER_BASE.with(std::cell::Cell::get) as usize + num_regs * 8;
    let mut export_aggregate_disps = vec![None; chunk.param_count];
    let mut export_sret_disp = None;
    if let Some(export) = &chunk.export {
        for (index, ty) in export.signature.params.iter().enumerate() {
            if matches!(ty, AbiType::Aggregate { .. }) {
                used += round_to_8(ty.size()).max(8);
                if let Some(disp) = export_aggregate_disps.get_mut(index) {
                    *disp = Some(-(used as i32));
                }
            }
        }
        let return_in_memory = if is_win64 {
            win64_return_in_memory(&export.signature.return_type)
        } else {
            matches!(classify(&export.signature.return_type), TypeClass::Memory)
        };
        if return_in_memory {
            used += 8;
            export_sret_disp = Some(-(used as i32));
        }
    }

    let needs_foreign_result = chunk.constants.iter().any(|constant| {
        matches!(
            constant,
            ConstPoolEntry::ForeignSymbol(symbol)
                if matches!(symbol.signature.return_type, AbiType::Aggregate { .. })
        )
    });
    let foreign_result_disp = if needs_foreign_result {
        used += 8;
        Some(-(used as i32))
    } else {
        None
    };
    let outgoing = if is_win64 { 48 } else { 0 };
    AbiFrameLayout {
        frame_size: round_to_16(used + outgoing) as i32,
        export_aggregate_disps,
        export_sret_disp,
        foreign_result_disp,
    }
}

fn win64_return_in_memory(ty: &AbiType) -> bool {
    matches!(ty, AbiType::Aggregate { size, .. } if !matches!(*size, 1 | 2 | 4 | 8))
}

fn win64_pass_indirect(ty: &AbiType) -> bool {
    matches!(ty, AbiType::Aggregate { size, .. } if !matches!(*size, 1 | 2 | 4 | 8))
}

fn emit_store_aggregate_bits(
    asm: &mut CodeAssembler,
    dst_base: AsmRegister64,
    dst_disp: i32,
    size: usize,
) -> Result<(), BackendError> {
    let err = |error: IcedError| BackendError(error.to_string());
    match size {
        1 => asm.mov(byte_ptr(dst_base + dst_disp), al).map_err(err)?,
        2 => asm.mov(word_ptr(dst_base + dst_disp), ax).map_err(err)?,
        4 => asm.mov(dword_ptr(dst_base + dst_disp), eax).map_err(err)?,
        8 => asm.mov(qword_ptr(dst_base + dst_disp), rax).map_err(err)?,
        _ => {
            return Err(BackendError(format!(
                "invalid direct Win64 aggregate size {size}"
            )));
        }
    }
    Ok(())
}

fn emit_load_aggregate_bits(
    asm: &mut CodeAssembler,
    src_base: AsmRegister64,
    src_disp: i32,
    size: usize,
) -> Result<(), BackendError> {
    let err = |error: IcedError| BackendError(error.to_string());
    match size {
        1 => asm.movzx(rax, byte_ptr(src_base + src_disp)).map_err(err)?,
        2 => asm.movzx(rax, word_ptr(src_base + src_disp)).map_err(err)?,
        4 => asm.mov(eax, dword_ptr(src_base + src_disp)).map_err(err)?,
        8 => asm.mov(rax, qword_ptr(src_base + src_disp)).map_err(err)?,
        _ => {
            return Err(BackendError(format!(
                "invalid direct Win64 aggregate size {size}"
            )));
        }
    }
    Ok(())
}

fn emit_store_sse_piece(
    asm: &mut CodeAssembler,
    dst_base: AsmRegister64,
    dst_disp: i32,
    src: AsmRegisterXmm,
    size: usize,
) -> Result<(), BackendError> {
    let err = |error: IcedError| BackendError(error.to_string());
    match size {
        4 => asm.movd(dword_ptr(dst_base + dst_disp), src).map_err(err)?,
        8 => asm.movq(qword_ptr(dst_base + dst_disp), src).map_err(err)?,
        _ => return Err(BackendError(format!("invalid SysV SSE piece size {size}"))),
    }
    Ok(())
}

fn emit_load_sse_piece(
    asm: &mut CodeAssembler,
    dst: AsmRegisterXmm,
    src_base: AsmRegister64,
    src_disp: i32,
    size: usize,
) -> Result<(), BackendError> {
    let err = |error: IcedError| BackendError(error.to_string());
    match size {
        4 => asm.movd(dst, dword_ptr(src_base + src_disp)).map_err(err)?,
        8 => asm.movq(dst, qword_ptr(src_base + src_disp)).map_err(err)?,
        _ => return Err(BackendError(format!("invalid SysV SSE piece size {size}"))),
    }
    Ok(())
}

fn emit_sysv_export_prologue(
    asm: &mut CodeAssembler,
    export: &ForeignSymbol,
    layout: &AbiFrameLayout,
) -> Result<(), BackendError> {
    let err = |error: IcedError| BackendError(error.to_string());
    let plan = plan_sysv_call(&export.signature);
    if matches!(classify(&export.signature.return_type), TypeClass::Memory) {
        let disp = layout
            .export_sret_disp
            .expect("SysV sret export must reserve a frame slot");
        asm.mov(qword_ptr(rbp + disp), rdi).map_err(err)?;
    }

    for (index, (ty, location)) in export
        .signature
        .params
        .iter()
        .zip(plan.args.iter())
        .enumerate()
    {
        match (ty, location) {
            (AbiType::Aggregate { .. }, SysvArgLocation::Stack { offset }) => {
                let dst_disp = layout.export_aggregate_disps[index]
                    .expect("aggregate export parameter must reserve local storage");
                emit_mem_copy(asm, rbp, dst_disp, rbp, 16 + *offset as i32, ty.size())?;
                asm.lea(rax, qword_ptr(rbp + dst_disp)).map_err(err)?;
                asm.mov(slot(index as u8), rax).map_err(err)?;
            }
            (AbiType::Aggregate { .. }, SysvArgLocation::Registers(pieces)) => {
                let dst_disp = layout.export_aggregate_disps[index]
                    .expect("aggregate export parameter must reserve local storage");
                for (piece_index, piece) in pieces.iter().enumerate() {
                    let disp = dst_disp + (piece_index * 8) as i32;
                    let piece_size = ty.size().saturating_sub(piece_index * 8).min(8);
                    match piece {
                        SysvPiece::Gp(reg) => {
                            asm.mov(rax, SYSV_REGS[*reg]).map_err(err)?;
                            emit_store_aggregate_bits(asm, rbp, disp, piece_size)?;
                        }
                        SysvPiece::Sse(reg) => {
                            emit_store_sse_piece(asm, rbp, disp, SYSV_XMM_REGS[*reg], piece_size)?
                        }
                    }
                }
                asm.lea(rax, qword_ptr(rbp + dst_disp)).map_err(err)?;
                asm.mov(slot(index as u8), rax).map_err(err)?;
            }
            (scalar, SysvArgLocation::Registers(pieces)) => match (scalar, pieces.as_slice()) {
                (AbiType::Float64, [SysvPiece::Sse(reg)]) => {
                    asm.movsd_2(slot(index as u8), SYSV_XMM_REGS[*reg])
                        .map_err(err)?;
                }
                (AbiType::Float32, [SysvPiece::Sse(reg)]) => {
                    asm.cvtss2sd(xmm15, SYSV_XMM_REGS[*reg]).map_err(err)?;
                    asm.movsd_2(slot(index as u8), xmm15).map_err(err)?;
                }
                (AbiType::Integer { .. } | AbiType::Pointer, [SysvPiece::Gp(reg)]) => {
                    asm.mov(slot(index as u8), SYSV_REGS[*reg]).map_err(err)?;
                }
                _ => {
                    return Err(BackendError(format!(
                        "unsupported SysV export register parameter {scalar:?} at index {index}"
                    )));
                }
            },
            (AbiType::Float64, SysvArgLocation::Stack { offset }) => {
                asm.mov(rax, qword_ptr(rbp + (16 + *offset as i32)))
                    .map_err(err)?;
                asm.mov(slot(index as u8), rax).map_err(err)?;
            }
            (AbiType::Float32, SysvArgLocation::Stack { offset }) => {
                asm.movss(xmm15, dword_ptr(rbp + (16 + *offset as i32)))
                    .map_err(err)?;
                asm.cvtss2sd(xmm15, xmm15).map_err(err)?;
                asm.movsd_2(slot(index as u8), xmm15).map_err(err)?;
            }
            (AbiType::Integer { .. } | AbiType::Pointer, SysvArgLocation::Stack { offset }) => {
                asm.mov(rax, qword_ptr(rbp + (16 + *offset as i32)))
                    .map_err(err)?;
                asm.mov(slot(index as u8), rax).map_err(err)?;
            }
            _ => {
                return Err(BackendError(format!(
                    "unsupported SysV export parameter {ty:?} at index {index}"
                )));
            }
        }
    }
    Ok(())
}

fn emit_win64_export_prologue(
    asm: &mut CodeAssembler,
    export: &ForeignSymbol,
    layout: &AbiFrameLayout,
) -> Result<(), BackendError> {
    let err = |error: IcedError| BackendError(error.to_string());
    let has_sret = win64_return_in_memory(&export.signature.return_type);
    if has_sret {
        let disp = layout
            .export_sret_disp
            .expect("Win64 sret export must reserve a frame slot");
        asm.mov(qword_ptr(rbp + disp), rcx).map_err(err)?;
    }

    for (index, ty) in export.signature.params.iter().enumerate() {
        let position = index + usize::from(has_sret);
        let stack_disp = 48 + (position.saturating_sub(4) * 8) as i32;
        match ty {
            AbiType::Aggregate { size, .. } => {
                let dst_disp = layout.export_aggregate_disps[index]
                    .expect("aggregate export parameter must reserve local storage");
                if win64_pass_indirect(ty) {
                    if position < 4 {
                        asm.mov(r10, WIN64_REGS[position]).map_err(err)?;
                    } else {
                        asm.mov(r10, qword_ptr(rbp + stack_disp)).map_err(err)?;
                    }
                    emit_mem_copy(asm, rbp, dst_disp, r10, 0, usize::from(*size))?;
                } else {
                    if position < 4 {
                        asm.mov(rax, WIN64_REGS[position]).map_err(err)?;
                    } else {
                        asm.mov(rax, qword_ptr(rbp + stack_disp)).map_err(err)?;
                    }
                    emit_store_aggregate_bits(asm, rbp, dst_disp, usize::from(*size))?;
                }
                asm.lea(rax, qword_ptr(rbp + dst_disp)).map_err(err)?;
                asm.mov(slot(index as u8), rax).map_err(err)?;
            }
            AbiType::Float64 => {
                if position < 4 {
                    asm.movsd_2(slot(index as u8), WIN64_XMM_REGS[position])
                        .map_err(err)?;
                } else {
                    asm.mov(rax, qword_ptr(rbp + stack_disp)).map_err(err)?;
                    asm.mov(slot(index as u8), rax).map_err(err)?;
                }
            }
            AbiType::Float32 => {
                if position < 4 {
                    asm.cvtss2sd(xmm15, WIN64_XMM_REGS[position]).map_err(err)?;
                } else {
                    asm.movss(xmm15, dword_ptr(rbp + stack_disp)).map_err(err)?;
                    asm.cvtss2sd(xmm15, xmm15).map_err(err)?;
                }
                asm.movsd_2(slot(index as u8), xmm15).map_err(err)?;
            }
            AbiType::Integer { .. } | AbiType::Pointer => {
                if position < 4 {
                    asm.mov(slot(index as u8), WIN64_REGS[position])
                        .map_err(err)?;
                } else {
                    asm.mov(rax, qword_ptr(rbp + stack_disp)).map_err(err)?;
                    asm.mov(slot(index as u8), rax).map_err(err)?;
                }
            }
            AbiType::Void => {
                return Err(BackendError(
                    "void cannot be an export parameter".to_string(),
                ));
            }
        }
    }
    Ok(())
}

fn max_reg_used(chunk: &Chunk) -> usize {
    let mut max = chunk.param_count.saturating_sub(1);
    for instr in &chunk.code {
        for register in crate::bytecode::regalloc::instruction_registers(instr) {
            max = max.max(register as usize);
        }
    }
    max
}

fn jump_targets(chunk: &Chunk) -> std::collections::HashSet<u16> {
    let mut set = std::collections::HashSet::new();
    for instr in &chunk.code {
        if let Some(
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
            | Opcode::Jnz,
        ) = Opcode::from_u8(instr.opcode)
        {
            let (_, target) = instr.ri16();
            set.insert(target);
        }
        if instr.opcode == Opcode::SetPad as u8 && instr.ri16().1 != crate::bytecode::chunk::NO_PAD {
            set.insert(instr.ri16().1);
        }
    }
    set
}

fn safe_fn_label(name: &str) -> String {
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

// ── FnEncoder ────────────────────────────────────────────────────────────────

/// Format `rax` into the 80-byte buffer at `r11` without libc. Only registers
/// that are caller-saved in both SysV and Win64 are clobbered.
fn emit_integer_to_string(
    asm: &mut CodeAssembler,
    base: u64,
    uppercase: bool,
    signed: bool,
) -> Result<(), IcedError> {
    let mut magnitude_ready = asm.create_label();
    let mut digit_loop = asm.create_label();
    let mut numeric_digit = asm.create_label();
    let mut digit_ready = asm.create_label();
    let mut sign_done = asm.create_label();
    let mut reverse_loop = asm.create_label();
    let mut reverse_done = asm.create_label();

    asm.xor(r8d, r8d)?;
    if signed {
        asm.test(rax, rax)?;
        asm.jns(magnitude_ready)?;
        asm.mov(r8d, 1i32)?;
        asm.neg(rax)?;
        asm.set_label(&mut magnitude_ready)?;
    }

    asm.mov(r10, r11)?;
    asm.mov(r9, base)?;
    asm.set_label(&mut digit_loop)?;
    asm.xor(edx, edx)?;
    asm.div(r9)?;
    asm.cmp(edx, 9i32)?;
    asm.jbe(numeric_digit)?;
    asm.add(edx, if uppercase { 55i32 } else { 87i32 })?;
    asm.jmp(digit_ready)?;
    asm.set_label(&mut numeric_digit)?;
    asm.add(edx, '0' as i32)?;
    asm.set_label(&mut digit_ready)?;
    asm.mov(byte_ptr(r10), dl)?;
    asm.inc(r10)?;
    asm.test(rax, rax)?;
    asm.jne(digit_loop)?;

    if signed {
        asm.test(r8d, r8d)?;
        asm.je(sign_done)?;
        asm.mov(byte_ptr(r10), '-' as i32)?;
        asm.inc(r10)?;
        asm.set_label(&mut sign_done)?;
    }
    asm.mov(byte_ptr(r10), 0i32)?;

    asm.mov(r8, r11)?;
    asm.lea(r9, qword_ptr(r10 - 1i32))?;
    asm.set_label(&mut reverse_loop)?;
    asm.cmp(r8, r9)?;
    asm.jae(reverse_done)?;
    asm.mov(al, byte_ptr(r8))?;
    asm.mov(dl, byte_ptr(r9))?;
    asm.mov(byte_ptr(r8), dl)?;
    asm.mov(byte_ptr(r9), al)?;
    asm.inc(r8)?;
    asm.dec(r9)?;
    asm.jmp(reverse_loop)?;
    asm.set_label(&mut reverse_done)?;
    Ok(())
}

/// Format the f64 bits in `rax` into the 80-byte buffer at `r11`.
/// `trim_zeroes` provides the compact default representation; explicit
/// precision keeps exactly the requested number of fractional digits.
fn emit_float_to_string(
    asm: &mut CodeAssembler,
    precision: u8,
    trim_zeroes: bool,
) -> Result<(), IcedError> {
    let mut positive = asm.create_label();
    let mut finite = asm.create_label();
    let mut nan = asm.create_label();
    let mut scan_end = asm.create_label();
    let mut end_found = asm.create_label();
    let mut fraction_ready = asm.create_label();
    let mut fraction_loop = asm.create_label();
    let mut trim_loop = asm.create_label();
    let mut trim_done = asm.create_label();
    let mut done = asm.create_label();
    let mut small = asm.create_label();
    let mut scale_loop = asm.create_label();
    let mut no_exponent = asm.create_label();
    let mut exponent_scan = asm.create_label();
    let mut exponent_end = asm.create_label();

    // Decimal exponent for magnitudes >= 1e18, which cannot pass through the
    // i64 conversion below; zero means fixed notation.
    asm.push(0i32)?;
    asm.mov(rdx, rax)?;
    asm.mov(r8, 0x7fff_ffff_ffff_ffffu64)?;
    asm.and(rax, r8)?; // absolute-value bits
    asm.test(rdx, rdx)?;
    asm.jns(positive)?;
    asm.mov(byte_ptr(r11), '-' as i32)?;
    asm.inc(r11)?;
    asm.set_label(&mut positive)?;

    asm.mov(r8, rax)?;
    asm.shr(r8, 52i32)?;
    asm.cmp(r8, 0x7ffi32)?;
    asm.jne(finite)?;
    asm.mov(r8, rax)?;
    asm.shl(r8, 12i32)?;
    asm.test(r8, r8)?;
    asm.jne(nan)?;
    asm.mov(dword_ptr(r11), 0x0066_6e69i32)?; // "inf\0"
    asm.jmp(done)?;
    asm.set_label(&mut nan)?;
    asm.mov(dword_ptr(r11), 0x006e_616ei32)?; // "nan\0"
    asm.jmp(done)?;

    asm.set_label(&mut finite)?;
    asm.movq(xmm1, rax)?;
    if trim_zeroes {
        // The default form shows tiny magnitudes (0 < |x| < 1e-4) with a
        // negative exponent instead of rounding them to 0: scale into
        // [1, 10) and count the exponent below zero.
        let mut not_tiny = asm.create_label();
        let mut tiny_loop = asm.create_label();
        asm.test(rax, rax)?;
        asm.je(not_tiny)?;
        asm.mov(r8, 1.0e-4f64.to_bits())?;
        asm.movq(xmm2, r8)?;
        asm.ucomisd(xmm1, xmm2)?;
        asm.jae(not_tiny)?;
        asm.mov(r8, 10.0f64.to_bits())?;
        asm.movq(xmm2, r8)?;
        asm.mov(r8, 1.0f64.to_bits())?;
        asm.movq(xmm4, r8)?;
        asm.set_label(&mut tiny_loop)?;
        asm.mulsd(xmm1, xmm2)?;
        asm.dec(qword_ptr(rsp))?;
        asm.ucomisd(xmm1, xmm4)?;
        asm.jb(tiny_loop)?;
        // A mantissa that rounds to 10 at six digits (accumulated scaling
        // error, e.g. 1e-300) becomes 1 with the next exponent.
        let mut mantissa_ready = asm.create_label();
        asm.mov(r8, 9.999_999_5f64.to_bits())?;
        asm.movq(xmm2, r8)?;
        asm.ucomisd(xmm1, xmm2)?;
        asm.jb(mantissa_ready)?;
        asm.movapd(xmm1, xmm4)?;
        asm.inc(qword_ptr(rsp))?;
        asm.set_label(&mut mantissa_ready)?;
        asm.nop()?;
        asm.set_label(&mut not_tiny)?;
    }
    asm.mov(r8, 1.0e18f64.to_bits())?;
    asm.movq(xmm2, r8)?;
    asm.ucomisd(xmm1, xmm2)?;
    asm.jb(small)?;
    asm.mov(r8, 10.0f64.to_bits())?;
    asm.movq(xmm2, r8)?;
    asm.set_label(&mut scale_loop)?;
    asm.ucomisd(xmm1, xmm2)?;
    asm.jb(small)?;
    asm.divsd(xmm1, xmm2)?;
    asm.inc(qword_ptr(rsp))?;
    asm.jmp(scale_loop)?;
    asm.set_label(&mut small)?;
    asm.cvttsd2si(rax, xmm1)?;
    asm.movq(xmm3, rax)?; // integer component, preserved while rounding
    asm.cvtsi2sd(xmm2, rax)?;
    asm.subsd(xmm1, xmm2)?;

    let scale_integer = 10u64.pow(precision as u32);
    let scale = scale_integer as f64;
    asm.mov(rax, scale.to_bits())?;
    asm.movq(xmm2, rax)?;
    asm.mulsd(xmm1, xmm2)?;
    asm.mov(rax, 0.5f64.to_bits())?;
    asm.movq(xmm2, rax)?;
    asm.addsd(xmm1, xmm2)?;
    asm.cvttsd2si(rax, xmm1)?;
    asm.cmp(rax, scale_integer as i32)?;
    asm.jb(fraction_ready)?;
    // Rounding 9.999... must carry into the integer component rather than
    // emitting an out-of-range fractional digit sequence.
    asm.xor(eax, eax)?;
    asm.movq(rcx, xmm3)?;
    asm.inc(rcx)?;
    asm.movq(xmm3, rcx)?;
    asm.set_label(&mut fraction_ready)?;
    asm.push(rax)?; // preserve rounded fractional digits across integer format
    asm.movq(rax, xmm3)?;
    emit_integer_to_string(asm, 10, false, false)?;
    asm.pop(rax)?;

    if precision == 0 {
        asm.jmp(done)?;
    } else {
        asm.mov(r10, r11)?;
        asm.set_label(&mut scan_end)?;
        asm.cmp(byte_ptr(r10), 0i32)?;
        asm.je(end_found)?;
        asm.inc(r10)?;
        asm.jmp(scan_end)?;
        asm.set_label(&mut end_found)?;
        asm.mov(byte_ptr(r10), '.' as i32)?;
        asm.inc(r10)?;
        asm.mov(r8, r10)?; // first fractional digit
        asm.add(r10, precision as i32)?;
        asm.mov(byte_ptr(r10), 0i32)?;

        asm.mov(rcx, precision as u64)?;
        asm.mov(r9, 10u64)?;
        asm.set_label(&mut fraction_loop)?;
        asm.xor(edx, edx)?;
        asm.div(r9)?;
        asm.add(edx, '0' as i32)?;
        asm.dec(r10)?;
        asm.mov(byte_ptr(r10), dl)?;
        asm.dec(rcx)?;
        asm.jne(fraction_loop)?;

        if trim_zeroes {
            asm.add(r8, precision as i32)?;
            asm.set_label(&mut trim_loop)?;
            asm.cmp(r8, r10)?;
            asm.jbe(trim_done)?;
            asm.cmp(byte_ptr(r8 - 1i32), '0' as i32)?;
            asm.jne(trim_done)?;
            asm.dec(r8)?;
            asm.jmp(trim_loop)?;
            asm.set_label(&mut trim_done)?;
            asm.cmp(byte_ptr(r8 - 1i32), '.' as i32)?;
            let mut keep_decimal = asm.create_label();
            asm.jne(keep_decimal)?;
            asm.dec(r8)?;
            asm.set_label(&mut keep_decimal)?;
            asm.mov(byte_ptr(r8), 0i32)?;
        }
    }

    asm.set_label(&mut done)?;
    asm.pop(rcx)?;
    asm.test(rcx, rcx)?;
    asm.je(no_exponent)?;
    asm.mov(r10, r11)?;
    asm.set_label(&mut exponent_scan)?;
    asm.cmp(byte_ptr(r10), 0i32)?;
    asm.je(exponent_end)?;
    asm.inc(r10)?;
    asm.jmp(exponent_scan)?;
    asm.set_label(&mut exponent_end)?;
    asm.mov(byte_ptr(r10), 'e' as i32)?;
    asm.mov(byte_ptr(r10 + 1i32), '+' as i32)?;
    let mut exponent_positive = asm.create_label();
    asm.test(rcx, rcx)?;
    asm.jns(exponent_positive)?;
    asm.mov(byte_ptr(r10 + 1i32), '-' as i32)?;
    asm.neg(rcx)?;
    asm.set_label(&mut exponent_positive)?;
    asm.lea(r11, qword_ptr(r10 + 2i32))?;
    asm.mov(rax, rcx)?;
    emit_integer_to_string(asm, 10, false, false)?;
    // The integer formatter ends on a label; keep labels on separate instructions.
    asm.nop()?;
    asm.set_label(&mut no_exponent)?;
    asm.nop()?;
    Ok(())
}

/// Intrinsics that lower to Linux system calls (or OS libraries) and have
/// no freestanding meaning; `None` for the ones x86_64-none supports.
fn hosted_only_intrinsic(id: u16) -> Option<&'static str> {
    Some(match id {
        12 => "quazi.sleep_ms",
        20 => "quazi.net.bind_tcp",
        21 => "quazi.net.connect_tcp",
        26 => "quazi.os.memory_total",
        27 => "quazi.os.memory_available",
        28 => "quazi.os.hostname",
        35 => "quazi.random.system_u64",
        36 => "quazi.random.system_f64",
        37 => "quazi.process.spawn",
        38 => "quazi.process.wait",
        39 => "quazi.process.try_wait",
        40 => "quazi.process.terminate",
        41 => "quazi.process.close",
        47 => "quazi.signal.install",
        _ => return None,
    })
}

pub struct FnEncoder<'a> {
    pub chunk: &'a Chunk,
    pub fn_table: &'a [String],
    /// Byte offset of this function from the start of the .text section.
    pub fn_offset: usize,
    /// str_syms[i] = Some(symbol_name) if constants[i] is Str.
    pub str_syms: &'a [Option<String>],
    /// bss_syms[i] = Some(symbol_name) if code[i] is PrimToStr.
    pub bss_syms: &'a [Option<String>],
    pub target: &'a TargetSpec,
    /// The VM slot whose value `rax` still holds after the previous QZI
    /// instruction stored it (`mov [slot], rax`), so the next instruction can
    /// skip reloading it. Cleared at jump targets and by every instruction
    /// that does not maintain it.
    pub rax_slot: std::cell::Cell<Option<u8>>,
    /// Whether the program has cleanup pads (D-041): only then can the
    /// unwinder read a frame's pad slot, which every caller must clear.
    pub unwinding: bool,
}

impl<'a> FnEncoder<'a> {
    pub fn encode(&self) -> Result<(Vec<u8>, Vec<PendingReloc>), BackendError> {
        REGISTER_BASE.with(|base| base.set(if self.unwinding { 8 } else { 0 }));
        let chunk = self.chunk;
        let is_win64 = self.target.abi == Abi::Win64;
        let num_regs = max_reg_used(chunk) + 1;
        let abi_layout = abi_frame_layout(chunk, num_regs, is_win64);
        let frame_size = abi_layout.frame_size;

        let err = |e: IcedError| BackendError(e.to_string());

        let mut asm = CodeAssembler::new(64).map_err(err)?;

        // fn_start label at byte 0 of this function — used as dummy placeholder
        // for all external references that will become relocations.
        let mut fn_start = asm.create_label();
        asm.set_label(&mut fn_start).map_err(err)?;

        // Build label map for QZI jump targets (instr index → CodeLabel).
        let targets = jump_targets(chunk);
        let mut label_map: HashMap<usize, CodeLabel> = targets
            .iter()
            .map(|&t| (t as usize, asm.create_label()))
            .collect();
        // Implicit-return label at chunk.code.len() (jumped to by conditionals at fn end).
        let needs_implicit_ret = targets.contains(&(chunk.code.len() as u16));
        if needs_implicit_ret {
            label_map
                .entry(chunk.code.len())
                .or_insert_with(|| asm.create_label());
        }

        // Pending relocations: (asm_instr_idx, disp_field_offset_in_instr, kind, symbol, addend)
        let mut pending: Vec<(usize, usize, RelocKind, String, i64)> = vec![];

        macro_rules! emit {
            ($e:expr) => {
                $e.map_err(err)?
            };
        }

        // ── Prologue ─────────────────────────────────────────────────────────
        emit!(asm.push(rbp));
        emit!(asm.mov(rbp, rsp));
        if frame_size > 0 {
            emit!(asm.sub(rsp, frame_size));
        }
        // No cleanup pad until a `SetPad` names one (D-041). A function that
        // calls nothing is never a caller frame of a panic: the unwinder
        // never reads its slot.
        let calls = chunk.code.iter().any(|instr| {
            matches!(
                Opcode::from_u8(instr.opcode),
                Some(Opcode::CallIdx | Opcode::CallReg | Opcode::CallCReg | Opcode::CallExt | Opcode::Spawn)
            )
        });
        if calls && self.unwinding {
            emit!(asm.mov(qword_ptr(rbp + PAD_SLOT_DISP), 0i32));
        }
        if let Some(export) = &chunk.export {
            if is_win64 {
                emit_win64_export_prologue(&mut asm, export, &abi_layout)?;
            } else {
                emit_sysv_export_prologue(&mut asm, export, &abi_layout)?;
            }
        } else if is_win64 {
            for (i, register) in WIN64_REGS.iter().take(chunk.param_count).enumerate() {
                emit!(asm.mov(slot(i as u8), *register));
            }
            for i in 4..chunk.param_count {
                // Above saved rbp + return address + the 32-byte shadow space.
                emit!(asm.mov(rax, qword_ptr(rbp + 48 + ((i - 4) * 8) as i32)));
                emit!(asm.mov(slot(i as u8), rax));
            }
        } else {
            for (i, register) in SYSV_REGS.iter().take(chunk.param_count).enumerate() {
                emit!(asm.mov(slot(i as u8), *register));
            }
            for i in 6..chunk.param_count {
                emit!(asm.mov(rax, qword_ptr(rbp + 16 + ((i - 6) * 8) as i32)));
                emit!(asm.mov(slot(i as u8), rax));
            }
        }

        // ── Instruction loop ─────────────────────────────────────────────────
        let mut pending_args: Vec<u8> = vec![];

        for (qzi_idx, instr) in chunk.code.iter().enumerate() {
            // Set label if this QZI instruction index is a jump target.
            if let Some(lbl) = label_map.get_mut(&qzi_idx) {
                emit!(asm.set_label(lbl));
                // Another path can reach this instruction.
                self.rax_slot.set(None);
            }
            // The slot rax holds as this instruction starts (after labels).
            let rax_on_entry = self.rax_slot.get();
            // Only `emit_instr` (and the emission-free CallArg) keep the cache.
            let opcode = Opcode::from_u8(instr.opcode);
            if !matches!(opcode, Some(Opcode::CallArg)) {
                let cached = self.rax_slot.take();
                let keeps = !matches!(
                    opcode,
                    Some(
                        Opcode::CallIdx
                            | Opcode::CallReg
                            | Opcode::CallExt
                            | Opcode::CallCReg
                            | Opcode::Syscall
                            | Opcode::SetPad
                    )
                );
                if keeps {
                    self.rax_slot.set(cached);
                }
            }

            match opcode {
                // ── CallArg / CallIdx ─────────────────────────────────────────
                Some(Opcode::CallArg) => {
                    pending_args.push(instr.ops[0]);
                }

                Some(Opcode::CallIdx) => {
                    let (dst, fn_idx) = instr.ri16();
                    let fn_name = self
                        .fn_table
                        .get(fn_idx as usize)
                        .map(|s| safe_fn_label(s))
                        .unwrap_or_else(|| "__quazi_unknown".into());

                    if is_win64 {
                        let call_frame =
                            round_to_16(32 + pending_args.len().saturating_sub(4) * 8).max(32);
                        emit!(asm.sub(rsp, call_frame as i32));
                        for (i, &vreg) in pending_args.iter().enumerate().skip(4) {
                            emit!(asm.mov(rax, slot(vreg)));
                            emit!(asm.mov(qword_ptr(rsp + 32 + ((i - 4) * 8) as i32), rax));
                        }
                        // Stack arguments are staged through rax.
                        let rax_value = rax_on_entry.filter(|_| pending_args.len() <= 4);
                        for (i, &vreg) in pending_args.iter().enumerate().take(4) {
                            if rax_value == Some(vreg) {
                                emit!(asm.mov(WIN64_REGS[i], rax));
                            } else {
                                emit!(asm.mov(WIN64_REGS[i], slot(vreg)));
                            }
                        }
                        let call_idx = asm.instructions().len();
                        emit!(asm.call(fn_start));
                        pending.push((call_idx, 1, RelocKind::Plt32, fn_name, -4));
                        emit!(asm.add(rsp, call_frame as i32));
                    } else {
                        let stack_size = round_to_16(pending_args.len().saturating_sub(6) * 8);
                        if stack_size > 0 {
                            emit!(asm.sub(rsp, stack_size as i32));
                        }
                        for (i, &vreg) in pending_args.iter().enumerate().skip(6) {
                            emit!(asm.mov(rax, slot(vreg)));
                            emit!(asm.mov(qword_ptr(rsp + ((i - 6) * 8) as i32), rax));
                        }
                        // Stack arguments are staged through rax.
                        let rax_value = rax_on_entry.filter(|_| pending_args.len() <= 6);
                        for (i, &vreg) in pending_args.iter().enumerate().take(6) {
                            if rax_value == Some(vreg) {
                                emit!(asm.mov(SYSV_REGS[i], rax));
                            } else {
                                emit!(asm.mov(SYSV_REGS[i], slot(vreg)));
                            }
                        }
                        let call_idx = asm.instructions().len();
                        emit!(asm.call(fn_start));
                        pending.push((call_idx, 1, RelocKind::Plt32, fn_name, -4));
                        if stack_size > 0 {
                            emit!(asm.add(rsp, stack_size as i32));
                        }
                    }
                    // Multi-slot results are returned through a hidden sret
                    // buffer passed as the first argument; the caller already
                    // reserved that buffer and will copy from it, so do not
                    // overwrite the destination with rax.
                    if instr.flags <= 1 {
                        emit!(asm.mov(slot(dst), rax));
                        self.rax_slot.set(Some(dst));
                    }
                    pending_args.clear();
                }

                // ── CallReg: indirect call through a function pointer in a register ──
                Some(Opcode::CallReg) => {
                    let (dst, fn_reg, _) = instr.rrr();
                    if is_win64 {
                        let call_frame =
                            round_to_16(32 + pending_args.len().saturating_sub(4) * 8).max(32);
                        emit!(asm.sub(rsp, call_frame as i32));
                        for (i, &vreg) in pending_args.iter().enumerate().skip(4) {
                            emit!(asm.mov(rax, slot(vreg)));
                            emit!(asm.mov(qword_ptr(rsp + 32 + ((i - 4) * 8) as i32), rax));
                        }
                        for (i, &vreg) in pending_args.iter().enumerate().take(4) {
                            emit!(asm.mov(WIN64_REGS[i], slot(vreg)));
                        }
                        emit!(asm.mov(rax, slot(fn_reg)));
                        emit!(asm.call(rax));
                        emit!(asm.add(rsp, call_frame as i32));
                    } else {
                        let stack_size = round_to_16(pending_args.len().saturating_sub(6) * 8);
                        if stack_size > 0 {
                            emit!(asm.sub(rsp, stack_size as i32));
                        }
                        for (i, &vreg) in pending_args.iter().enumerate().skip(6) {
                            emit!(asm.mov(rax, slot(vreg)));
                            emit!(asm.mov(qword_ptr(rsp + ((i - 6) * 8) as i32), rax));
                        }
                        for (i, &vreg) in pending_args.iter().enumerate().take(6) {
                            emit!(asm.mov(SYSV_REGS[i], slot(vreg)));
                        }
                        emit!(asm.mov(rax, slot(fn_reg)));
                        emit!(asm.call(rax));
                        if stack_size > 0 {
                            emit!(asm.add(rsp, stack_size as i32));
                        }
                    }
                    // See CallIdx: multi-slot results use a hidden sret buffer.
                    if instr.flags <= 1 {
                        emit!(asm.mov(slot(dst), rax));
                    }
                    pending_args.clear();
                }

                // ── All other opcodes ─────────────────────────────────────────
                Some(Opcode::CallExt) => {
                    let (dst, constant_index) = instr.ri16();
                    if let Some(ConstPoolEntry::ForeignSymbol(foreign)) =
                        chunk.constants.get(constant_index as usize)
                    {
                        if is_win64 {
                            self.emit_win64_foreign_call(
                                &mut asm,
                                dst,
                                foreign,
                                &pending_args,
                                abi_layout.foreign_result_disp,
                                &mut pending,
                                fn_start,
                                None,
                            )?;
                        } else {
                            self.emit_sysv_foreign_call(
                                &mut asm,
                                dst,
                                foreign,
                                &pending_args,
                                abi_layout.foreign_result_disp,
                                &mut pending,
                                fn_start,
                                None,
                            )?;
                        }
                        pending_args.clear();
                    } else {
                        self.emit_instr(
                            &mut asm,
                            instr,
                            chunk,
                            qzi_idx,
                            Some(Opcode::CallExt),
                            &mut pending,
                            &label_map,
                            fn_start,
                        )?;
                    }
                }

                Some(Opcode::CallCReg) => {
                    let (dst, function, constant_index) = instr.call_c_reg_parts();
                    let Some(ConstPoolEntry::ForeignSymbol(foreign)) =
                        chunk.constants.get(constant_index as usize)
                    else {
                        return Err(BackendError(
                            "C function-pointer call is missing ABI signature metadata".to_string(),
                        ));
                    };
                    if is_win64 {
                        self.emit_win64_foreign_call(
                            &mut asm,
                            dst,
                            foreign,
                            &pending_args,
                            abi_layout.foreign_result_disp,
                            &mut pending,
                            fn_start,
                            Some(function),
                        )?;
                    } else {
                        self.emit_sysv_foreign_call(
                            &mut asm,
                            dst,
                            foreign,
                            &pending_args,
                            abi_layout.foreign_result_disp,
                            &mut pending,
                            fn_start,
                            Some(function),
                        )?;
                    }
                    pending_args.clear();
                }

                Some(Opcode::Ret) if chunk.export.is_some() && !is_win64 => {
                    self.emit_sysv_export_return(
                        &mut asm,
                        instr.ops[0],
                        chunk.export.as_ref().unwrap(),
                        &abi_layout,
                    )?;
                }

                Some(Opcode::Ret) if chunk.export.is_some() && is_win64 => {
                    self.emit_win64_export_return(
                        &mut asm,
                        instr.ops[0],
                        chunk.export.as_ref().unwrap(),
                        &abi_layout,
                    )?;
                }

                op => {
                    self.emit_instr(
                        &mut asm,
                        instr,
                        chunk,
                        qzi_idx,
                        op,
                        &mut pending,
                        &label_map,
                        fn_start,
                    )?;
                }
            }
        }

        // ── Implicit return at chunk.code.len() ──────────────────────────────
        if needs_implicit_ret {
            if let Some(lbl) = label_map.get_mut(&chunk.code.len()) {
                emit!(asm.set_label(lbl));
            }
            emit!(asm.xor(rax, rax));
            emit!(asm.leave()); // mov rsp, rbp; pop rbp
            emit!(asm.ret());
        }

        // ── Assemble ─────────────────────────────────────────────────────────
        let mut bytes = asm.assemble(self.fn_offset as u64).map_err(err)?;

        // Compute per-instruction byte offsets by decoding the assembled output.
        // Labels have no bytes, so decoder and asm.instructions() stay in sync.
        let offsets: Vec<usize> = {
            let mut out = Vec::with_capacity(asm.instructions().len());
            let mut dec = iced_x86::Decoder::with_ip(
                64,
                &bytes,
                self.fn_offset as u64,
                iced_x86::DecoderOptions::NONE,
            );
            let mut tmp = iced_x86::Instruction::default();
            while dec.can_decode() {
                out.push((dec.ip() - self.fn_offset as u64) as usize);
                dec.decode_out(&mut tmp);
            }
            out
        };

        // Build relocation list and zero placeholder displacements.
        let mut relocs = Vec::with_capacity(pending.len());
        for (asm_idx, disp_off, kind, sym, addend) in pending {
            let byte_off = *offsets.get(asm_idx).unwrap_or(&0);
            let field = byte_off + disp_off;
            bytes[field..field + 4].fill(0);
            relocs.push(PendingReloc {
                offset_in_text: self.fn_offset + field,
                kind,
                symbol: sym,
                addend,
            });
        }

        Ok((bytes, relocs))
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_win64_foreign_call(
        &self,
        asm: &mut CodeAssembler,
        dst: u8,
        foreign: &ForeignSymbol,
        arg_regs: &[u8],
        result_disp: Option<i32>,
        pending: &mut Vec<(usize, usize, RelocKind, String, i64)>,
        fn_start: CodeLabel,
        indirect_function: Option<u8>,
    ) -> Result<(), BackendError> {
        let err = |error: IcedError| BackendError(error.to_string());
        if foreign.signature.params.len() != arg_regs.len() {
            return Err(BackendError(format!(
                "foreign call `{}` expected {} ABI arguments, got {}",
                foreign.symbol,
                foreign.signature.params.len(),
                arg_regs.len()
            )));
        }

        let return_in_memory = win64_return_in_memory(&foreign.signature.return_type);
        let aggregate_return = matches!(foreign.signature.return_type, AbiType::Aggregate { .. });
        if aggregate_return {
            let scratch = result_disp.expect("aggregate foreign result needs scratch storage");
            let allocation_size = round_to_8(foreign.signature.return_type.size()).max(8);
            asm.mov(rcx, allocation_size as i64).map_err(err)?;
            let call_index = asm.instructions().len();
            asm.call(fn_start).map_err(err)?;
            pending.push((call_index, 1, RelocKind::Plt32, "malloc".to_string(), -4));
            asm.mov(qword_ptr(rbp + scratch), rax).map_err(err)?;
        }

        let first_position = usize::from(return_in_memory);
        let position_count = first_position + foreign.signature.params.len();
        let stack_slots = position_count.saturating_sub(4);
        let stack_area = 32 + stack_slots * 8;
        let mut temp_cursor = round_to_16(stack_area);
        let mut temp_offsets = Vec::with_capacity(foreign.signature.params.len());
        for ty in &foreign.signature.params {
            if win64_pass_indirect(ty) {
                temp_offsets.push(Some(temp_cursor));
                temp_cursor += round_to_16(ty.size()).max(16);
            } else {
                temp_offsets.push(None);
            }
        }
        let call_frame_size = round_to_16(temp_cursor).max(32);
        asm.sub(rsp, call_frame_size as i32).map_err(err)?;

        for (index, (ty, vreg)) in foreign
            .signature
            .params
            .iter()
            .zip(arg_regs.iter())
            .enumerate()
        {
            let position = first_position + index;
            let stack_disp = 32 + (position.saturating_sub(4) * 8) as i32;
            match ty {
                AbiType::Aggregate { size, .. } => {
                    asm.mov(r10, slot(*vreg)).map_err(err)?;
                    if let Some(temp_offset) = temp_offsets[index] {
                        emit_mem_copy(asm, rsp, temp_offset as i32, r10, 0, usize::from(*size))?;
                        asm.lea(rax, qword_ptr(rsp + temp_offset as i32))
                            .map_err(err)?;
                    } else {
                        emit_load_aggregate_bits(asm, r10, 0, usize::from(*size))?;
                    }
                    if position < 4 {
                        asm.mov(WIN64_REGS[position], rax).map_err(err)?;
                    } else {
                        asm.mov(qword_ptr(rsp + stack_disp), rax).map_err(err)?;
                    }
                }
                AbiType::Float64 => {
                    asm.movq(xmm15, slot(*vreg)).map_err(err)?;
                    if position < 4 {
                        asm.movq(WIN64_XMM_REGS[position], xmm15).map_err(err)?;
                        if foreign.signature.variadic {
                            asm.movq(rax, xmm15).map_err(err)?;
                            asm.mov(WIN64_REGS[position], rax).map_err(err)?;
                        }
                    } else {
                        asm.movq(qword_ptr(rsp + stack_disp), xmm15).map_err(err)?;
                    }
                }
                AbiType::Float32 => {
                    asm.movq(xmm15, slot(*vreg)).map_err(err)?;
                    asm.cvtsd2ss(xmm15, xmm15).map_err(err)?;
                    if position < 4 {
                        asm.movss(WIN64_XMM_REGS[position], xmm15).map_err(err)?;
                        if foreign.signature.variadic {
                            asm.movd(eax, xmm15).map_err(err)?;
                            asm.mov(WIN64_REGS[position], rax).map_err(err)?;
                        }
                    } else {
                        asm.movss(dword_ptr(rsp + stack_disp), xmm15).map_err(err)?;
                    }
                }
                AbiType::Integer { .. } | AbiType::Pointer => {
                    asm.mov(rax, slot(*vreg)).map_err(err)?;
                    if position < 4 {
                        asm.mov(WIN64_REGS[position], rax).map_err(err)?;
                    } else {
                        asm.mov(qword_ptr(rsp + stack_disp), rax).map_err(err)?;
                    }
                }
                AbiType::Void => {
                    return Err(BackendError(
                        "void cannot be a foreign argument".to_string(),
                    ));
                }
            }
        }
        if return_in_memory {
            let scratch = result_disp.expect("Win64 sret foreign result needs scratch storage");
            asm.mov(rcx, qword_ptr(rbp + scratch)).map_err(err)?;
        }

        if let Some(function) = indirect_function {
            asm.mov(r11, slot(function)).map_err(err)?;
            asm.call(r11).map_err(err)?;
        } else {
            let call_index = asm.instructions().len();
            asm.call(fn_start).map_err(err)?;
            pending.push((call_index, 1, RelocKind::Plt32, foreign.symbol.clone(), -4));
        }
        asm.add(rsp, call_frame_size as i32).map_err(err)?;

        match &foreign.signature.return_type {
            AbiType::Void => {
                asm.xor(rax, rax).map_err(err)?;
                asm.mov(slot(dst), rax).map_err(err)?;
            }
            AbiType::Integer { bytes, signed } => {
                match (*bytes, *signed) {
                    (1, true) => asm.movsx(rax, al).map_err(err)?,
                    (2, true) => asm.movsx(rax, ax).map_err(err)?,
                    (4, true) => asm.movsxd(rax, eax).map_err(err)?,
                    (1, false) => asm.movzx(rax, al).map_err(err)?,
                    (2, false) => asm.movzx(rax, ax).map_err(err)?,
                    (4, false) => asm.mov(eax, eax).map_err(err)?,
                    _ => {}
                }
                asm.mov(slot(dst), rax).map_err(err)?;
            }
            AbiType::Pointer => asm.mov(slot(dst), rax).map_err(err)?,
            AbiType::Float64 => asm.movsd_2(slot(dst), xmm0).map_err(err)?,
            AbiType::Float32 => {
                asm.cvtss2sd(xmm15, xmm0).map_err(err)?;
                asm.movsd_2(slot(dst), xmm15).map_err(err)?;
            }
            AbiType::Aggregate { size, .. } if return_in_memory => {
                let scratch = result_disp.expect("aggregate result needs scratch storage");
                asm.mov(rax, qword_ptr(rbp + scratch)).map_err(err)?;
                asm.mov(slot(dst), rax).map_err(err)?;
            }
            AbiType::Aggregate { size, .. } => {
                let scratch = result_disp.expect("aggregate result needs scratch storage");
                asm.mov(r10, qword_ptr(rbp + scratch)).map_err(err)?;
                emit_store_aggregate_bits(asm, r10, 0, usize::from(*size))?;
                asm.mov(slot(dst), r10).map_err(err)?;
            }
        }
        Ok(())
    }

    fn emit_win64_export_return(
        &self,
        asm: &mut CodeAssembler,
        return_reg: u8,
        export: &ForeignSymbol,
        layout: &AbiFrameLayout,
    ) -> Result<(), BackendError> {
        let err = |error: IcedError| BackendError(error.to_string());
        match &export.signature.return_type {
            AbiType::Void => asm.xor(rax, rax).map_err(err)?,
            AbiType::Integer { .. } | AbiType::Pointer => {
                asm.mov(rax, slot(return_reg)).map_err(err)?;
            }
            AbiType::Float64 => asm.movq(xmm0, slot(return_reg)).map_err(err)?,
            AbiType::Float32 => {
                asm.movq(xmm15, slot(return_reg)).map_err(err)?;
                asm.cvtsd2ss(xmm0, xmm15).map_err(err)?;
            }
            AbiType::Aggregate { size, .. }
                if win64_return_in_memory(&export.signature.return_type) =>
            {
                let sret = layout
                    .export_sret_disp
                    .expect("Win64 aggregate export return needs sret storage");
                asm.mov(r10, qword_ptr(rbp + sret)).map_err(err)?;
                asm.mov(r11, slot(return_reg)).map_err(err)?;
                emit_mem_copy(asm, r10, 0, r11, 0, usize::from(*size))?;
                asm.mov(rax, r10).map_err(err)?;
            }
            AbiType::Aggregate { size, .. } => {
                asm.mov(r10, slot(return_reg)).map_err(err)?;
                emit_load_aggregate_bits(asm, r10, 0, usize::from(*size))?;
            }
        }
        asm.mov(rsp, rbp).map_err(err)?;
        asm.pop(rbp).map_err(err)?;
        asm.ret().map_err(err)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_sysv_foreign_call(
        &self,
        asm: &mut CodeAssembler,
        dst: u8,
        foreign: &ForeignSymbol,
        arg_regs: &[u8],
        result_disp: Option<i32>,
        pending: &mut Vec<(usize, usize, RelocKind, String, i64)>,
        fn_start: CodeLabel,
        indirect_function: Option<u8>,
    ) -> Result<(), BackendError> {
        let err = |error: IcedError| BackendError(error.to_string());
        if foreign.signature.params.len() != arg_regs.len() {
            return Err(BackendError(format!(
                "foreign call `{}` expected {} ABI arguments, got {}",
                foreign.symbol,
                foreign.signature.params.len(),
                arg_regs.len()
            )));
        }
        let plan = plan_sysv_call(&foreign.signature);
        let return_class = classify(&foreign.signature.return_type);
        let aggregate_return = matches!(foreign.signature.return_type, AbiType::Aggregate { .. });

        if aggregate_return {
            let scratch = result_disp.expect("aggregate foreign result needs scratch storage");
            let allocation_size = round_to_8(foreign.signature.return_type.size()).max(8);
            asm.mov(rdi, allocation_size as i64).map_err(err)?;
            let call_index = asm.instructions().len();
            asm.call(fn_start).map_err(err)?;
            pending.push((call_index, 1, RelocKind::Plt32, "malloc".to_string(), -4));
            asm.mov(qword_ptr(rbp + scratch), rax).map_err(err)?;
        }

        if plan.stack_size > 0 {
            asm.sub(rsp, plan.stack_size as i32).map_err(err)?;
        }

        // Materialize stack arguments before register arguments so scratch use
        // cannot overwrite an already assigned ABI register.
        for ((ty, location), vreg) in foreign
            .signature
            .params
            .iter()
            .zip(plan.args.iter())
            .zip(arg_regs.iter())
        {
            let SysvArgLocation::Stack { offset } = location else {
                continue;
            };
            match ty {
                AbiType::Aggregate { .. } => {
                    asm.mov(r10, slot(*vreg)).map_err(err)?;
                    emit_mem_copy(asm, rsp, *offset as i32, r10, 0, ty.size())?;
                }
                AbiType::Float32 => {
                    asm.movq(xmm15, slot(*vreg)).map_err(err)?;
                    asm.cvtsd2ss(xmm15, xmm15).map_err(err)?;
                    asm.movss(dword_ptr(rsp + *offset as i32), xmm15)
                        .map_err(err)?;
                }
                AbiType::Float64 | AbiType::Integer { .. } | AbiType::Pointer => {
                    asm.mov(rax, slot(*vreg)).map_err(err)?;
                    asm.mov(qword_ptr(rsp + *offset as i32), rax).map_err(err)?;
                }
                AbiType::Void => {
                    return Err(BackendError(
                        "void cannot be a foreign argument".to_string(),
                    ));
                }
            }
        }

        for ((ty, location), vreg) in foreign
            .signature
            .params
            .iter()
            .zip(plan.args.iter())
            .zip(arg_regs.iter())
        {
            let SysvArgLocation::Registers(pieces) = location else {
                continue;
            };
            match ty {
                AbiType::Aggregate { .. } => {
                    asm.mov(r10, slot(*vreg)).map_err(err)?;
                    for (piece_index, piece) in pieces.iter().enumerate() {
                        let offset = (piece_index * 8) as i32;
                        let piece_size = ty.size().saturating_sub(piece_index * 8).min(8);
                        match piece {
                            SysvPiece::Gp(reg) => {
                                emit_load_aggregate_bits(asm, r10, offset, piece_size)?;
                                asm.mov(SYSV_REGS[*reg], rax).map_err(err)?;
                            }
                            SysvPiece::Sse(reg) => emit_load_sse_piece(
                                asm,
                                SYSV_XMM_REGS[*reg],
                                r10,
                                offset,
                                piece_size,
                            )?,
                        }
                    }
                }
                AbiType::Float64 => {
                    let [SysvPiece::Sse(reg)] = pieces.as_slice() else {
                        return Err(BackendError("invalid SysV f64 classification".to_string()));
                    };
                    asm.movq(SYSV_XMM_REGS[*reg], slot(*vreg)).map_err(err)?;
                }
                AbiType::Float32 => {
                    let [SysvPiece::Sse(reg)] = pieces.as_slice() else {
                        return Err(BackendError("invalid SysV f32 classification".to_string()));
                    };
                    asm.movq(xmm15, slot(*vreg)).map_err(err)?;
                    asm.cvtsd2ss(SYSV_XMM_REGS[*reg], xmm15).map_err(err)?;
                }
                AbiType::Integer { .. } | AbiType::Pointer => {
                    let [SysvPiece::Gp(reg)] = pieces.as_slice() else {
                        return Err(BackendError(
                            "invalid SysV integer classification".to_string(),
                        ));
                    };
                    asm.mov(SYSV_REGS[*reg], slot(*vreg)).map_err(err)?;
                }
                AbiType::Void => {
                    return Err(BackendError(
                        "void cannot be a foreign argument".to_string(),
                    ));
                }
            }
        }

        if matches!(return_class, TypeClass::Memory) {
            let scratch = result_disp.expect("sret foreign result needs scratch storage");
            asm.mov(rdi, qword_ptr(rbp + scratch)).map_err(err)?;
        }
        if foreign.signature.variadic {
            asm.mov(eax, plan.sse_used as i32).map_err(err)?;
        }

        if let Some(function) = indirect_function {
            asm.mov(r11, slot(function)).map_err(err)?;
            asm.call(r11).map_err(err)?;
        } else {
            let call_index = asm.instructions().len();
            asm.call(fn_start).map_err(err)?;
            pending.push((call_index, 1, RelocKind::Plt32, foreign.symbol.clone(), -4));
        }
        if plan.stack_size > 0 {
            asm.add(rsp, plan.stack_size as i32).map_err(err)?;
        }

        match (&foreign.signature.return_type, return_class) {
            (AbiType::Void, _) => {
                asm.xor(rax, rax).map_err(err)?;
                asm.mov(slot(dst), rax).map_err(err)?;
            }
            (AbiType::Integer { bytes, signed }, _) => {
                match (*bytes, *signed) {
                    (1, true) => asm.movsx(rax, al).map_err(err)?,
                    (2, true) => asm.movsx(rax, ax).map_err(err)?,
                    (4, true) => asm.movsxd(rax, eax).map_err(err)?,
                    (1, false) => asm.movzx(rax, al).map_err(err)?,
                    (2, false) => asm.movzx(rax, ax).map_err(err)?,
                    (4, false) => asm.mov(eax, eax).map_err(err)?,
                    _ => {}
                }
                asm.mov(slot(dst), rax).map_err(err)?;
            }
            (AbiType::Pointer, _) => {
                asm.mov(slot(dst), rax).map_err(err)?;
            }
            (AbiType::Float64, _) => {
                asm.movsd_2(slot(dst), xmm0).map_err(err)?;
            }
            (AbiType::Float32, _) => {
                asm.cvtss2sd(xmm15, xmm0).map_err(err)?;
                asm.movsd_2(slot(dst), xmm15).map_err(err)?;
            }
            (AbiType::Aggregate { .. }, TypeClass::Memory) => {
                let scratch = result_disp.expect("aggregate result needs scratch storage");
                asm.mov(rax, qword_ptr(rbp + scratch)).map_err(err)?;
                asm.mov(slot(dst), rax).map_err(err)?;
            }
            (AbiType::Aggregate { .. }, TypeClass::Registers(classes)) => {
                let scratch = result_disp.expect("aggregate result needs scratch storage");
                asm.mov(r10, qword_ptr(rbp + scratch)).map_err(err)?;
                asm.mov(r11, rax).map_err(err)?;
                for (piece_index, class) in classes.iter().enumerate().rev() {
                    let offset = (piece_index * 8) as i32;
                    let piece_size = foreign
                        .signature
                        .return_type
                        .size()
                        .saturating_sub(piece_index * 8)
                        .min(8);
                    match class {
                        EightbyteClass::Integer => {
                            let gp = classes[..=piece_index]
                                .iter()
                                .filter(|class| **class == EightbyteClass::Integer)
                                .count()
                                - 1;
                            let reg = [r11, rdx][gp];
                            asm.mov(rax, reg).map_err(err)?;
                            emit_store_aggregate_bits(asm, r10, offset, piece_size)?;
                        }
                        EightbyteClass::Sse => {
                            let sse = classes[..=piece_index]
                                .iter()
                                .filter(|class| **class == EightbyteClass::Sse)
                                .count()
                                - 1;
                            let reg = [xmm0, xmm1][sse];
                            emit_store_sse_piece(asm, r10, offset, reg, piece_size)?;
                        }
                    }
                }
                asm.mov(slot(dst), r10).map_err(err)?;
            }
        }
        Ok(())
    }

    fn emit_sysv_export_return(
        &self,
        asm: &mut CodeAssembler,
        return_reg: u8,
        export: &ForeignSymbol,
        layout: &AbiFrameLayout,
    ) -> Result<(), BackendError> {
        let err = |error: IcedError| BackendError(error.to_string());
        match (
            &export.signature.return_type,
            classify(&export.signature.return_type),
        ) {
            (AbiType::Void, _) => asm.xor(rax, rax).map_err(err)?,
            (AbiType::Integer { .. } | AbiType::Pointer, _) => {
                asm.mov(rax, slot(return_reg)).map_err(err)?;
            }
            (AbiType::Float64, _) => {
                asm.movq(xmm0, slot(return_reg)).map_err(err)?;
            }
            (AbiType::Float32, _) => {
                asm.movq(xmm15, slot(return_reg)).map_err(err)?;
                asm.cvtsd2ss(xmm0, xmm15).map_err(err)?;
            }
            (AbiType::Aggregate { .. }, TypeClass::Memory) => {
                let sret = layout
                    .export_sret_disp
                    .expect("SysV aggregate export return needs sret storage");
                asm.mov(r10, qword_ptr(rbp + sret)).map_err(err)?;
                asm.mov(r11, slot(return_reg)).map_err(err)?;
                emit_mem_copy(asm, r10, 0, r11, 0, export.signature.return_type.size())?;
                asm.mov(rax, r10).map_err(err)?;
            }
            (AbiType::Aggregate { .. }, TypeClass::Registers(classes)) => {
                asm.mov(r10, slot(return_reg)).map_err(err)?;
                for (piece_index, class) in classes.iter().enumerate().rev() {
                    let offset = (piece_index * 8) as i32;
                    let piece_size = export
                        .signature
                        .return_type
                        .size()
                        .saturating_sub(piece_index * 8)
                        .min(8);
                    match class {
                        EightbyteClass::Integer => {
                            let gp = classes[..=piece_index]
                                .iter()
                                .filter(|class| **class == EightbyteClass::Integer)
                                .count()
                                - 1;
                            let reg = [rax, rdx][gp];
                            emit_load_aggregate_bits(asm, r10, offset, piece_size)?;
                            if reg != rax {
                                asm.mov(reg, rax).map_err(err)?;
                            }
                        }
                        EightbyteClass::Sse => {
                            let sse = classes[..=piece_index]
                                .iter()
                                .filter(|class| **class == EightbyteClass::Sse)
                                .count()
                                - 1;
                            let reg = [xmm0, xmm1][sse];
                            emit_load_sse_piece(asm, reg, r10, offset, piece_size)?;
                        }
                    }
                }
            }
        }
        asm.mov(rsp, rbp).map_err(err)?;
        asm.pop(rbp).map_err(err)?;
        asm.ret().map_err(err)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_instr(
        &self,
        asm: &mut CodeAssembler,
        instr: &crate::bytecode::Instruction,
        chunk: &Chunk,
        qzi_idx: usize,
        op: Option<Opcode>,
        pending: &mut Vec<(usize, usize, RelocKind, String, i64)>,
        label_map: &HashMap<usize, CodeLabel>,
        fn_start: CodeLabel,
    ) -> Result<(), BackendError> {
        // Instructions not listed below leave the cache cleared.
        let rax_holds = self.rax_slot.take();
        let is_win64 = self.target.abi == Abi::Win64;
        let is_netbsd = self.target.os == crate::backend::target::Os::NetBsd;
        // x86_64-none has no system calls: console I/O and exit call the C
        // functions `write`, `read` and `exit` the freestanding image supplies
        // (as it supplies `malloc` and `free`).
        let is_freestanding = self.target.os == crate::backend::target::Os::None;
        // Linux executables without libc use the embedded clone/futex threads.
        // With libc, pthreads keep libc's per-thread state valid; objects and
        // libraries (no entry stub) may be linked into a libc program.
        let uses_embedded_threads = self.target.os == crate::backend::target::Os::Linux
            && !self.target.libc
            && self.target.emit_start;
        let err = |e: IcedError| BackendError(e.to_string());

        macro_rules! emit {
            ($e:expr) => {
                $e.map_err(err)?
            };
        }

        // Record asm instruction index, add reloc entry, and return the used label.
        macro_rules! call_ext {
            ($sym:expr, $kind:expr) => {{
                let idx = asm.instructions().len();
                emit!(asm.call(fn_start));
                pending.push((idx, 1, $kind, $sym, -4));
            }};
        }

        // NetBSD libc calls return -1 and set errno; intrinsics report
        // -errno like Linux syscalls (std maps those codes). `$wide`: the
        // result is a 64-bit count (read/write), else a 32-bit status.
        // Called at the same stack depth as the libc call before it.
        macro_rules! netbsd_errno_result {
            ($wide:expr) => {{
                let mut done = asm.create_label();
                if $wide {
                    emit!(asm.cmp(rax, -1i32));
                } else {
                    emit!(asm.cmp(eax, -1i32));
                }
                emit!(asm.jne(done));
                call_ext!("__errno".into(), RelocKind::Plt32);
                emit!(asm.mov(eax, dword_ptr(rax)));
                emit!(asm.neg(eax));
                emit!(asm.movsxd(rax, eax));
                emit!(asm.set_label(&mut done));
                if !$wide {
                    emit!(asm.movsxd(rax, eax));
                }
            }};
        }

        macro_rules! lea_rip {
            ($reg:expr, $sym:expr) => {{
                let idx = asm.instructions().len();
                emit!(asm.lea($reg, qword_ptr(fn_start)));
                pending.push((idx, 3, RelocKind::Pc32, $sym, -4));
            }};
        }

        match op {
            Some(Opcode::Nop) => {
                emit!(asm.nop());
            }

            Some(Opcode::Trap) => {
                emit!(asm.ud2());
            }

            // ── Cleanup pads (D-041) ─────────────────────────────────────
            Some(Opcode::SetPad) => {
                let target = instr.ri16().1;
                if target == crate::bytecode::chunk::NO_PAD {
                    emit!(asm.mov(qword_ptr(rbp + PAD_SLOT_DISP), 0i32));
                } else {
                    let label = *label_map
                        .get(&(target as usize))
                        .ok_or_else(|| BackendError(format!("cleanup pad {target} has no label")))?;
                    emit!(asm.lea(rax, qword_ptr(label)));
                    emit!(asm.mov(qword_ptr(rbp + PAD_SLOT_DISP), rax));
                }
            }
            // Entered by `call` from the unwinder with `rbp` = this frame and
            // the stack already aligned for the drops' calls.
            Some(Opcode::PadBegin) => {
                // PAD_MAGIC as a real instruction (raw bytes would shift the
                // assembler's instruction indices used by relocations).
                emit!(asm.nop_1(dword_ptr(rax + 0x51)));
            }
            Some(Opcode::PadEnd) => {
                emit!(asm.ret());
            }

            Some(Opcode::Mov) => {
                let (dst, src, _) = instr.rrr();
                if rax_holds != Some(src) {
                    emit!(asm.mov(rax, slot(src)));
                }
                emit!(asm.mov(slot(dst), rax));
                self.rax_slot.set(Some(dst));
            }

            Some(Opcode::MovI) => {
                // A sign-extended imm32 store needs no scratch register and
                // avoids the 10-byte `movabs`.
                let (dst, imm) = instr.ri16();
                emit!(asm.mov(slot(dst), imm as i32));
            }

            Some(Opcode::MovConst) => {
                let (dst, idx) = instr.ri16();
                match chunk.constants.get(idx as usize) {
                    Some(ConstPoolEntry::Int(n)) => {
                        if let Ok(small) = i32::try_from(*n) {
                            emit!(asm.mov(slot(dst), small));
                        } else {
                            emit!(asm.mov(rax, *n));
                            emit!(asm.mov(slot(dst), rax));
                        }
                    }
                    Some(ConstPoolEntry::Float(f)) => {
                        let bits = f.to_bits() as i64;
                        if let Ok(small) = i32::try_from(bits) {
                            emit!(asm.mov(slot(dst), small));
                        } else {
                            emit!(asm.mov(rax, bits));
                            emit!(asm.mov(slot(dst), rax));
                        }
                    }
                    Some(ConstPoolEntry::Str(_) | ConstPoolEntry::Bytes(_)) => {
                        if let Some(sym) = self.str_syms.get(idx as usize).and_then(|s| s.as_ref())
                        {
                            lea_rip!(rax, sym.clone());
                            emit!(asm.mov(slot(dst), rax));
                        }
                    }
                    Some(ConstPoolEntry::FnAddr(name)) => {
                        // Look up the function symbol name. FnAddr stores the raw function name;
                        // the symbol may have __quazi_intr_ prefix or safe-label mangling.
                        let sym = self
                            .fn_table
                            .iter()
                            .find(|s| {
                                s == &name
                                    || s.trim_start_matches("__quazi_intr_") == name
                                    || s.trim_start_matches("__quazi_intr_") == safe_fn_label(name)
                            })
                            .cloned()
                            .unwrap_or_else(|| safe_fn_label(name));
                        lea_rip!(rax, sym);
                        emit!(asm.mov(slot(dst), rax));
                    }
                    Some(ConstPoolEntry::Vtable(layout)) => {
                        lea_rip!(rax, layout.symbol());
                        emit!(asm.mov(slot(dst), rax));
                    }
                    Some(ConstPoolEntry::VtableAddr(_, _)) => {
                        return Err(BackendError(
                            "vtable lacks retained method layout; rebuild this artifact from source with the current compiler".to_string(),
                        ));
                    }
                    Some(ConstPoolEntry::ForeignGlobal(global)) => {
                        lea_rip!(rax, global.symbol.clone());
                        emit!(asm.mov(slot(dst), rax));
                    }
                    Some(ConstPoolEntry::ForeignSymbol(_)) => {
                        return Err(BackendError(
                            "encoder: foreign symbol used as a runtime constant".to_string(),
                        ));
                    }
                    None => {
                        emit!(asm.xor(rax, rax));
                        emit!(asm.mov(slot(dst), rax));
                    }
                }
            }

            Some(Opcode::Add) => {
                let (dst, s1, s2) = instr.rrr();
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    emit!(asm.movq(xmm0, slot(s1)));
                    emit!(asm.movq(xmm1, slot(s2)));
                    emit!(asm.addsd(xmm0, xmm1));
                    emit!(asm.movq(slot(dst), xmm0));
                } else {
                    if rax_holds != Some(s1) {
                        emit!(asm.mov(rax, slot(s1)));
                    }
                    emit!(asm.add(rax, slot(s2)));
                    emit!(asm.mov(slot(dst), rax));
                    self.rax_slot.set(Some(dst));
                }
            }

            Some(Opcode::Sub) => {
                let (dst, s1, s2) = instr.rrr();
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    emit!(asm.movq(xmm0, slot(s1)));
                    emit!(asm.movq(xmm1, slot(s2)));
                    emit!(asm.subsd(xmm0, xmm1));
                    emit!(asm.movq(slot(dst), xmm0));
                } else {
                    if rax_holds != Some(s1) {
                        emit!(asm.mov(rax, slot(s1)));
                    }
                    emit!(asm.sub(rax, slot(s2)));
                    emit!(asm.mov(slot(dst), rax));
                    self.rax_slot.set(Some(dst));
                }
            }

            Some(Opcode::Mul | Opcode::Div | Opcode::Mod)
                if crate::bytecode::instruction::power_of_two_operand(instr).is_some() =>
            {
                // Strength reduction: the second operand is a proven 2^k.
                let (dst, s1, _) = instr.rrr();
                let k = crate::bytecode::instruction::power_of_two_operand(instr).unwrap_or(0);
                let unsigned = instr.flags & crate::bytecode::instruction::UNSIGNED_FLAG != 0;
                emit!(asm.mov(rax, slot(s1)));
                match op {
                    Some(Opcode::Mul) => emit!(asm.shl(rax, k)),
                    Some(Opcode::Div) if unsigned => emit!(asm.shr(rax, k)),
                    Some(Opcode::Mod) if unsigned => {
                        emit!(asm.mov(rcx, ((1u128 << k) - 1) as u64));
                        emit!(asm.and(rax, rcx));
                    }
                    _ if k > 0 => {
                        // Signed: bias negative dividends by 2^k - 1 so the
                        // arithmetic shift truncates toward zero like idiv.
                        emit!(asm.mov(rcx, rax));
                        emit!(asm.sar(rcx, 63u32));
                        emit!(asm.shr(rcx, 64 - k));
                        emit!(asm.add(rcx, rax));
                        emit!(asm.sar(rcx, k));
                        if op == Some(Opcode::Div) {
                            emit!(asm.mov(rax, rcx));
                        } else {
                            emit!(asm.shl(rcx, k));
                            emit!(asm.sub(rax, rcx));
                        }
                    }
                    // Division by 1 keeps the dividend; remainder is 0.
                    _ if op == Some(Opcode::Mod) => emit!(asm.xor(eax, eax)),
                    _ => {}
                }
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::Mul) => {
                let (dst, s1, s2) = instr.rrr();
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    emit!(asm.movq(xmm0, slot(s1)));
                    emit!(asm.movq(xmm1, slot(s2)));
                    emit!(asm.mulsd(xmm0, xmm1));
                    emit!(asm.movq(slot(dst), xmm0));
                } else {
                    emit!(asm.mov(rax, slot(s1)));
                    emit!(asm.imul_2(rax, slot(s2)));
                    emit!(asm.mov(slot(dst), rax));
                }
            }

            Some(Opcode::Div) => {
                let (dst, s1, s2) = instr.rrr();
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    emit!(asm.movq(xmm0, slot(s1)));
                    emit!(asm.movq(xmm1, slot(s2)));
                    emit!(asm.divsd(xmm0, xmm1));
                    emit!(asm.movq(slot(dst), xmm0));
                } else {
                    emit!(asm.mov(rax, slot(s1)));
                    if instr.flags & crate::bytecode::instruction::UNSIGNED_FLAG != 0 {
                        emit!(asm.xor(edx, edx));
                        emit!(asm.div(slot(s2)));
                    } else {
                        let mut normal_division = asm.create_label();
                        let mut division_done = asm.create_label();
                        emit!(asm.mov(rcx, i64::MIN));
                        emit!(asm.cmp(rax, rcx));
                        emit!(asm.jne(normal_division));
                        emit!(asm.cmp(slot(s2), -1i32));
                        emit!(asm.jne(normal_division));
                        emit!(asm.jmp(division_done));
                        emit!(asm.set_label(&mut normal_division));
                        emit!(asm.cqo());
                        emit!(asm.idiv(slot(s2)));
                        emit!(asm.set_label(&mut division_done));
                    }
                    emit!(asm.mov(slot(dst), rax));
                }
            }

            Some(Opcode::Mod) => {
                let (dst, s1, s2) = instr.rrr();
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    // FPREM uses a quotient truncated toward zero, matching
                    // source floating %. Guard invalid operands so C2 is
                    // defined on every iteration of the reduction loop.
                    let mut invalid = asm.create_label();
                    let mut dividend = asm.create_label();
                    let mut reduce = asm.create_label();
                    let mut done = asm.create_label();
                    emit!(asm.mov(rax, slot(s1)));
                    emit!(asm.mov(rcx, slot(s2)));
                    emit!(asm.mov(rdx, 0x7fff_ffff_ffff_ffff_u64));
                    emit!(asm.and(rax, rdx));
                    emit!(asm.and(rcx, rdx));
                    emit!(asm.mov(rdx, 0x7ff0_0000_0000_0000_u64));
                    emit!(asm.cmp(rax, rdx));
                    emit!(asm.jae(invalid));
                    emit!(asm.test(rcx, rcx));
                    emit!(asm.jz(invalid));
                    emit!(asm.cmp(rcx, rdx));
                    emit!(asm.ja(invalid));
                    emit!(asm.je(dividend));
                    emit!(asm.fld(slot(s2)));
                    emit!(asm.fld(slot(s1)));
                    emit!(asm.set_label(&mut reduce));
                    emit!(asm.fprem());
                    emit!(asm.fnstsw(ax));
                    emit!(asm.test(ax, 0x0400i32));
                    emit!(asm.jnz(reduce));
                    emit!(asm.fstp(slot(dst)));
                    emit!(asm.fstp(st0));
                    emit!(asm.jmp(done));
                    emit!(asm.set_label(&mut invalid));
                    emit!(asm.mov(rax, f64::NAN.to_bits()));
                    emit!(asm.mov(slot(dst), rax));
                    emit!(asm.jmp(done));
                    emit!(asm.set_label(&mut dividend));
                    emit!(asm.mov(rax, slot(s1)));
                    emit!(asm.mov(slot(dst), rax));
                    emit!(asm.set_label(&mut done));
                } else {
                    emit!(asm.mov(rax, slot(s1)));
                    if instr.flags & crate::bytecode::instruction::UNSIGNED_FLAG != 0 {
                        emit!(asm.xor(edx, edx));
                        emit!(asm.div(slot(s2)));
                    } else {
                        let mut normal_division = asm.create_label();
                        let mut division_done = asm.create_label();
                        emit!(asm.mov(rcx, i64::MIN));
                        emit!(asm.cmp(rax, rcx));
                        emit!(asm.jne(normal_division));
                        emit!(asm.cmp(slot(s2), -1i32));
                        emit!(asm.jne(normal_division));
                        emit!(asm.xor(edx, edx));
                        emit!(asm.jmp(division_done));
                        emit!(asm.set_label(&mut normal_division));
                        emit!(asm.cqo());
                        emit!(asm.idiv(slot(s2)));
                        emit!(asm.set_label(&mut division_done));
                    }
                    emit!(asm.mov(slot(dst), rdx));
                }
            }

            Some(Opcode::Neg) => {
                let (dst, src, _) = instr.rrr();
                emit!(asm.mov(rax, slot(src)));
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    emit!(asm.mov(rcx, 0x8000_0000_0000_0000_u64));
                    emit!(asm.xor(rax, rcx));
                } else {
                    emit!(asm.neg(rax));
                }
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::Not) => {
                let (dst, src, _) = instr.rrr();
                emit!(asm.mov(rax, slot(src)));
                emit!(asm.not(rax));
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::Inc) => {
                let (dst, _, _) = instr.rrr();
                emit!(asm.inc(slot(dst)));
            }

            Some(Opcode::Dec) => {
                let (dst, _, _) = instr.rrr();
                emit!(asm.dec(slot(dst)));
            }

            Some(Opcode::And) => {
                let (dst, s1, s2) = instr.rrr();
                emit!(asm.mov(rax, slot(s1)));
                emit!(asm.and(rax, slot(s2)));
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::Or) => {
                let (dst, s1, s2) = instr.rrr();
                emit!(asm.mov(rax, slot(s1)));
                emit!(asm.or(rax, slot(s2)));
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::Xor) => {
                let (dst, s1, s2) = instr.rrr();
                emit!(asm.mov(rax, slot(s1)));
                emit!(asm.xor(rax, slot(s2)));
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::Shl) => {
                let (dst, s1, s2) = instr.rrr();
                emit!(asm.mov(rax, slot(s1)));
                emit!(asm.mov(rcx, slot(s2)));
                emit!(asm.shl(rax, cl));
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::Shr) => {
                let (dst, s1, s2) = instr.rrr();
                emit!(asm.mov(rax, slot(s1)));
                emit!(asm.mov(rcx, slot(s2)));
                emit!(asm.shr(rax, cl));
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::Sar) => {
                let (dst, s1, s2) = instr.rrr();
                emit!(asm.mov(rax, slot(s1)));
                emit!(asm.mov(rcx, slot(s2)));
                emit!(asm.sar(rax, cl));
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::Pow) => {
                let (dst, s1, s2) = instr.rrr();
                float_power::emit(asm, slot(dst), slot(s1), slot(s2), instr.flags)?;
            }

            Some(Opcode::Cmp) => {
                let (_, s1, s2) = instr.rrr();
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    emit!(asm.movq(xmm0, slot(s1)));
                    emit!(asm.movq(xmm1, slot(s2)));
                    emit!(asm.ucomisd(xmm0, xmm1));
                } else {
                    if rax_holds != Some(s1) {
                        emit!(asm.mov(rax, slot(s1)));
                    }
                    emit!(asm.cmp(rax, slot(s2)));
                    // `cmp` leaves rax unchanged.
                    self.rax_slot.set(Some(s1));
                }
            }

            Some(Opcode::Jmp) => {
                let (_, target) = instr.ri16();
                let lbl = *label_map
                    .get(&(target as usize))
                    .expect("Jmp target missing label");
                emit!(asm.jmp(lbl));
            }
            Some(Opcode::Je) => {
                let (_, t) = instr.ri16();
                let lbl = *label_map.get(&(t as usize)).expect("Je target");
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    let mut unordered = asm.create_label();
                    emit!(asm.jp(unordered));
                    emit!(asm.je(lbl));
                    emit!(asm.set_label(&mut unordered));
                } else {
                    emit!(asm.je(lbl));
                }
            }
            Some(Opcode::Jne) => {
                let (_, t) = instr.ri16();
                let lbl = *label_map.get(&(t as usize)).expect("Jne target");
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    emit!(asm.jp(lbl));
                }
                emit!(asm.jne(lbl));
            }
            Some(Opcode::Jg) => {
                let (_, t) = instr.ri16();
                let lbl = *label_map.get(&(t as usize)).expect("Jg target");
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    if instr.flags & crate::bytecode::instruction::NEGATED_COMPARE_FLAG != 0 {
                        emit!(asm.jp(lbl));
                    }
                    emit!(asm.ja(lbl));
                } else {
                    if instr.flags & crate::bytecode::instruction::UNSIGNED_FLAG != 0 {
                        emit!(asm.ja(lbl));
                    } else {
                        emit!(asm.jg(lbl));
                    }
                }
            }
            Some(Opcode::Jge) => {
                let (_, t) = instr.ri16();
                let lbl = *label_map.get(&(t as usize)).expect("Jge target");
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    if instr.flags & crate::bytecode::instruction::NEGATED_COMPARE_FLAG != 0 {
                        emit!(asm.jp(lbl));
                    }
                    emit!(asm.jae(lbl));
                } else {
                    if instr.flags & crate::bytecode::instruction::UNSIGNED_FLAG != 0 {
                        emit!(asm.jae(lbl));
                    } else {
                        emit!(asm.jge(lbl));
                    }
                }
            }
            Some(Opcode::Jl) => {
                let (_, t) = instr.ri16();
                let lbl = *label_map.get(&(t as usize)).expect("Jl target");
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    if instr.flags & crate::bytecode::instruction::NEGATED_COMPARE_FLAG != 0 {
                        emit!(asm.jp(lbl));
                        emit!(asm.jb(lbl));
                    } else {
                        let mut unordered = asm.create_label();
                        emit!(asm.jp(unordered));
                        emit!(asm.jb(lbl));
                        emit!(asm.set_label(&mut unordered));
                    }
                } else {
                    if instr.flags & crate::bytecode::instruction::UNSIGNED_FLAG != 0 {
                        emit!(asm.jb(lbl));
                    } else {
                        emit!(asm.jl(lbl));
                    }
                }
            }
            Some(Opcode::Jle) => {
                let (_, t) = instr.ri16();
                let lbl = *label_map.get(&(t as usize)).expect("Jle target");
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0 {
                    if instr.flags & crate::bytecode::instruction::NEGATED_COMPARE_FLAG != 0 {
                        emit!(asm.jp(lbl));
                        emit!(asm.jbe(lbl));
                    } else {
                        let mut unordered = asm.create_label();
                        emit!(asm.jp(unordered));
                        emit!(asm.jbe(lbl));
                        emit!(asm.set_label(&mut unordered));
                    }
                } else {
                    if instr.flags & crate::bytecode::instruction::UNSIGNED_FLAG != 0 {
                        emit!(asm.jbe(lbl));
                    } else {
                        emit!(asm.jle(lbl));
                    }
                }
            }
            Some(Opcode::Ja) => {
                let (_, t) = instr.ri16();
                let lbl = *label_map.get(&(t as usize)).expect("Ja target");
                emit!(asm.ja(lbl));
            }
            Some(Opcode::Jb) => {
                let (_, t) = instr.ri16();
                let lbl = *label_map.get(&(t as usize)).expect("Jb target");
                emit!(asm.jb(lbl));
            }

            Some(Opcode::Jz) => {
                let (reg, target) = instr.ri16();
                let lbl = *label_map.get(&(target as usize)).expect("Jz target");
                if rax_holds == Some(reg) {
                    emit!(asm.test(rax, rax));
                } else {
                    emit!(asm.cmp(slot(reg), 0i32));
                }
                emit!(asm.je(lbl));
                // The fall-through path still has rax as before.
                self.rax_slot.set(rax_holds);
            }

            Some(Opcode::Jnz) => {
                let (reg, target) = instr.ri16();
                let lbl = *label_map.get(&(target as usize)).expect("Jnz target");
                if rax_holds == Some(reg) {
                    emit!(asm.test(rax, rax));
                } else {
                    emit!(asm.cmp(slot(reg), 0i32));
                }
                emit!(asm.jne(lbl));
                // The fall-through path still has rax as before.
                self.rax_slot.set(rax_holds);
            }

            Some(Opcode::Ret) => {
                let result_slots = instr.flags as usize;
                if result_slots > 1 {
                    // r0 holds the hidden sret pointer; r1..rN hold the result.
                    // Caller stack slots grow downward, so slot(base+offset) lives
                    // at address base - offset*8. Write the result block in that
                    // order so the caller's reserved block is contiguous by register
                    // number.
                    let sret_ptr = instr.ops[0];
                    emit!(asm.mov(r10, slot(sret_ptr)));
                    for offset in 0..result_slots {
                        emit!(asm.mov(rax, slot((1 + offset) as u8)));
                        emit!(asm.mov(qword_ptr(r10 - (offset * 8) as i32), rax));
                    }
                } else if rax_holds != Some(instr.ops[0]) {
                    emit!(asm.mov(rax, slot(instr.ops[0])));
                }
                emit!(asm.leave()); // mov rsp, rbp; pop rbp
                emit!(asm.ret());
            }

            Some(Opcode::Lea) => {
                let (dst, base, offset) = instr.mem();
                // Load address of stack slot (base reg), then add field offset.
                emit!(asm.lea(rax, slot(base)));
                if offset != 0 {
                    emit!(asm.add(rax, offset as i32));
                }
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::Load) => {
                let (dst, base, offset) = instr.mem();
                emit!(asm.mov(rax, slot(base)));
                if offset != 0 {
                    emit!(asm.add(rax, offset as i32));
                }
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0
                    && instr.mem_width() == MemWidth::Dword
                {
                    emit!(asm.movss(xmm0, dword_ptr(rax)));
                    emit!(asm.cvtss2sd(xmm0, xmm0));
                    emit!(asm.movsd_2(slot(dst), xmm0));
                    return Ok(());
                }
                match (instr.mem_width(), instr.mem_signed()) {
                    (MemWidth::Byte, false) => emit!(asm.movzx(rcx, byte_ptr(rax))),
                    (MemWidth::Byte, true) => emit!(asm.movsx(rcx, byte_ptr(rax))),
                    (MemWidth::Word, false) => emit!(asm.movzx(rcx, word_ptr(rax))),
                    (MemWidth::Word, true) => emit!(asm.movsx(rcx, word_ptr(rax))),
                    (MemWidth::Dword, false) => emit!(asm.mov(ecx, dword_ptr(rax))),
                    (MemWidth::Dword, true) => emit!(asm.movsxd(rcx, dword_ptr(rax))),
                    (MemWidth::Qword, _) => emit!(asm.mov(rcx, qword_ptr(rax))),
                }
                emit!(asm.mov(slot(dst), rcx));
            }

            Some(Opcode::Store) => {
                let (src, base, offset) = instr.mem();
                emit!(asm.mov(rax, slot(base)));
                if offset != 0 {
                    emit!(asm.add(rax, offset as i32));
                }
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0
                    && instr.mem_width() == MemWidth::Dword
                {
                    emit!(asm.movq(xmm0, slot(src)));
                    emit!(asm.cvtsd2ss(xmm0, xmm0));
                    emit!(asm.movss(dword_ptr(rax), xmm0));
                    return Ok(());
                }
                emit!(asm.mov(rcx, slot(src)));
                match instr.mem_width() {
                    MemWidth::Byte => emit!(asm.mov(byte_ptr(rax), cl)),
                    MemWidth::Word => emit!(asm.mov(word_ptr(rax), cx)),
                    MemWidth::Dword => emit!(asm.mov(dword_ptr(rax), ecx)),
                    MemWidth::Qword => emit!(asm.mov(qword_ptr(rax), rcx)),
                }
            }

            Some(Opcode::ArrayStore) => {
                // RRR: ops[0]=val_base, ops[1]=base_ptr, ops[2]=idx
                // flags = number of slots in the element value.
                let (val, base, idx) = instr.rrr();
                let slots = instr.flags as usize;
                let slots = if slots == 0 { 1 } else { slots };
                emit!(asm.mov(rax, slot(base)));
                emit!(asm.mov(rcx, slot(idx)));
                if slots > 1 {
                    emit!(asm.mov(rdx, (slots * 8) as i64));
                    emit!(asm.imul_2(rcx, rdx));
                } else {
                    emit!(asm.shl(rcx, 3i32));
                }
                emit!(asm.add(rax, rcx));
                for offset in 0..slots {
                    emit!(asm.mov(rdx, slot(val + offset as u8)));
                    emit!(asm.mov(qword_ptr(rax + (offset * 8) as i32), rdx));
                }
            }

            Some(Opcode::ArrayLoad) => {
                // RRR: ops[0]=dst_base, ops[1]=base_ptr, ops[2]=idx
                // flags = number of slots in the element value.
                // For multi-slot elements dst_base holds the hidden sret pointer
                // provided by the caller; copy the element into that buffer.
                let (dst, base, idx) = instr.rrr();
                let slots = instr.flags as usize;
                let slots = if slots == 0 { 1 } else { slots };
                if slots > 1 {
                    emit!(asm.mov(rdi, slot(dst))); // sret pointer
                    emit!(asm.mov(rax, slot(base)));
                    emit!(asm.mov(rcx, slot(idx)));
                    emit!(asm.mov(rdx, (slots * 8) as i64));
                    emit!(asm.imul_2(rcx, rdx));
                    emit!(asm.add(rax, rcx));
                    for offset in 0..slots {
                        emit!(asm.mov(rdx, qword_ptr(rax + (offset * 8) as i32)));
                        // Register blocks grow downward in the stack frame.
                        // `dst` points at the first slot, so later slots must
                        // follow the same descending-address convention as Ret.
                        emit!(asm.mov(qword_ptr(rdi - (offset * 8) as i32), rdx));
                    }
                } else {
                    emit!(asm.mov(rax, slot(base)));
                    emit!(asm.mov(rcx, slot(idx)));
                    emit!(asm.shl(rcx, 3i32));
                    emit!(asm.add(rax, rcx));
                    emit!(asm.mov(rax, qword_ptr(rax)));
                    emit!(asm.mov(slot(dst), rax));
                }
            }

            Some(Opcode::ContiguousElementAddr) => {
                let (dst, base, idx, len) = instr.rrrr();
                let stride = instr.flags as i64;
                if stride == 0 {
                    return Err(BackendError(
                        "checked contiguous-element address has zero stride".to_string(),
                    ));
                }
                let mut in_bounds = asm.create_label();
                let mut done = asm.create_label();
                emit!(asm.mov(rcx, slot(idx)));
                emit!(asm.cmp(rcx, slot(len)));
                emit!(asm.jb(in_bounds));
                emit!(asm.ud2());
                emit!(asm.jmp(done));
                emit!(asm.set_label(&mut in_bounds));
                emit!(asm.mov(rax, slot(base)));
                if stride == 1 {
                    emit!(asm.shl(rcx, 3i32));
                } else {
                    emit!(asm.mov(rdx, stride * 8));
                    emit!(asm.imul_2(rcx, rdx));
                }
                emit!(asm.add(rax, rcx));
                emit!(asm.mov(slot(dst), rax));
                emit!(asm.set_label(&mut done));
            }

            Some(Opcode::Syscall) => {
                let (dst, idx) = instr.ri16();
                if self.target.os != crate::backend::target::Os::Linux {
                    return Err(BackendError(
                        "@syscall is Linux-only; use NetBSD libc bindings for x86_64-netbsd".to_string(),
                    ));
                } else {
                    let syscall_num = match chunk.constants.get(idx as usize) {
                        Some(ConstPoolEntry::Int(n)) if *n >= 0 => *n as u64,
                        Some(ConstPoolEntry::Str(s)) => {
                            resolve_x86_64_syscall(s).ok_or_else(|| {
                                BackendError(format!("unknown x86-64 Linux syscall `{s}`"))
                            })?
                        }
                        _ => {
                            return Err(BackendError(
                                "syscall instruction is missing valid number/name metadata"
                                    .to_string(),
                            ));
                        }
                    };
                    let arg_count = instr.flags as usize;
                    for (i, &reg) in SYSCALL_REGS.iter().enumerate().take(arg_count) {
                        emit!(asm.mov(reg, slot(dst + i as u8)));
                    }
                    emit!(asm.mov(rax, syscall_num as i64));
                    emit!(asm.syscall());
                    emit!(asm.mov(slot(dst), rax));
                }
            }

            Some(Opcode::Intrinsic) => {
                let (dst, id) = instr.ri16();
                let arg_count = instr.flags as usize;
                if is_freestanding && let Some(name) = hosted_only_intrinsic(id) {
                    return Err(BackendError(format!(
                        "`{name}` needs an operating system and is not available on x86_64-none"
                    )));
                }
                match id {
                    0 => {
                        // quazi.write(fd, buf, len) → isize
                        if is_win64 {
                            // GetStdHandle: fd 0→STD_INPUT(0xFFFFFFF6), 1→STD_OUTPUT(0xFFFFFFF5), 2→STD_ERROR(0xFFFFFFF4)
                            // Formula: handle_const = -10 - fd  (DWORD, lower 32 bits = Win32 constant)
                            // push -10; pop eax = 3 bytes vs mov rax,-10 = 10 bytes
                            emit!(asm.push(-10i32));
                            emit!(asm.pop(rax));
                            emit!(asm.sub(eax, dword_ptr(rbp + slot_disp(dst))));
                            emit!(asm.mov(ecx, eax)); // GetStdHandle reads DWORD from ecx
                            call_ext!("GetStdHandle".into(), RelocKind::Plt32);
                            // WriteFile(handle, buf, count, &n_written, null)
                            emit!(asm.mov(rcx, rax));
                            if arg_count > 1 {
                                emit!(asm.mov(rdx, slot(dst + 1)));
                            }
                            if arg_count > 2 {
                                emit!(asm.mov(r8, slot(dst + 2)));
                            }
                            // Keep the result outside the callee-owned 32-byte shadow space.
                            // The frame reserves 48 outgoing bytes: shadow space, the fifth
                            // argument, then an 8-byte result scratch slot.
                            emit!(asm.lea(r9, qword_ptr(rsp + 40i32)));
                            emit!(asm.mov(qword_ptr(rsp + 32i32), 0i32));
                            call_ext!("WriteFile".into(), RelocKind::Plt32);
                            let mut failed = asm.create_label();
                            let mut done = asm.create_label();
                            emit!(asm.test(eax, eax));
                            emit!(asm.je(failed));
                            emit!(asm.mov(eax, dword_ptr(rsp + 40i32)));
                            emit!(asm.jmp(done));
                            emit!(asm.set_label(&mut failed));
                            emit!(asm.mov(rax, -1i64));
                            emit!(asm.set_label(&mut done));
                        } else {
                            emit!(asm.mov(rdi, slot(dst)));
                            if arg_count > 1 {
                                emit!(asm.mov(rsi, slot(dst + 1)));
                            }
                            if arg_count > 2 {
                                emit!(asm.mov(rdx, slot(dst + 2)));
                            }
                            if is_netbsd {
                                call_ext!("write".into(), RelocKind::Plt32);
                                netbsd_errno_result!(true);
                            } else if is_freestanding {
                                call_ext!("write".into(), RelocKind::Plt32);
                            } else {
                                emit!(asm.mov(rax, 1i64));
                                emit!(asm.syscall());
                            }
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    1 => {
                        // quazi.read(fd, buf, len) → isize
                        if is_win64 {
                            // GetStdHandle for the fd, then ReadFile
                            emit!(asm.push(-10i32));
                            emit!(asm.pop(rax));
                            emit!(asm.sub(eax, dword_ptr(rbp + slot_disp(dst))));
                            emit!(asm.mov(ecx, eax));
                            call_ext!("GetStdHandle".into(), RelocKind::Plt32);
                            // ReadFile(handle, buf, count, &n_read, null)
                            emit!(asm.mov(rcx, rax));
                            if arg_count > 1 {
                                emit!(asm.mov(rdx, slot(dst + 1)));
                            }
                            if arg_count > 2 {
                                emit!(asm.mov(r8, slot(dst + 2)));
                            }
                            emit!(asm.lea(r9, qword_ptr(rsp + 40i32)));
                            emit!(asm.mov(qword_ptr(rsp + 32i32), 0i32));
                            call_ext!("ReadFile".into(), RelocKind::Plt32);
                            let mut failed = asm.create_label();
                            let mut done = asm.create_label();
                            emit!(asm.test(eax, eax));
                            emit!(asm.je(failed));
                            emit!(asm.mov(eax, dword_ptr(rsp + 40i32)));
                            emit!(asm.jmp(done));
                            emit!(asm.set_label(&mut failed));
                            emit!(asm.mov(rax, -1i64));
                            emit!(asm.set_label(&mut done));
                        } else {
                            emit!(asm.mov(rdi, slot(dst)));
                            if arg_count > 1 {
                                emit!(asm.mov(rsi, slot(dst + 1)));
                            }
                            if arg_count > 2 {
                                emit!(asm.mov(rdx, slot(dst + 2)));
                            }
                            if is_netbsd {
                                call_ext!("read".into(), RelocKind::Plt32);
                                netbsd_errno_result!(true);
                            } else if is_freestanding {
                                call_ext!("read".into(), RelocKind::Plt32);
                            } else {
                                emit!(asm.mov(rax, 0i64));
                                emit!(asm.syscall());
                            }
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    2 => {
                        // quazi.exit(code) → !
                        if is_win64 {
                            if arg_count > 0 {
                                emit!(asm.mov(rcx, slot(dst)));
                            }
                            call_ext!("ExitProcess".into(), RelocKind::Plt32);
                        } else {
                            if arg_count > 0 {
                                emit!(asm.mov(rdi, slot(dst)));
                            }
                            // With libc linked, exit(3) also flushes stdio buffers
                            // that C code (printf, puts) filled.
                            if is_netbsd || is_freestanding || self.target.libc {
                                call_ext!("exit".into(), RelocKind::Plt32);
                            } else {
                                // exit_group ends every thread, like ExitProcess/exit(3).
                                emit!(asm.mov(rax, 231i64));
                                emit!(asm.syscall());
                            }
                        }
                        emit!(asm.xor(rax, rax));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    3 => {
                        // quazi.malloc(size) → ptr
                        if is_win64 {
                            call_ext!("GetProcessHeap".into(), RelocKind::Plt32);
                            emit!(asm.mov(rcx, rax));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.mov(r8, slot(dst)));
                            call_ext!("HeapAlloc".into(), RelocKind::Plt32);
                        } else {
                            emit!(asm.mov(rdi, slot(dst)));
                            call_ext!("malloc".into(), RelocKind::Plt32);
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    4 => {
                        // quazi.free(ptr) → void
                        if is_win64 {
                            call_ext!("GetProcessHeap".into(), RelocKind::Plt32);
                            emit!(asm.mov(rcx, rax));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.mov(r8, slot(dst)));
                            call_ext!("HeapFree".into(), RelocKind::Plt32);
                        } else {
                            emit!(asm.mov(rdi, slot(dst)));
                            call_ext!("free".into(), RelocKind::Plt32);
                        }
                        emit!(asm.xor(rax, rax));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    5 => {
                        // quazi.realloc(ptr, size) → usize
                        if is_win64 {
                            // HeapReAlloc rejects a null block; realloc(NULL, n)
                            // allocates like malloc(n).
                            let mut fresh = asm.create_label();
                            let mut done = asm.create_label();
                            call_ext!("GetProcessHeap".into(), RelocKind::Plt32);
                            emit!(asm.mov(rcx, rax));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.mov(r8, slot(dst)));
                            emit!(asm.test(r8, r8));
                            emit!(asm.jz(fresh));
                            emit!(asm.mov(r9, slot(dst + 1)));
                            call_ext!("HeapReAlloc".into(), RelocKind::Plt32);
                            emit!(asm.jmp(done));
                            emit!(asm.set_label(&mut fresh));
                            emit!(asm.mov(r8, slot(dst + 1)));
                            call_ext!("HeapAlloc".into(), RelocKind::Plt32);
                            emit!(asm.set_label(&mut done));
                        } else {
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.mov(rsi, slot(dst + 1)));
                            call_ext!("realloc".into(), RelocKind::Plt32);
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    6 => {
                        // quazi.memcpy(dst_ptr, src, n) → usize
                        let mut copy = asm.create_label();
                        let mut done = asm.create_label();
                        emit!(asm.mov(rax, slot(dst)));
                        emit!(asm.mov(rcx, slot(dst + 1)));
                        emit!(asm.mov(rdx, slot(dst + 2)));
                        emit!(asm.xor(r8d, r8d));
                        emit!(asm.set_label(&mut copy));
                        emit!(asm.cmp(r8, rdx));
                        emit!(asm.jae(done));
                        emit!(asm.movzx(r9d, byte_ptr(rcx + r8)));
                        emit!(asm.mov(byte_ptr(rax + r8), r9b));
                        emit!(asm.inc(r8));
                        emit!(asm.jmp(copy));
                        emit!(asm.set_label(&mut done));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    7 => {
                        // quazi.memset(ptr, val, n) → usize
                        if is_win64 {
                            emit!(asm.mov(rcx, slot(dst)));
                            emit!(asm.mov(rdx, slot(dst + 1)));
                            emit!(asm.mov(r8, slot(dst + 2)));
                        } else {
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.mov(rsi, slot(dst + 1)));
                            emit!(asm.mov(rdx, slot(dst + 2)));
                        }
                        call_ext!("memset".into(), RelocKind::Plt32);
                        emit!(asm.mov(slot(dst), rax));
                    }
                    8 => {
                        // quazi.memmove(dst_ptr, src, n) → usize
                        if is_win64 {
                            emit!(asm.mov(rcx, slot(dst)));
                            emit!(asm.mov(rdx, slot(dst + 1)));
                            emit!(asm.mov(r8, slot(dst + 2)));
                        } else {
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.mov(rsi, slot(dst + 1)));
                            emit!(asm.mov(rdx, slot(dst + 2)));
                        }
                        call_ext!("memmove".into(), RelocKind::Plt32);
                        emit!(asm.mov(slot(dst), rax));
                    }
                    9 => {
                        // quazi.memcmp(a, b, n) → i32
                        if is_win64 {
                            emit!(asm.mov(rcx, slot(dst)));
                            emit!(asm.mov(rdx, slot(dst + 1)));
                            emit!(asm.mov(r8, slot(dst + 2)));
                        } else {
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.mov(rsi, slot(dst + 1)));
                            emit!(asm.mov(rdx, slot(dst + 2)));
                        }
                        call_ext!("memcmp".into(), RelocKind::Plt32);
                        emit!(asm.mov(slot(dst), rax));
                    }
                    10 => {
                        // quazi.strlen(s) -> usize. Inline it so Linux stays libc-free.
                        let mut loop_lbl = asm.create_label();
                        let mut done_lbl = asm.create_label();
                        emit!(asm.mov(rax, slot(dst)));
                        emit!(asm.xor(rcx, rcx));
                        emit!(asm.set_label(&mut loop_lbl));
                        emit!(asm.movzx(rdx, byte_ptr(rax)));
                        emit!(asm.test(rdx, rdx));
                        emit!(asm.je(done_lbl));
                        emit!(asm.inc(rax));
                        emit!(asm.inc(rcx));
                        emit!(asm.jmp(loop_lbl));
                        emit!(asm.set_label(&mut done_lbl));
                        emit!(asm.mov(slot(dst), rcx));
                    }
                    11 => {
                        // quazi.stderr_write(buf, len) → isize
                        if is_win64 {
                            // GetStdHandle(STD_ERROR_HANDLE = -12 = 0xFFFFFFF4)
                            emit!(asm.push(-12i32));
                            emit!(asm.pop(rcx)); // GetStdHandle reads DWORD from ecx
                            call_ext!("GetStdHandle".into(), RelocKind::Plt32);
                            // WriteFile(handle, buf, count, &n_written, null)
                            emit!(asm.mov(rcx, rax));
                            emit!(asm.mov(rdx, slot(dst)));
                            if arg_count > 1 {
                                emit!(asm.mov(r8, slot(dst + 1)));
                            }
                            emit!(asm.lea(r9, qword_ptr(rsp + 40i32)));
                            emit!(asm.mov(qword_ptr(rsp + 32i32), 0i32));
                            call_ext!("WriteFile".into(), RelocKind::Plt32);
                            let mut failed = asm.create_label();
                            let mut done = asm.create_label();
                            emit!(asm.test(eax, eax));
                            emit!(asm.je(failed));
                            emit!(asm.mov(eax, dword_ptr(rsp + 40i32)));
                            emit!(asm.jmp(done));
                            emit!(asm.set_label(&mut failed));
                            emit!(asm.mov(rax, -1i64));
                            emit!(asm.set_label(&mut done));
                            emit!(asm.mov(slot(dst), rax));
                        } else {
                            emit!(asm.mov(rdi, 2i64));
                            emit!(asm.mov(rsi, slot(dst)));
                            emit!(asm.mov(rdx, slot(dst + 1)));
                            if is_netbsd {
                                call_ext!("write".into(), RelocKind::Plt32);
                                netbsd_errno_result!(true);
                            } else if is_freestanding {
                                call_ext!("write".into(), RelocKind::Plt32);
                            } else {
                                emit!(asm.mov(rax, 1i64));
                                emit!(asm.syscall());
                            }
                            emit!(asm.mov(slot(dst), rax));
                        }
                    }
                    12 => {
                        // quazi.sleep_ms(ms) → void
                        if is_win64 {
                            // Sleep takes a DWORD. Preserve the u64 public
                            // contract by issuing bounded calls rather than
                            // silently truncating durations above 49.7 days.
                            // `0xffff_ffff` is INFINITE, so each chunk stays
                            // one millisecond below that sentinel.
                            let mut sleep_more = asm.create_label();
                            let mut sleep_final = asm.create_label();
                            emit!(asm.push(rbx));
                            emit!(asm.mov(rbx, slot(dst)));
                            emit!(asm.set_label(&mut sleep_more));
                            emit!(asm.mov(rax, 4_294_967_294i64));
                            emit!(asm.cmp(rbx, rax));
                            emit!(asm.jbe(sleep_final));
                            emit!(asm.sub(rbx, rax));
                            emit!(asm.mov(rcx, rax));
                            emit!(asm.sub(rsp, 40i32));
                            call_ext!("Sleep".into(), RelocKind::Plt32);
                            emit!(asm.add(rsp, 40i32));
                            emit!(asm.jmp(sleep_more));
                            emit!(asm.set_label(&mut sleep_final));
                            emit!(asm.mov(rcx, rbx));
                            emit!(asm.sub(rsp, 40i32));
                            call_ext!("Sleep".into(), RelocKind::Plt32);
                            emit!(asm.add(rsp, 40i32));
                            emit!(asm.pop(rbx));
                        } else {
                            // Linux nanosleep(req, null), with a stack-local
                            // timespec { seconds, nanoseconds }. Keeping this
                            // intrinsic syscall-only lets built-in-linked
                            // executables sleep without a libc dependency.
                            emit!(asm.sub(rsp, 16i32));
                            emit!(asm.mov(rax, slot(dst)));
                            emit!(asm.mov(rcx, 1000i64));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.div(rcx));
                            emit!(asm.mov(qword_ptr(rsp), rax));
                            emit!(asm.mov(rcx, 1_000_000i64));
                            emit!(asm.imul_2(rdx, rcx));
                            emit!(asm.mov(qword_ptr(rsp + 8i32), rdx));
                            emit!(asm.mov(rdi, rsp));
                            if is_netbsd {
                                emit!(asm.xor(esi, esi));
                                call_ext!("nanosleep".into(), RelocKind::Plt32);
                            } else {
                                // A signal (e.g. qoroutine preemption) interrupts
                                // nanosleep: continue with the remaining time,
                                // which the kernel writes back into the request.
                                let mut retry = asm.create_label();
                                emit!(asm.mov(rsi, rsp));
                                emit!(asm.set_label(&mut retry));
                                emit!(asm.mov(rax, 35i64));
                                emit!(asm.syscall());
                                emit!(asm.cmp(rax, -4i32));
                                emit!(asm.je(retry));
                            }
                            emit!(asm.add(rsp, 16i32));
                        }
                        emit!(asm.xor(rax, rax));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    13 => {
                        // quazi.getenv(name) → usize (char*)
                        if is_win64 {
                            emit!(asm.mov(rcx, slot(dst)));
                            call_ext!("getenv".into(), RelocKind::Plt32);
                        } else if is_netbsd {
                            // NetBSD libc uses SysV: first argument in RDI.
                            emit!(asm.mov(rdi, slot(dst)));
                            call_ext!("getenv".into(), RelocKind::Plt32);
                        } else {
                            let mut env_loop = asm.create_label();
                            let mut compare = asm.create_label();
                            let mut name_end = asm.create_label();
                            let mut next = asm.create_label();
                            let mut found = asm.create_label();
                            let mut not_found = asm.create_label();
                            let mut done = asm.create_label();
                            lea_rip!(rax, "__quazi_envp".to_string());
                            emit!(asm.mov(rsi, qword_ptr(rax)));
                            emit!(asm.mov(r8, slot(dst)));
                            emit!(asm.set_label(&mut env_loop));
                            emit!(asm.mov(rdx, qword_ptr(rsi)));
                            emit!(asm.test(rdx, rdx));
                            emit!(asm.jz(not_found));
                            emit!(asm.xor(ecx, ecx));
                            emit!(asm.set_label(&mut compare));
                            emit!(asm.movzx(eax, byte_ptr(r8 + rcx)));
                            emit!(asm.test(eax, eax));
                            emit!(asm.jz(name_end));
                            emit!(asm.cmp(al, byte_ptr(rdx + rcx)));
                            emit!(asm.jne(next));
                            emit!(asm.inc(rcx));
                            emit!(asm.jmp(compare));
                            emit!(asm.set_label(&mut name_end));
                            emit!(asm.cmp(byte_ptr(rdx + rcx), '=' as i32));
                            emit!(asm.je(found));
                            emit!(asm.set_label(&mut next));
                            emit!(asm.add(rsi, 8i32));
                            emit!(asm.jmp(env_loop));
                            emit!(asm.set_label(&mut found));
                            emit!(asm.lea(rax, qword_ptr(rdx + rcx + 1i32)));
                            emit!(asm.jmp(done));
                            emit!(asm.set_label(&mut not_found));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.set_label(&mut done));
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    14 if arg_count >= 4 => {
                        // quazi.str_concat with fat `str` operands (D-030):
                        // slot(dst..dst+4) = ptr1, len1, ptr2, len2. Copies
                        // exactly len1 + len2 bytes (an embedded NUL is text,
                        // a view needs no terminator) into a fresh
                        // NUL-terminated buffer, whose address is the result.
                        emit!(asm.push(rbx));
                        emit!(asm.push(r12));
                        emit!(asm.push(r13));
                        emit!(asm.push(r14));
                        if is_win64 {
                            emit!(asm.sub(rsp, 32i32));
                        }
                        emit!(asm.mov(r12, slot(dst))); // ptr1
                        emit!(asm.mov(rbx, slot(dst + 1))); // len1
                        emit!(asm.mov(r13, slot(dst + 2))); // ptr2
                        emit!(asm.mov(r14, slot(dst + 3))); // len2
                        if is_win64 {
                            call_ext!("GetProcessHeap".into(), RelocKind::Plt32);
                            emit!(asm.mov(rcx, rax));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.lea(r8, qword_ptr(rbx + r14 + 1)));
                            call_ext!("HeapAlloc".into(), RelocKind::Plt32);
                        } else {
                            emit!(asm.lea(rdi, qword_ptr(rbx + r14 + 1)));
                            call_ext!("malloc".into(), RelocKind::Plt32);
                        }
                        let mut allocated = asm.create_label();
                        emit!(asm.test(rax, rax));
                        emit!(asm.jnz(allocated));
                        emit!(asm.ud2()); // infallible construction terminates on allocation failure
                        emit!(asm.set_label(&mut allocated));
                        let mut first = asm.create_label();
                        let mut first_done = asm.create_label();
                        let mut second = asm.create_label();
                        let mut second_done = asm.create_label();
                        emit!(asm.xor(ecx, ecx));
                        emit!(asm.set_label(&mut first));
                        emit!(asm.cmp(rcx, rbx));
                        emit!(asm.jae(first_done));
                        emit!(asm.movzx(edx, byte_ptr(r12 + rcx)));
                        emit!(asm.mov(byte_ptr(rax + rcx), dl));
                        emit!(asm.inc(rcx));
                        emit!(asm.jmp(first));
                        emit!(asm.set_label(&mut first_done));
                        emit!(asm.lea(r11, qword_ptr(rax + rbx))); // destination of the second part
                        emit!(asm.xor(ecx, ecx));
                        emit!(asm.set_label(&mut second));
                        emit!(asm.cmp(rcx, r14));
                        emit!(asm.jae(second_done));
                        emit!(asm.movzx(edx, byte_ptr(r13 + rcx)));
                        emit!(asm.mov(byte_ptr(r11 + rcx), dl));
                        emit!(asm.inc(rcx));
                        emit!(asm.jmp(second));
                        emit!(asm.set_label(&mut second_done));
                        emit!(asm.mov(byte_ptr(r11 + r14), 0i32));
                        emit!(asm.mov(slot(dst), rax));
                        if is_win64 {
                            emit!(asm.add(rsp, 32i32));
                        }
                        emit!(asm.pop(r14));
                        emit!(asm.pop(r13));
                        emit!(asm.pop(r12));
                        emit!(asm.pop(rbx));
                    }
                    14 => {
                        // quazi.str_concat(s1, s2) → str (heap-allocated, null-terminated)
                        // slot(dst)=s1, slot(dst+1)=s2
                        // malloc(strlen(s1)+strlen(s2)+1), strcpy(buf,s1), strcat(buf,s2)
                        // Uses callee-saved rbx, r12, r13 to survive calls.
                        emit!(asm.push(rbx));
                        emit!(asm.push(r12));
                        emit!(asm.push(r13));
                        if is_win64 {
                            // 32-byte home space plus 8 bytes to restore 16-byte alignment.
                            emit!(asm.sub(rsp, 40i32));
                        } else {
                            emit!(asm.sub(rsp, 8i32));
                        }
                        emit!(asm.mov(r12, slot(dst))); // r12 = s1
                        emit!(asm.mov(r13, slot(dst + 1))); // r13 = s2
                        let mut len1_loop = asm.create_label();
                        let mut len1_done = asm.create_label();
                        emit!(asm.mov(rax, r12));
                        emit!(asm.xor(rbx, rbx));
                        emit!(asm.set_label(&mut len1_loop));
                        emit!(asm.movzx(rcx, byte_ptr(rax)));
                        emit!(asm.test(rcx, rcx));
                        emit!(asm.je(len1_done));
                        emit!(asm.inc(rax));
                        emit!(asm.inc(rbx));
                        emit!(asm.jmp(len1_loop));
                        emit!(asm.set_label(&mut len1_done));

                        let mut len2_loop = asm.create_label();
                        let mut len2_done = asm.create_label();
                        emit!(asm.mov(rax, r13));
                        emit!(asm.xor(rcx, rcx));
                        emit!(asm.set_label(&mut len2_loop));
                        emit!(asm.movzx(rdx, byte_ptr(rax)));
                        emit!(asm.test(rdx, rdx));
                        emit!(asm.je(len2_done));
                        emit!(asm.inc(rax));
                        emit!(asm.inc(rcx));
                        emit!(asm.jmp(len2_loop));
                        emit!(asm.set_label(&mut len2_done));
                        emit!(asm.mov(rax, rcx));
                        emit!(asm.add(rax, rbx));
                        emit!(asm.inc(rax));
                        if is_win64 {
                            emit!(asm.mov(qword_ptr(rsp + 32i32), rax));
                            call_ext!("GetProcessHeap".into(), RelocKind::Plt32);
                            emit!(asm.mov(rcx, rax));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.mov(r8, qword_ptr(rsp + 32i32)));
                            call_ext!("HeapAlloc".into(), RelocKind::Plt32);
                        } else {
                            emit!(asm.mov(rdi, rax));
                            call_ext!("malloc".into(), RelocKind::Plt32);
                        }
                        let mut allocated = asm.create_label();
                        emit!(asm.test(rax, rax));
                        emit!(asm.jnz(allocated));
                        emit!(asm.ud2()); // infallible construction terminates on allocation failure
                        emit!(asm.set_label(&mut allocated));
                        emit!(asm.mov(rbx, rax)); // rbx = buf
                        let mut copy_first = asm.create_label();
                        let mut copy_second = asm.create_label();
                        let mut copy_done = asm.create_label();
                        emit!(asm.xor(ecx, ecx));
                        emit!(asm.set_label(&mut copy_first));
                        emit!(asm.movzx(edx, byte_ptr(r12 + rcx)));
                        emit!(asm.test(edx, edx));
                        emit!(asm.je(copy_second));
                        emit!(asm.mov(byte_ptr(rbx + rcx), dl));
                        emit!(asm.inc(rcx));
                        emit!(asm.jmp(copy_first));
                        emit!(asm.set_label(&mut copy_second));
                        emit!(asm.movzx(edx, byte_ptr(r13)));
                        emit!(asm.mov(byte_ptr(rbx + rcx), dl));
                        emit!(asm.inc(r13));
                        emit!(asm.inc(rcx));
                        emit!(asm.test(edx, edx));
                        emit!(asm.jne(copy_second));
                        emit!(asm.set_label(&mut copy_done));
                        emit!(asm.mov(slot(dst), rbx));
                        if is_win64 {
                            emit!(asm.add(rsp, 40i32));
                        } else {
                            emit!(asm.add(rsp, 8i32));
                        }
                        emit!(asm.pop(r13));
                        emit!(asm.pop(r12));
                        emit!(asm.pop(rbx));
                    }
                    15 => {
                        emit!(asm.push(rbx));
                        emit!(asm.push(rax));
                        if is_win64 {
                            emit!(asm.sub(rsp, 32i32));
                            call_ext!("GetProcessHeap".into(), RelocKind::Plt32);
                            emit!(asm.mov(rcx, rax));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.mov(r8, 80i64));
                            call_ext!("HeapAlloc".into(), RelocKind::Plt32);
                        } else {
                            emit!(asm.mov(rdi, 80i64));
                            call_ext!("malloc".into(), RelocKind::Plt32);
                        }
                        emit!(asm.mov(rbx, rax));
                        emit!(asm.mov(rax, slot(dst)));
                        emit!(asm.mov(r11, rbx));
                        emit_integer_to_string(asm, 10, false, true).map_err(err)?;
                        emit!(asm.mov(slot(dst), rbx));
                        if is_win64 {
                            emit!(asm.add(rsp, 32i32));
                        }
                        emit!(asm.pop(rax));
                        emit!(asm.pop(rbx));
                    }
                    16 => {
                        emit!(asm.push(rbx));
                        emit!(asm.push(rax));
                        if is_win64 {
                            emit!(asm.sub(rsp, 32i32));
                            call_ext!("GetProcessHeap".into(), RelocKind::Plt32);
                            emit!(asm.mov(rcx, rax));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.mov(r8, 80i64));
                            call_ext!("HeapAlloc".into(), RelocKind::Plt32);
                        } else {
                            emit!(asm.mov(rdi, 80i64));
                            call_ext!("malloc".into(), RelocKind::Plt32);
                        }
                        emit!(asm.mov(rbx, rax));
                        emit!(asm.mov(rax, slot(dst)));
                        emit!(asm.mov(r11, rbx));
                        emit_float_to_string(asm, 6, true).map_err(err)?;
                        emit!(asm.mov(slot(dst), rbx));
                        if is_win64 {
                            emit!(asm.add(rsp, 32i32));
                        }
                        emit!(asm.pop(rax));
                        emit!(asm.pop(rbx));
                    }
                    18 | 43 => {
                        // quazi.thread.spawn(f: ThreadCallback) → usize (thread handle)
                        // quazi.thread.spawn_arg(f, arg: *u8) also passes `arg`
                        // as the callback's argument (18 passes NULL).
                        // slot(dst) = function pointer (address)
                        emit!(asm.push(rbx));
                        emit!(asm.push(rax)); // align rsp to 16
                        if is_win64 {
                            emit!(asm.sub(rsp, 48i32));
                            // CreateThread(NULL, 0, fn_ptr, NULL, 0, NULL)
                            emit!(asm.xor(rcx, rcx));
                            emit!(asm.xor(rdx, rdx));
                            emit!(asm.mov(r8, slot(dst)));
                            if id == 43 {
                                emit!(asm.mov(r9, slot(dst + 1)));
                            } else {
                                emit!(asm.xor(r9, r9));
                            }
                            emit!(asm.mov(qword_ptr(rsp + 32i32), 0i32)); // flags
                            emit!(asm.mov(qword_ptr(rsp + 40i32), 0i32)); // thread_id
                            call_ext!("CreateThread".into(), RelocKind::Plt32);
                            emit!(asm.add(rsp, 48i32));
                        } else if uses_embedded_threads {
                            // Embedded clone-based runtime (no libc).
                            emit!(asm.mov(rdi, slot(dst)));
                            if id == 43 {
                                emit!(asm.mov(rsi, slot(dst + 1)));
                            } else {
                                emit!(asm.xor(esi, esi));
                            }
                            call_ext!("__quazi_thread_spawn".into(), RelocKind::Plt32);
                        } else {
                            let mut allocation_failed = asm.create_label();
                            let mut create_failed = asm.create_label();
                            let mut finished = asm.create_label();
                            // malloc(8) for pthread_t storage
                            emit!(asm.mov(rdi, 8i64));
                            call_ext!("malloc".into(), RelocKind::Plt32);
                            emit!(asm.test(rax, rax));
                            emit!(asm.je(allocation_failed));
                            emit!(asm.mov(rbx, rax)); // rbx = thread_storage_ptr
                            // pthread_create(storage, NULL, fn_ptr, NULL)
                            emit!(asm.mov(rdi, rbx));
                            emit!(asm.xor(rsi, rsi));
                            emit!(asm.mov(rdx, slot(dst)));
                            if id == 43 {
                                emit!(asm.mov(rcx, slot(dst + 1)));
                            } else {
                                emit!(asm.xor(rcx, rcx));
                            }
                            call_ext!("pthread_create".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jne(create_failed));
                            emit!(asm.mov(rax, rbx));
                            emit!(asm.jmp(finished));
                            emit!(asm.set_label(&mut create_failed));
                            emit!(asm.mov(rdi, rbx));
                            call_ext!("free".into(), RelocKind::Plt32);
                            emit!(asm.set_label(&mut allocation_failed));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.set_label(&mut finished));
                        }
                        emit!(asm.mov(slot(dst), rax));
                        emit!(asm.pop(rax));
                        emit!(asm.pop(rbx));
                    }
                    19 => {
                        // quazi.thread.join(handle: usize) → void
                        // slot(dst) = thread handle
                        emit!(asm.push(rbx));
                        emit!(asm.push(rax)); // align
                        let mut finished = asm.create_label();
                        emit!(asm.cmp(slot(dst), 0i32));
                        emit!(asm.je(finished));
                        if is_win64 {
                            emit!(asm.sub(rsp, 32i32));
                            emit!(asm.mov(rcx, slot(dst)));
                            emit!(asm.mov(edx, u32::MAX as i32)); // INFINITE
                            call_ext!("WaitForSingleObject".into(), RelocKind::Plt32);
                            emit!(asm.mov(rcx, slot(dst)));
                            call_ext!("CloseHandle".into(), RelocKind::Plt32);
                            emit!(asm.add(rsp, 32i32));
                        } else if uses_embedded_threads {
                            emit!(asm.mov(rdi, slot(dst)));
                            call_ext!("__quazi_thread_join".into(), RelocKind::Plt32);
                        } else {
                            // pthread_join(*(pthread_t*)handle, NULL)
                            emit!(asm.mov(rbx, slot(dst))); // rbx = thread_storage_ptr
                            emit!(asm.mov(rdi, qword_ptr(rbx))); // *rbx = actual pthread_t
                            emit!(asm.xor(rsi, rsi));
                            call_ext!("pthread_join".into(), RelocKind::Plt32);
                            emit!(asm.mov(rdi, rbx));
                            call_ext!("free".into(), RelocKind::Plt32);
                        }
                        emit!(asm.set_label(&mut finished));
                        emit!(asm.xor(rax, rax));
                        emit!(asm.mov(slot(dst), rax));
                        emit!(asm.pop(rax));
                        emit!(asm.pop(rbx));
                    }
                    20 => {
                        // quazi.net.bind_tcp(sockfd: i32, port: i32) → i32
                        // Builds sockaddr_in on stack — quazi has no byte-level memory writes
                        emit!(asm.push(rbx));
                        emit!(asm.push(rax)); // keep rsp 16-byte aligned
                        if is_win64 {
                            emit!(asm.sub(rsp, 48i32));
                        } else {
                            emit!(asm.sub(rsp, 32i32));
                        }
                        emit!(asm.xor(rax, rax));
                        if is_win64 {
                            emit!(asm.mov(qword_ptr(rsp + 32i32), rax));
                            emit!(asm.mov(qword_ptr(rsp + 40i32), rax));
                            emit!(asm.mov(word_ptr(rsp + 32i32), 2i32));
                        } else {
                            emit!(asm.mov(qword_ptr(rsp), rax));
                            emit!(asm.mov(qword_ptr(rsp + 8i32), rax));
                            emit!(asm.mov(word_ptr(rsp), if is_netbsd { 0x0210i32 } else { 2i32 }));
                        }
                        // port: host→big-endian byte swap
                        emit!(asm.mov(rax, slot(dst + 1)));
                        emit!(asm.rol(ax, 8u32));
                        if is_win64 {
                            emit!(asm.mov(word_ptr(rsp + 34i32), ax));
                        } else {
                            emit!(asm.mov(word_ptr(rsp + 2i32), ax));
                        }
                        // sin_addr = INADDR_ANY = 0 (already zeroed)
                        if is_win64 {
                            emit!(asm.mov(rcx, slot(dst))); // sockfd
                            emit!(asm.lea(rdx, qword_ptr(rsp + 32i32))); // &sockaddr_in
                            emit!(asm.mov(r8d, 16i32)); // addrlen
                            call_ext!("bind".into(), RelocKind::Plt32);
                            let mut bind_result_ready = asm.create_label();
                            emit!(asm.cmp(eax, -1i32));
                            emit!(asm.jne(bind_result_ready));
                            call_ext!("WSAGetLastError".into(), RelocKind::Plt32);
                            emit!(asm.neg(eax));
                            emit!(asm.movsxd(rax, eax));
                            emit!(asm.set_label(&mut bind_result_ready));
                        } else {
                            emit!(asm.mov(rdi, slot(dst))); // sockfd
                            emit!(asm.lea(rsi, qword_ptr(rsp))); // &sockaddr_in
                            emit!(asm.mov(edx, 16i32)); // addrlen
                            if is_netbsd {
                                call_ext!("bind".into(), RelocKind::Plt32);
                                netbsd_errno_result!(false);
                            } else {
                                emit!(asm.mov(rax, 49i64)); // Linux bind
                                emit!(asm.syscall());
                            }
                        }
                        if is_win64 {
                            emit!(asm.add(rsp, 48i32));
                        } else {
                            emit!(asm.add(rsp, 32i32));
                        }
                        emit!(asm.mov(slot(dst), rax));
                        emit!(asm.pop(rax));
                        emit!(asm.pop(rbx));
                    }
                    21 => {
                        // quazi.net.connect_tcp(sockfd: i32, ip: str, port: i32) → i32
                        // Uses inet_pton to parse dotted-decimal IP, builds sockaddr_in
                        emit!(asm.push(rbx));
                        emit!(asm.push(r12));
                        emit!(asm.push(rax));
                        emit!(asm.push(rax)); // 4 pushes = 32 bytes, rsp stays 16-aligned
                        if is_win64 {
                            emit!(asm.sub(rsp, 48i32));
                        } else {
                            emit!(asm.sub(rsp, 32i32));
                        }
                        emit!(asm.xor(rax, rax));
                        if is_win64 {
                            emit!(asm.mov(qword_ptr(rsp + 32i32), rax));
                            emit!(asm.mov(qword_ptr(rsp + 40i32), rax));
                            emit!(asm.mov(word_ptr(rsp + 32i32), 2i32));
                        } else {
                            emit!(asm.mov(qword_ptr(rsp), rax));
                            emit!(asm.mov(qword_ptr(rsp + 8i32), rax));
                            emit!(asm.mov(word_ptr(rsp), if is_netbsd { 0x0210i32 } else { 2i32 }));
                        }
                        emit!(asm.mov(rax, slot(dst + 2)));
                        emit!(asm.rol(ax, 8u32));
                        if is_win64 {
                            emit!(asm.mov(word_ptr(rsp + 34i32), ax));
                        } else {
                            emit!(asm.mov(word_ptr(rsp + 2i32), ax));
                        }
                        // inet_pton(AF_INET, ip_str, &sin_addr) — sin_addr at rsp+4
                        if is_win64 {
                            emit!(asm.lea(r12, qword_ptr(rsp + 36i32)));
                        } else {
                            emit!(asm.lea(r12, qword_ptr(rsp + 4i32)));
                        }
                        if is_win64 {
                            emit!(asm.mov(ecx, 2i32));
                            emit!(asm.mov(rdx, slot(dst + 1)));
                            emit!(asm.mov(r8, r12));
                            call_ext!("inet_pton".into(), RelocKind::Plt32);
                        } else {
                            emit!(asm.mov(edi, 2i32));
                            emit!(asm.mov(rsi, slot(dst + 1)));
                            emit!(asm.mov(rdx, r12));
                            call_ext!("inet_pton".into(), RelocKind::Plt32);
                        }
                        // connect(sockfd, &sockaddr_in, 16)
                        if is_win64 {
                            emit!(asm.mov(rcx, slot(dst)));
                            emit!(asm.lea(rdx, qword_ptr(rsp + 32i32)));
                            emit!(asm.mov(r8d, 16i32));
                            call_ext!("connect".into(), RelocKind::Plt32);
                            let mut connect_result_ready = asm.create_label();
                            emit!(asm.cmp(eax, -1i32));
                            emit!(asm.jne(connect_result_ready));
                            call_ext!("WSAGetLastError".into(), RelocKind::Plt32);
                            emit!(asm.neg(eax));
                            emit!(asm.movsxd(rax, eax));
                            emit!(asm.set_label(&mut connect_result_ready));
                        } else {
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.lea(rsi, qword_ptr(rsp)));
                            emit!(asm.mov(edx, 16i32));
                            if is_netbsd {
                                call_ext!("connect".into(), RelocKind::Plt32);
                                netbsd_errno_result!(false);
                            } else {
                                emit!(asm.mov(rax, 42i64)); // Linux connect
                                emit!(asm.syscall());
                            }
                        }
                        if is_win64 {
                            emit!(asm.add(rsp, 48i32));
                        } else {
                            emit!(asm.add(rsp, 32i32));
                        }
                        emit!(asm.mov(slot(dst), rax));
                        emit!(asm.pop(rax));
                        emit!(asm.pop(rax));
                        emit!(asm.pop(r12));
                        emit!(asm.pop(rbx));
                    }
                    23 => {
                        // quazi.str.byte_at(s: str, i: usize) u8
                        // s is a char* pointer (str register = ptr portion).
                        // Load byte at [s + i] with zero-extension.
                        emit!(asm.mov(rax, slot(dst))); // s (ptr)
                        emit!(asm.mov(rcx, slot(dst + 1))); // i
                        emit!(asm.movzx(rax, byte_ptr(rax + rcx)));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    24 => {
                        // quazi.str.from_byte(b: u8) str
                        // Allocates a 2-byte buffer [b, '\0'] on the heap and returns ptr.
                        emit!(asm.push(rbx));
                        emit!(asm.push(rax));
                        if is_win64 {
                            emit!(asm.sub(rsp, 32i32));
                            call_ext!("GetProcessHeap".into(), RelocKind::Plt32);
                            emit!(asm.mov(rcx, rax));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.mov(r8, 2i64));
                            call_ext!("HeapAlloc".into(), RelocKind::Plt32);
                            emit!(asm.add(rsp, 32i32));
                        } else {
                            emit!(asm.mov(rdi, 2i64));
                            call_ext!("malloc".into(), RelocKind::Plt32);
                        }
                        let mut allocated = asm.create_label();
                        emit!(asm.test(rax, rax));
                        emit!(asm.jnz(allocated));
                        emit!(asm.ud2());
                        emit!(asm.set_label(&mut allocated));
                        // rax = allocated ptr; write b at [rax] and '\0' at [rax+1]
                        emit!(asm.mov(rbx, slot(dst))); // b
                        emit!(asm.mov(byte_ptr(rax), bl));
                        emit!(asm.mov(byte_ptr(rax + 1i32), 0i32));
                        emit!(asm.mov(slot(dst), rax));
                        emit!(asm.pop(rax));
                        emit!(asm.pop(rbx));
                    }
                    25 => {
                        // quazi.print_backtrace() → void
                        call_ext!("__quazi_print_backtrace".into(), RelocKind::Plt32);
                        emit!(asm.xor(rax, rax));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    26 | 27 => {
                        // Cross-platform physical-memory query. Linux uses
                        // sysinfo(2); Windows uses GlobalMemoryStatusEx.
                        if is_win64 {
                            let mut failed = asm.create_label();
                            let mut finished = asm.create_label();
                            // 32-byte shadow space followed by MEMORYSTATUSEX.
                            emit!(asm.sub(rsp, 96i32));
                            emit!(asm.mov(dword_ptr(rsp + 32i32), 64i32));
                            emit!(asm.lea(rcx, qword_ptr(rsp + 32i32)));
                            call_ext!("GlobalMemoryStatusEx".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jz(failed));
                            let offset = if id == 26 { 40 } else { 48 };
                            emit!(asm.mov(rax, qword_ptr(rsp + offset)));
                            emit!(asm.jmp(finished));
                            emit!(asm.set_label(&mut failed));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.set_label(&mut finished));
                            emit!(asm.add(rsp, 96i32));
                        } else if is_netbsd {
                            // NetBSD 11.0: query libc sysctlbyname instead of Linux syscalls.
                            // hw.physmem64: u64 physical RAM, in bytes.
                            // vm.uvmexp2: struct uvmexp_sysctl (all leading fields int64_t):
                            //   pagesize @ 0, free @ 32, inactive @ 48.
                            // Available RAM is the conservative free+inactive estimate.
                            let mut failed = asm.create_label();
                            let mut finished = asm.create_label();
                            // Maintain the existing SysV stack alignment. Scratch space
                            // holds the sysctl name, result buffer, and size_t length.
                            emit!(asm.sub(rsp, 1024i32));
                            let query: &[u8] = if id == 26 {
                                b"hw.physmem64\0"
                            } else {
                                b"vm.uvmexp2\0"
                            };
                            for (i, word) in query.chunks(8).enumerate() {
                                let mut bytes = [0u8; 8];
                                bytes[..word.len()].copy_from_slice(word);
                                emit!(asm.mov(r10, u64::from_le_bytes(bytes)));
                                emit!(asm.mov(qword_ptr(rsp + (i * 8) as i32), r10));
                            }
                            // sysctlbyname(name, oldp, oldlenp, NULL, 0)
                            emit!(asm.mov(qword_ptr(rsp + 992i32), if id == 26 { 8i32 } else { 928i32 }));
                            emit!(asm.lea(rdi, qword_ptr(rsp)));
                            emit!(asm.lea(rsi, qword_ptr(rsp + 64i32)));
                            emit!(asm.lea(rdx, qword_ptr(rsp + 992i32)));
                            emit!(asm.xor(ecx, ecx));
                            emit!(asm.xor(r8d, r8d));
                            call_ext!("sysctlbyname".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jne(failed));
                            if id == 26 {
                                emit!(asm.cmp(qword_ptr(rsp + 992i32), 8i32));
                                emit!(asm.jb(failed));
                                emit!(asm.mov(rax, qword_ptr(rsp + 64i32)));
                            } else {
                                emit!(asm.cmp(qword_ptr(rsp + 992i32), 56i32));
                                emit!(asm.jb(failed));
                                emit!(asm.mov(rax, qword_ptr(rsp + 96i32))); // free
                                emit!(asm.add(rax, qword_ptr(rsp + 112i32))); // inactive
                                emit!(asm.imul_2(rax, qword_ptr(rsp + 64i32))); // pagesize
                            }
                            emit!(asm.jmp(finished));
                            emit!(asm.set_label(&mut failed));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.set_label(&mut finished));
                            emit!(asm.add(rsp, 1024i32));
                        } else {
                            let mut failed = asm.create_label();
                            let mut finished = asm.create_label();
                            emit!(asm.sub(rsp, 112i32));
                            emit!(asm.mov(rdi, rsp));
                            emit!(asm.mov(eax, 99i32)); // SYS_sysinfo
                            emit!(asm.syscall());
                            emit!(asm.test(rax, rax));
                            emit!(asm.js(failed));
                            let offset = if id == 26 { 32 } else { 40 };
                            emit!(asm.mov(rax, qword_ptr(rsp + offset)));
                            emit!(asm.mov(ecx, dword_ptr(rsp + 104i32))); // mem_unit
                            emit!(asm.imul_2(rax, rcx));
                            emit!(asm.jmp(finished));
                            emit!(asm.set_label(&mut failed));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.set_label(&mut finished));
                            emit!(asm.add(rsp, 112i32));
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    28 => {
                        // quazi.os.hostname(buf, capacity) -> byte length or -1.
                        if is_win64 {
                            let mut finished = asm.create_label();
                            emit!(asm.mov(eax, dword_ptr(rbp + slot_disp(dst + 1))));
                            emit!(asm.mov(dword_ptr(rsp + 32i32), eax));
                            emit!(asm.mov(rcx, slot(dst)));
                            emit!(asm.lea(rdx, qword_ptr(rsp + 32i32)));
                            call_ext!("GetComputerNameA".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.mov(rax, -1i64));
                            emit!(asm.jz(finished));
                            emit!(asm.mov(eax, dword_ptr(rsp + 32i32)));
                            emit!(asm.set_label(&mut finished));
                        } else if is_netbsd {
                            let mut failed = asm.create_label();
                            let mut scan = asm.create_label();
                            let mut finish = asm.create_label();
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.mov(rsi, slot(dst + 1)));
                            emit!(asm.test(rsi, rsi));
                            emit!(asm.jz(failed));
                            call_ext!("gethostname".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jne(failed));
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.mov(rsi, slot(dst + 1)));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.set_label(&mut scan));
                            emit!(asm.cmp(rax, rsi));
                            emit!(asm.jae(failed));
                            emit!(asm.cmp(byte_ptr(rdi + rax), 0i32));
                            emit!(asm.je(finish));
                            emit!(asm.inc(rax));
                            emit!(asm.jmp(scan));
                            emit!(asm.set_label(&mut failed));
                            emit!(asm.mov(rax, -1i64));
                            emit!(asm.jmp(finish));
                            emit!(asm.set_label(&mut finish));
                        } else {
                            let mut invalid = asm.create_label();
                            let mut failed = asm.create_label();
                            let mut copy = asm.create_label();
                            let mut copied = asm.create_label();
                            let mut finished = asm.create_label();
                            emit!(asm.mov(r8, slot(dst))); // destination
                            emit!(asm.mov(r9, slot(dst + 1))); // capacity
                            emit!(asm.test(r9, r9));
                            emit!(asm.jz(invalid));
                            emit!(asm.sub(rsp, 400i32));
                            emit!(asm.mov(rdi, rsp));
                            emit!(asm.mov(eax, 63i32)); // SYS_uname
                            emit!(asm.syscall());
                            emit!(asm.test(rax, rax));
                            emit!(asm.js(failed));
                            emit!(asm.lea(r10, qword_ptr(rsp + 65i32))); // nodename
                            emit!(asm.xor(ecx, ecx));
                            emit!(asm.set_label(&mut copy));
                            emit!(asm.lea(rdx, qword_ptr(rcx + 1i32)));
                            emit!(asm.cmp(rdx, r9));
                            emit!(asm.jae(copied));
                            emit!(asm.movzx(edx, byte_ptr(r10 + rcx)));
                            emit!(asm.test(edx, edx));
                            emit!(asm.je(copied));
                            emit!(asm.mov(byte_ptr(r8 + rcx), dl));
                            emit!(asm.inc(rcx));
                            emit!(asm.jmp(copy));
                            emit!(asm.set_label(&mut copied));
                            emit!(asm.mov(byte_ptr(r8 + rcx), 0i32));
                            emit!(asm.mov(rax, rcx));
                            emit!(asm.add(rsp, 400i32));
                            emit!(asm.jmp(finished));
                            emit!(asm.set_label(&mut failed));
                            emit!(asm.add(rsp, 400i32));
                            emit!(asm.mov(rax, -1i64));
                            emit!(asm.jmp(finished));
                            emit!(asm.set_label(&mut invalid));
                            emit!(asm.mov(rax, -1i64));
                            emit!(asm.set_label(&mut finished));
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    29 => {
                        // Representation-only conversion from immutable UTF-8
                        // text to a read-only byte pointer for native APIs.
                        emit!(asm.mov(rax, slot(dst)));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    30 => {
                        // CPUID processor brand string (extended leaves 2..4).
                        let mut failed = asm.create_label();
                        let mut scan = asm.create_label();
                        let mut finished = asm.create_label();
                        emit!(asm.mov(r8, slot(dst)));
                        emit!(asm.mov(r9, slot(dst + 1)));
                        emit!(asm.cmp(r9, 49i32));
                        emit!(asm.jb(failed));
                        emit!(asm.mov(eax, i32::MIN)); // 0x80000000
                        emit!(asm.cpuid());
                        emit!(asm.cmp(eax, 0x80000004u32));
                        emit!(asm.jb(failed));
                        for (leaf, offset) in [
                            (0x80000002u32, 0i32),
                            (0x80000003u32, 16i32),
                            (0x80000004u32, 32i32),
                        ] {
                            emit!(asm.mov(eax, leaf));
                            emit!(asm.cpuid());
                            emit!(asm.mov(dword_ptr(r8 + offset), eax));
                            emit!(asm.mov(dword_ptr(r8 + offset + 4), ebx));
                            emit!(asm.mov(dword_ptr(r8 + offset + 8), ecx));
                            emit!(asm.mov(dword_ptr(r8 + offset + 12), edx));
                        }
                        emit!(asm.mov(byte_ptr(r8 + 48i32), 0i32));
                        emit!(asm.xor(ecx, ecx));
                        emit!(asm.set_label(&mut scan));
                        emit!(asm.cmp(ecx, 48i32));
                        emit!(asm.je(finished));
                        emit!(asm.cmp(byte_ptr(r8 + rcx), 0i32));
                        emit!(asm.je(finished));
                        emit!(asm.inc(ecx));
                        emit!(asm.jmp(scan));
                        emit!(asm.set_label(&mut finished));
                        emit!(asm.mov(rax, rcx));
                        let mut stored = asm.create_label();
                        emit!(asm.jmp(stored));
                        emit!(asm.set_label(&mut failed));
                        emit!(asm.mov(rax, -1i64));
                        emit!(asm.set_label(&mut stored));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    31 => {
                        // KUSER_SHARED_DATA.NtBuildNumber is mapped read-only in
                        // every Windows process and is not subject to manifests.
                        if is_win64 {
                            emit!(asm.mov(rax, 0x7FFE0260i64));
                            emit!(asm.movzx(eax, word_ptr(rax)));
                        } else {
                            emit!(asm.xor(eax, eax));
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    32 => {
                        // GetProductInfo(10, 0, 0, 0, &product_type).
                        if is_win64 {
                            let mut failed = asm.create_label();
                            let mut finished = asm.create_label();
                            emit!(asm.sub(rsp, 48i32));
                            emit!(asm.mov(dword_ptr(rsp + 40i32), 0i32));
                            emit!(asm.lea(rax, qword_ptr(rsp + 40i32)));
                            emit!(asm.mov(qword_ptr(rsp + 32i32), rax));
                            emit!(asm.mov(ecx, 10i32));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.xor(r8d, r8d));
                            emit!(asm.xor(r9d, r9d));
                            call_ext!("GetProductInfo".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jz(failed));
                            emit!(asm.mov(eax, dword_ptr(rsp + 40i32)));
                            emit!(asm.jmp(finished));
                            emit!(asm.set_label(&mut failed));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.set_label(&mut finished));
                            emit!(asm.add(rsp, 48i32));
                        } else {
                            emit!(asm.xor(eax, eax));
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    33 if arg_count >= 4 => {
                        // Lexicographic comparison of fat `str` values (D-030):
                        // slot(dst..dst+4) = ptr1, len1, ptr2, len2. Bytes up to
                        // the shorter length decide; then the shorter is less.
                        let mut compare = asm.create_label();
                        let mut prefix_equal = asm.create_label();
                        let mut less = asm.create_label();
                        let mut greater = asm.create_label();
                        let mut finished = asm.create_label();
                        emit!(asm.mov(r8, slot(dst)));
                        emit!(asm.mov(r10, slot(dst + 1)));
                        emit!(asm.mov(r9, slot(dst + 2)));
                        emit!(asm.mov(r11, slot(dst + 3)));
                        emit!(asm.mov(rdx, r10));
                        emit!(asm.cmp(rdx, r11));
                        emit!(asm.cmova(rdx, r11)); // rdx = min(len1, len2)
                        emit!(asm.xor(ecx, ecx)); // rcx = index
                        emit!(asm.set_label(&mut compare));
                        emit!(asm.cmp(rcx, rdx));
                        emit!(asm.jae(prefix_equal));
                        emit!(asm.movzx(eax, byte_ptr(r8 + rcx)));
                        emit!(asm.cmp(al, byte_ptr(r9 + rcx)));
                        emit!(asm.jb(less));
                        emit!(asm.ja(greater));
                        emit!(asm.inc(rcx));
                        emit!(asm.jmp(compare));
                        emit!(asm.set_label(&mut prefix_equal));
                        emit!(asm.xor(eax, eax));
                        emit!(asm.cmp(r10, r11));
                        emit!(asm.jb(less));
                        emit!(asm.ja(greater));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut less));
                        emit!(asm.mov(rax, -1i64));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut greater));
                        emit!(asm.mov(rax, 1i64));
                        emit!(asm.set_label(&mut finished));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    33 => {
                        // Dependency-free lexicographic UTF-8 comparison.
                        // UTF-8 byte order preserves Unicode scalar order.
                        let mut compare = asm.create_label();
                        let mut less = asm.create_label();
                        let mut greater = asm.create_label();
                        let mut equal = asm.create_label();
                        let mut finished = asm.create_label();
                        emit!(asm.mov(r8, slot(dst)));
                        emit!(asm.mov(r9, slot(dst + 1)));
                        emit!(asm.set_label(&mut compare));
                        emit!(asm.movzx(eax, byte_ptr(r8)));
                        emit!(asm.movzx(ecx, byte_ptr(r9)));
                        emit!(asm.cmp(eax, ecx));
                        emit!(asm.jb(less));
                        emit!(asm.ja(greater));
                        emit!(asm.test(eax, eax));
                        emit!(asm.je(equal));
                        emit!(asm.inc(r8));
                        emit!(asm.inc(r9));
                        emit!(asm.jmp(compare));
                        emit!(asm.set_label(&mut less));
                        emit!(asm.mov(rax, -1i64));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut greater));
                        emit!(asm.mov(rax, 1i64));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut equal));
                        emit!(asm.xor(eax, eax));
                        emit!(asm.set_label(&mut finished));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    34 => {
                        // Count UTF-8 scalar values. Input contract guarantees valid UTF-8.
                        // With two arguments the text is a fat `str` (pointer,
                        // byte length; D-030) and an embedded NUL is counted;
                        // with one it ends at its NUL byte.
                        let mut scan = asm.create_label();
                        let mut continuation = asm.create_label();
                        let mut finished = asm.create_label();
                        emit!(asm.mov(r8, slot(dst)));
                        if arg_count > 1 {
                            emit!(asm.mov(r9, slot(dst + 1)));
                            emit!(asm.add(r9, r8));
                        }
                        emit!(asm.xor(ecx, ecx));
                        emit!(asm.set_label(&mut scan));
                        if arg_count > 1 {
                            emit!(asm.cmp(r8, r9));
                            emit!(asm.jae(finished));
                        }
                        emit!(asm.movzx(eax, byte_ptr(r8)));
                        if arg_count <= 1 {
                            emit!(asm.test(eax, eax));
                            emit!(asm.je(finished));
                        }
                        emit!(asm.mov(edx, eax));
                        emit!(asm.and(edx, 0xC0i32));
                        emit!(asm.cmp(edx, 0x80i32));
                        emit!(asm.je(continuation));
                        emit!(asm.inc(rcx));
                        emit!(asm.set_label(&mut continuation));
                        emit!(asm.inc(r8));
                        emit!(asm.jmp(scan));
                        emit!(asm.set_label(&mut finished));
                        emit!(asm.mov(slot(dst), rcx));
                    }
                    35 => {
                        // OS CSPRNG: BCryptGenRandom on Windows, getrandom on Linux.
                        if is_win64 {
                            emit!(asm.xor(ecx, ecx));
                            emit!(asm.mov(rdx, slot(dst)));
                            emit!(asm.mov(r8d, 8i32));
                            emit!(asm.mov(r9d, 2i32)); // BCRYPT_USE_SYSTEM_PREFERRED_RNG
                            call_ext!("BCryptGenRandom".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.sete(al));
                            emit!(asm.movzx(eax, al));
                        } else if is_netbsd {
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.mov(rsi, 8i64));
                            call_ext!("arc4random_buf".into(), RelocKind::Plt32);
                            emit!(asm.mov(eax, 1i32));
                        } else {
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.mov(esi, 8i32));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.mov(eax, 318i32)); // x86-64 getrandom
                            emit!(asm.syscall());
                            emit!(asm.cmp(rax, 8i32));
                            emit!(asm.sete(al));
                            emit!(asm.movzx(eax, al));
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    36 => {
                        // Uniform f64 in [0, 1), produced from 53 OS-CSPRNG bits.
                        let mut failure = asm.create_label();
                        let mut finished = asm.create_label();
                        if is_win64 {
                            emit!(asm.xor(ecx, ecx));
                            emit!(asm.mov(rdx, slot(dst)));
                            emit!(asm.mov(r8d, 8i32));
                            emit!(asm.mov(r9d, 2i32));
                            call_ext!("BCryptGenRandom".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jne(failure));
                        } else if is_netbsd {
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.mov(rsi, 8i64));
                            call_ext!("arc4random_buf".into(), RelocKind::Plt32);
                            emit!(asm.mov(eax, 1i32));
                        } else {
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.mov(esi, 8i32));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.mov(eax, 318i32));
                            emit!(asm.syscall());
                            emit!(asm.cmp(rax, 8i32));
                            emit!(asm.jne(failure));
                        }
                        emit!(asm.mov(r8, slot(dst)));
                        emit!(asm.mov(rax, qword_ptr(r8)));
                        emit!(asm.shr(rax, 11u32));
                        emit!(asm.cvtsi2sd(xmm0, rax));
                        emit!(asm.mov(r10, 0x4340000000000000u64)); // 2^53 as f64
                        emit!(asm.movq(xmm1, r10));
                        emit!(asm.divsd(xmm0, xmm1));
                        emit!(asm.movq(qword_ptr(r8), xmm0));
                        emit!(asm.mov(eax, 1i32));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut failure));
                        emit!(asm.xor(eax, eax));
                        emit!(asm.set_label(&mut finished));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    37 => {
                        if is_netbsd {
                            return Err(BackendError("NetBSD process intrinsics need a libc-backed implementation; refusing Linux syscalls".to_string()));
                        }

                        // quazi.process.spawn(program, args_ptr, args_len, handle_out,
                        // error_out) -> 0/-1. Linux uses a CLOEXEC error pipe so a
                        // failed execve is never reported as a successful spawn.
                        if is_win64 {
                            return Err(BackendError(
                                "process.spawn Windows lowering is not implemented".to_string(),
                            ));
                        }
                        emit!(asm.push(rbx));
                        emit!(asm.push(r12));
                        emit!(asm.push(r13));
                        emit!(asm.push(r14));
                        emit!(asm.push(r15));
                        emit!(asm.sub(rsp, 64i32));
                        let mut no_environment = asm.create_label();
                        let mut allocation_failed = asm.create_label();
                        let mut mmap_failed = asm.create_label();
                        let mut pipe_failed = asm.create_label();
                        let mut fork_failed = asm.create_label();
                        let mut child = asm.create_label();
                        let mut child_exec_failed = asm.create_label();
                        let mut parent_exec_failed = asm.create_label();
                        let mut parent_read_failed = asm.create_label();
                        let mut parent_protocol_failed = asm.create_label();
                        let mut reap_after_exec_failure = asm.create_label();
                        let mut cleanup_after_read_failure = asm.create_label();
                        let mut reap_after_read_failure = asm.create_label();
                        let mut success = asm.create_label();
                        let mut failed = asm.create_label();
                        let mut finished = asm.create_label();
                        let mut unmap_done = asm.create_label();
                        // Locals: pipe read/write at +0/+4, child errno at +8,
                        // argv mapping byte size at +16, child pid at +24,
                        // error pointer at +32, mapped flag at +48, result at +56.
                        emit!(asm.mov(r12, slot(dst)));
                        emit!(asm.mov(r13, slot(dst + 1)));
                        emit!(asm.mov(r14, slot(dst + 2)));
                        emit!(asm.mov(rbx, slot(dst + 3)));
                        emit!(asm.mov(rax, slot(dst + 4)));
                        emit!(asm.mov(qword_ptr(rsp + 32i32), rax));
                        emit!(asm.mov(qword_ptr(rsp + 48i32), 0i32));
                        emit!(asm.xor(r15d, r15d));
                        emit!(asm.mov(qword_ptr(rbx), 0i32));
                        emit!(asm.mov(dword_ptr(rax), 0i32));
                        lea_rip!(rax, "__quazi_envp".to_string());
                        emit!(asm.cmp(qword_ptr(rax), 0i32));
                        emit!(asm.je(no_environment));
                        // mmap an argv vector containing program, args, and NULL.
                        emit!(asm.mov(rax, r14));
                        emit!(asm.add(rax, 2i32));
                        emit!(asm.jc(allocation_failed));
                        emit!(asm.mov(rcx, rax));
                        emit!(asm.shr(rcx, 61u32));
                        emit!(asm.test(rcx, rcx));
                        emit!(asm.jne(allocation_failed));
                        emit!(asm.shl(rax, 3u32));
                        emit!(asm.mov(qword_ptr(rsp + 16i32), rax));
                        emit!(asm.xor(edi, edi));
                        emit!(asm.mov(rsi, rax));
                        emit!(asm.mov(edx, 3i32));
                        emit!(asm.mov(r10d, 0x22i32));
                        emit!(asm.mov(r8, -1i64));
                        emit!(asm.xor(r9d, r9d));
                        emit!(asm.mov(eax, 9i32));
                        emit!(asm.syscall());
                        emit!(asm.test(rax, rax));
                        emit!(asm.js(mmap_failed));
                        emit!(asm.mov(r15, rax));
                        emit!(asm.mov(qword_ptr(rsp + 48i32), 1i32));
                        emit!(asm.mov(qword_ptr(r15), r12));
                        emit!(asm.xor(ecx, ecx));
                        let mut copy_args = asm.create_label();
                        let mut copied_args = asm.create_label();
                        emit!(asm.set_label(&mut copy_args));
                        emit!(asm.cmp(rcx, r14));
                        emit!(asm.jae(copied_args));
                        emit!(asm.mov(rax, qword_ptr(r13 + rcx * 8)));
                        emit!(asm.mov(qword_ptr(r15 + rcx * 8 + 8i32), rax));
                        emit!(asm.inc(rcx));
                        emit!(asm.jmp(copy_args));
                        emit!(asm.set_label(&mut copied_args));
                        emit!(asm.mov(qword_ptr(r15 + r14 * 8 + 8i32), 0i32));
                        // pipe2(&fds, O_CLOEXEC)
                        emit!(asm.mov(rdi, rsp));
                        emit!(asm.mov(esi, 0x80000i32));
                        emit!(asm.mov(eax, 293i32));
                        emit!(asm.syscall());
                        emit!(asm.test(rax, rax));
                        emit!(asm.js(pipe_failed));
                        emit!(asm.mov(eax, 57i32)); // fork
                        emit!(asm.syscall());
                        emit!(asm.test(rax, rax));
                        emit!(asm.js(fork_failed));
                        emit!(asm.jz(child));
                        // Parent: close write end, then EOF means exec succeeded.
                        emit!(asm.mov(qword_ptr(rsp + 24i32), rax));
                        emit!(asm.mov(edi, dword_ptr(rsp + 4i32)));
                        emit!(asm.mov(eax, 3i32));
                        emit!(asm.syscall());
                        let mut retry_read = asm.create_label();
                        emit!(asm.set_label(&mut retry_read));
                        emit!(asm.mov(edi, dword_ptr(rsp)));
                        emit!(asm.lea(rsi, qword_ptr(rsp + 8i32)));
                        emit!(asm.mov(edx, 4i32));
                        emit!(asm.xor(eax, eax));
                        emit!(asm.syscall());
                        emit!(asm.cmp(eax, -4i32));
                        emit!(asm.je(retry_read));
                        emit!(asm.test(rax, rax));
                        emit!(asm.js(parent_read_failed));
                        emit!(asm.test(rax, rax));
                        emit!(asm.jz(success));
                        emit!(asm.cmp(eax, 4i32));
                        emit!(asm.jne(parent_protocol_failed));
                        emit!(asm.jmp(parent_exec_failed));
                        emit!(asm.set_label(&mut child));
                        emit!(asm.mov(edi, dword_ptr(rsp)));
                        emit!(asm.mov(eax, 3i32));
                        emit!(asm.syscall());
                        lea_rip!(rax, "__quazi_envp".to_string());
                        emit!(asm.mov(rdx, qword_ptr(rax)));
                        emit!(asm.mov(rdi, r12));
                        emit!(asm.mov(rsi, r15));
                        emit!(asm.mov(eax, 59i32));
                        emit!(asm.syscall());
                        emit!(asm.set_label(&mut child_exec_failed));
                        emit!(asm.neg(eax));
                        emit!(asm.mov(dword_ptr(rsp + 8i32), eax));
                        let mut child_write_retry = asm.create_label();
                        emit!(asm.set_label(&mut child_write_retry));
                        emit!(asm.mov(edi, dword_ptr(rsp + 4i32)));
                        emit!(asm.lea(rsi, qword_ptr(rsp + 8i32)));
                        emit!(asm.mov(edx, 4i32));
                        emit!(asm.mov(eax, 1i32));
                        emit!(asm.syscall());
                        emit!(asm.cmp(eax, -4i32));
                        emit!(asm.je(child_write_retry));
                        emit!(asm.mov(edi, 127i32));
                        emit!(asm.mov(eax, 231i32));
                        emit!(asm.syscall());
                        emit!(asm.set_label(&mut success));
                        emit!(asm.mov(edi, dword_ptr(rsp)));
                        emit!(asm.mov(eax, 3i32));
                        emit!(asm.syscall());
                        emit!(asm.mov(rax, qword_ptr(rsp + 24i32)));
                        emit!(asm.mov(qword_ptr(rbx), rax));
                        emit!(asm.mov(rcx, qword_ptr(rsp + 32i32)));
                        emit!(asm.mov(dword_ptr(rcx), 0i32));
                        emit!(asm.xor(eax, eax));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut parent_exec_failed));
                        // Reap the child that reported its execve errno.
                        emit!(asm.mov(edi, dword_ptr(rsp)));
                        emit!(asm.mov(eax, 3i32));
                        emit!(asm.syscall());
                        emit!(asm.mov(rdi, qword_ptr(rsp + 24i32)));
                        emit!(asm.lea(rsi, qword_ptr(rsp + 4i32)));
                        emit!(asm.xor(edx, edx));
                        emit!(asm.xor(r10d, r10d));
                        emit!(asm.mov(eax, 61i32));
                        emit!(asm.syscall());
                        emit!(asm.cmp(eax, -4i32));
                        emit!(asm.je(reap_after_exec_failure));
                        emit!(asm.mov(eax, dword_ptr(rsp + 8i32)));
                        emit!(asm.jmp(failed));
                        emit!(asm.set_label(&mut reap_after_exec_failure));
                        emit!(asm.mov(rdi, qword_ptr(rsp + 24i32)));
                        emit!(asm.lea(rsi, qword_ptr(rsp + 4i32)));
                        emit!(asm.xor(edx, edx));
                        emit!(asm.xor(r10d, r10d));
                        emit!(asm.mov(eax, 61i32));
                        emit!(asm.syscall());
                        emit!(asm.cmp(eax, -4i32));
                        emit!(asm.je(reap_after_exec_failure));
                        emit!(asm.mov(eax, dword_ptr(rsp + 8i32)));
                        emit!(asm.jmp(failed));
                        emit!(asm.set_label(&mut parent_read_failed));
                        emit!(asm.neg(eax));
                        emit!(asm.mov(dword_ptr(rsp + 8i32), eax));
                        emit!(asm.jmp(cleanup_after_read_failure));
                        emit!(asm.set_label(&mut parent_protocol_failed));
                        emit!(asm.mov(dword_ptr(rsp + 8i32), 5i32)); // EIO: broken error-pipe protocol
                        emit!(asm.set_label(&mut cleanup_after_read_failure));
                        emit!(asm.mov(edi, dword_ptr(rsp)));
                        emit!(asm.mov(eax, 3i32));
                        emit!(asm.syscall());
                        emit!(asm.mov(rdi, qword_ptr(rsp + 24i32)));
                        emit!(asm.mov(esi, 9i32));
                        emit!(asm.mov(eax, 62i32));
                        emit!(asm.syscall());
                        emit!(asm.set_label(&mut reap_after_read_failure));
                        emit!(asm.mov(rdi, qword_ptr(rsp + 24i32)));
                        emit!(asm.lea(rsi, qword_ptr(rsp + 4i32)));
                        emit!(asm.xor(edx, edx));
                        emit!(asm.xor(r10d, r10d));
                        emit!(asm.mov(eax, 61i32));
                        emit!(asm.syscall());
                        emit!(asm.cmp(eax, -4i32));
                        emit!(asm.je(reap_after_read_failure));
                        emit!(asm.mov(eax, dword_ptr(rsp + 8i32)));
                        emit!(asm.jmp(failed));
                        emit!(asm.set_label(&mut no_environment));
                        emit!(asm.mov(eax, 38i32)); // ENOSYS until an embedder initializes envp
                        emit!(asm.jmp(failed));
                        emit!(asm.set_label(&mut allocation_failed));
                        emit!(asm.mov(eax, 7i32)); // E2BIG
                        emit!(asm.jmp(failed));
                        emit!(asm.set_label(&mut mmap_failed));
                        emit!(asm.neg(eax));
                        emit!(asm.jmp(failed));
                        emit!(asm.set_label(&mut pipe_failed));
                        emit!(asm.neg(eax));
                        emit!(asm.jmp(failed));
                        emit!(asm.set_label(&mut fork_failed));
                        emit!(asm.neg(eax));
                        emit!(asm.mov(dword_ptr(rsp + 8i32), eax));
                        emit!(asm.mov(edi, dword_ptr(rsp)));
                        emit!(asm.mov(eax, 3i32));
                        emit!(asm.syscall());
                        emit!(asm.mov(edi, dword_ptr(rsp + 4i32)));
                        emit!(asm.mov(eax, 3i32));
                        emit!(asm.syscall());
                        emit!(asm.mov(eax, dword_ptr(rsp + 8i32)));
                        emit!(asm.set_label(&mut failed));
                        emit!(asm.mov(rcx, qword_ptr(rsp + 32i32)));
                        emit!(asm.mov(dword_ptr(rcx), eax));
                        emit!(asm.mov(rax, -1i64));
                        emit!(asm.set_label(&mut finished));
                        emit!(asm.mov(qword_ptr(rsp + 56i32), rax));
                        // Release the argv mapping in the parent path. The child exits
                        // above, so this does not run after fork in the child.
                        emit!(asm.test(qword_ptr(rsp + 48i32), 1i32));
                        emit!(asm.jz(unmap_done));
                        emit!(asm.mov(rdi, r15));
                        emit!(asm.mov(rsi, qword_ptr(rsp + 16i32)));
                        emit!(asm.mov(eax, 11i32));
                        emit!(asm.syscall());
                        emit!(asm.set_label(&mut unmap_done));
                        emit!(asm.mov(rax, qword_ptr(rsp + 56i32)));
                        emit!(asm.add(rsp, 64i32));
                        emit!(asm.mov(slot(dst), rax));
                        emit!(asm.pop(r15));
                        emit!(asm.pop(r14));
                        emit!(asm.pop(r13));
                        emit!(asm.pop(r12));
                        emit!(asm.pop(rbx));
                    }
                    38 => {
                        if is_netbsd {
                            return Err(BackendError("NetBSD process intrinsics need a libc-backed implementation; refusing Linux syscalls".to_string()));
                        }

                        // quazi.process.wait(handle, kind_out, value_out, error_out) -> 0/-1
                        // kind_out is 0 for an exit code and 1 for a signal.
                        emit!(asm.push(rbx));
                        emit!(asm.push(r12));
                        emit!(asm.push(r13));
                        emit!(asm.push(r14));
                        let mut no_handle = asm.create_label();
                        let mut failed = asm.create_label();
                        let mut signaled = asm.create_label();
                        let mut finished = asm.create_label();
                        emit!(asm.mov(r12, slot(dst)));
                        emit!(asm.mov(r13, slot(dst + 1)));
                        emit!(asm.mov(r14, slot(dst + 2)));
                        emit!(asm.mov(rbx, slot(dst + 3)));
                        if is_win64 {
                            emit!(asm.sub(rsp, 48i32));
                        } else {
                            emit!(asm.sub(rsp, 16i32));
                        }
                        emit!(asm.test(r12, r12));
                        emit!(asm.jz(no_handle));
                        if is_win64 {
                            // shadow space plus one DWORD result, rounded for alignment.
                            emit!(asm.mov(rcx, r12));
                            emit!(asm.mov(edx, u32::MAX as i32));
                            call_ext!("WaitForSingleObject".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jne(failed));
                            emit!(asm.mov(rcx, r12));
                            emit!(asm.lea(rdx, qword_ptr(rsp + 32i32)));
                            call_ext!("GetExitCodeProcess".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jz(failed));
                            emit!(asm.mov(rcx, r12));
                            call_ext!("CloseHandle".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jz(failed));
                            emit!(asm.mov(dword_ptr(r13), 0i32));
                            emit!(asm.mov(eax, dword_ptr(rsp + 32i32)));
                            emit!(asm.mov(dword_ptr(r14), eax));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.jmp(finished));
                        } else {
                            // wait4(pid, &status, 0, NULL), retrying EINTR.
                            let mut retry = asm.create_label();
                            emit!(asm.set_label(&mut retry));
                            emit!(asm.mov(rdi, r12));
                            emit!(asm.mov(rsi, rsp));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.xor(r10d, r10d));
                            emit!(asm.mov(eax, 61i32));
                            emit!(asm.syscall());
                            emit!(asm.cmp(eax, -4i32));
                            emit!(asm.je(retry));
                            emit!(asm.test(rax, rax));
                            emit!(asm.js(failed));
                            emit!(asm.mov(eax, dword_ptr(rsp)));
                            emit!(asm.mov(ecx, eax));
                            emit!(asm.and(ecx, 127i32));
                            emit!(asm.test(ecx, ecx));
                            emit!(asm.jne(signaled));
                            emit!(asm.shr(eax, 8u32));
                            emit!(asm.and(eax, 255i32));
                            emit!(asm.mov(dword_ptr(r13), 0i32));
                            emit!(asm.mov(dword_ptr(r14), eax));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.jmp(finished));
                            emit!(asm.set_label(&mut signaled));
                            emit!(asm.mov(dword_ptr(r13), 1i32));
                            emit!(asm.mov(dword_ptr(r14), ecx));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.jmp(finished));
                        }
                        emit!(asm.set_label(&mut no_handle));
                        emit!(asm.xor(eax, eax));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut failed));
                        if is_win64 {
                            call_ext!("GetLastError".into(), RelocKind::Plt32);
                        } else {
                            emit!(asm.neg(eax));
                        }
                        emit!(asm.mov(dword_ptr(rbx), eax));
                        emit!(asm.mov(rax, -1i64));
                        emit!(asm.set_label(&mut finished));
                        if is_win64 {
                            emit!(asm.add(rsp, 48i32));
                        } else {
                            emit!(asm.add(rsp, 16i32));
                        }
                        emit!(asm.mov(slot(dst), rax));
                        emit!(asm.pop(r14));
                        emit!(asm.pop(r13));
                        emit!(asm.pop(r12));
                        emit!(asm.pop(rbx));
                    }
                    40 => {
                        if is_netbsd {
                            return Err(BackendError("NetBSD process intrinsics need a libc-backed implementation; refusing Linux syscalls".to_string()));
                        }

                        // quazi.process.terminate(handle, error_out) -> 0/-1.
                        // This is deliberately non-consuming; wait/close own reaping.
                        emit!(asm.push(rbx));
                        emit!(asm.push(r12));
                        let mut no_handle = asm.create_label();
                        let mut failed = asm.create_label();
                        let mut finished = asm.create_label();
                        emit!(asm.mov(r12, slot(dst)));
                        emit!(asm.mov(rbx, slot(dst + 1)));
                        emit!(asm.test(r12, r12));
                        emit!(asm.jz(no_handle));
                        if is_win64 {
                            emit!(asm.sub(rsp, 32i32));
                            emit!(asm.mov(rcx, r12));
                            emit!(asm.mov(edx, 1i32));
                            call_ext!("TerminateProcess".into(), RelocKind::Plt32);
                            emit!(asm.add(rsp, 32i32));
                            emit!(asm.test(eax, eax));
                            emit!(asm.jz(failed));
                        } else {
                            emit!(asm.mov(rdi, r12));
                            emit!(asm.mov(esi, 9i32)); // SIGKILL
                            emit!(asm.mov(eax, 62i32)); // kill
                            emit!(asm.syscall());
                            emit!(asm.test(rax, rax));
                            emit!(asm.js(failed));
                        }
                        emit!(asm.xor(eax, eax));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut no_handle));
                        emit!(asm.xor(eax, eax));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut failed));
                        if is_win64 {
                            call_ext!("GetLastError".into(), RelocKind::Plt32);
                        } else {
                            emit!(asm.neg(eax));
                        }
                        emit!(asm.mov(dword_ptr(rbx), eax));
                        emit!(asm.mov(rax, -1i64));
                        emit!(asm.set_label(&mut finished));
                        emit!(asm.mov(slot(dst), rax));
                        emit!(asm.pop(r12));
                        emit!(asm.pop(rbx));
                    }
                    41 => {
                        if is_netbsd {
                            return Err(BackendError("NetBSD process intrinsics need a libc-backed implementation; refusing Linux syscalls".to_string()));
                        }

                        // quazi.process.close(handle, error_out) -> 0/-1.
                        // A live child is killed and reaped before its handle is released.
                        emit!(asm.push(rbx));
                        emit!(asm.push(r12));
                        let mut no_handle = asm.create_label();
                        let mut terminate = asm.create_label();
                        let mut wait = asm.create_label();
                        let mut failed = asm.create_label();
                        let mut finished = asm.create_label();
                        emit!(asm.mov(r12, slot(dst)));
                        emit!(asm.mov(rbx, slot(dst + 1)));
                        if is_win64 {
                            emit!(asm.sub(rsp, 32i32));
                        } else {
                            emit!(asm.sub(rsp, 16i32));
                        }
                        emit!(asm.test(r12, r12));
                        emit!(asm.jz(no_handle));
                        if is_win64 {
                            emit!(asm.mov(rcx, r12));
                            emit!(asm.xor(edx, edx));
                            call_ext!("WaitForSingleObject".into(), RelocKind::Plt32);
                            emit!(asm.cmp(eax, 258i32));
                            emit!(asm.je(terminate));
                            emit!(asm.test(eax, eax));
                            emit!(asm.jne(failed));
                            emit!(asm.jmp(wait));
                            emit!(asm.set_label(&mut terminate));
                            emit!(asm.mov(rcx, r12));
                            emit!(asm.mov(edx, 1i32));
                            call_ext!("TerminateProcess".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jz(failed));
                            emit!(asm.set_label(&mut wait));
                            emit!(asm.mov(rcx, r12));
                            emit!(asm.mov(edx, u32::MAX as i32));
                            call_ext!("WaitForSingleObject".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jne(failed));
                            emit!(asm.mov(rcx, r12));
                            call_ext!("CloseHandle".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jz(failed));
                        } else {
                            let mut probe_retry = asm.create_label();
                            let mut reap_retry = asm.create_label();
                            emit!(asm.set_label(&mut probe_retry));
                            emit!(asm.mov(rdi, r12));
                            emit!(asm.mov(rsi, rsp));
                            emit!(asm.mov(edx, 1i32)); // WNOHANG
                            emit!(asm.xor(r10d, r10d));
                            emit!(asm.mov(eax, 61i32));
                            emit!(asm.syscall());
                            emit!(asm.cmp(eax, -4i32));
                            emit!(asm.je(probe_retry));
                            emit!(asm.test(rax, rax));
                            emit!(asm.js(failed));
                            emit!(asm.test(rax, rax));
                            emit!(asm.jz(terminate));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.jmp(finished));
                            emit!(asm.set_label(&mut terminate));
                            emit!(asm.mov(rdi, r12));
                            emit!(asm.mov(esi, 9i32));
                            emit!(asm.mov(eax, 62i32));
                            emit!(asm.syscall());
                            emit!(asm.test(rax, rax));
                            emit!(asm.js(failed));
                            emit!(asm.set_label(&mut reap_retry));
                            emit!(asm.mov(rdi, r12));
                            emit!(asm.mov(rsi, rsp));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.xor(r10d, r10d));
                            emit!(asm.mov(eax, 61i32));
                            emit!(asm.syscall());
                            emit!(asm.cmp(eax, -4i32));
                            emit!(asm.je(reap_retry));
                            emit!(asm.test(rax, rax));
                            emit!(asm.js(failed));
                        }
                        emit!(asm.xor(eax, eax));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut no_handle));
                        emit!(asm.xor(eax, eax));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut failed));
                        if is_win64 {
                            call_ext!("GetLastError".into(), RelocKind::Plt32);
                        } else {
                            emit!(asm.neg(eax));
                        }
                        emit!(asm.mov(dword_ptr(rbx), eax));
                        emit!(asm.mov(rax, -1i64));
                        emit!(asm.set_label(&mut finished));
                        if is_win64 {
                            emit!(asm.add(rsp, 32i32));
                        } else {
                            emit!(asm.add(rsp, 16i32));
                        }
                        emit!(asm.mov(slot(dst), rax));
                        emit!(asm.pop(r12));
                        emit!(asm.pop(rbx));
                    }
                    39 => {
                        if is_netbsd {
                            return Err(BackendError("NetBSD process intrinsics need a libc-backed implementation; refusing Linux syscalls".to_string()));
                        }

                        // quazi.process.try_wait(handle, exited_out, kind_out, value_out,
                        // error_out) -> 0/-1. A live child sets exited_out to zero.
                        emit!(asm.push(rbx));
                        emit!(asm.push(r12));
                        emit!(asm.push(r13));
                        emit!(asm.push(r14));
                        emit!(asm.push(r15));
                        let mut live = asm.create_label();
                        let mut failed = asm.create_label();
                        let mut signaled = asm.create_label();
                        let mut finished = asm.create_label();
                        emit!(asm.mov(r12, slot(dst)));
                        emit!(asm.mov(r13, slot(dst + 1)));
                        emit!(asm.mov(r14, slot(dst + 2)));
                        emit!(asm.mov(r15, slot(dst + 3)));
                        emit!(asm.mov(rbx, slot(dst + 4)));
                        if is_win64 {
                            emit!(asm.sub(rsp, 48i32));
                        } else {
                            emit!(asm.sub(rsp, 16i32));
                        }
                        emit!(asm.test(r12, r12));
                        emit!(asm.jz(live));
                        if is_win64 {
                            emit!(asm.mov(rcx, r12));
                            emit!(asm.xor(edx, edx));
                            call_ext!("WaitForSingleObject".into(), RelocKind::Plt32);
                            emit!(asm.cmp(eax, 258i32)); // WAIT_TIMEOUT
                            emit!(asm.je(live));
                            emit!(asm.test(eax, eax));
                            emit!(asm.jne(failed));
                            emit!(asm.mov(rcx, r12));
                            emit!(asm.lea(rdx, qword_ptr(rsp + 32i32)));
                            call_ext!("GetExitCodeProcess".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jz(failed));
                            emit!(asm.mov(rcx, r12));
                            call_ext!("CloseHandle".into(), RelocKind::Plt32);
                            emit!(asm.test(eax, eax));
                            emit!(asm.jz(failed));
                            emit!(asm.mov(dword_ptr(r13), 1i32));
                            emit!(asm.mov(dword_ptr(r14), 0i32));
                            emit!(asm.mov(eax, dword_ptr(rsp + 32i32)));
                            emit!(asm.mov(dword_ptr(r15), eax));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.jmp(finished));
                        } else {
                            let mut retry = asm.create_label();
                            emit!(asm.set_label(&mut retry));
                            emit!(asm.mov(rdi, r12));
                            emit!(asm.mov(rsi, rsp));
                            emit!(asm.mov(edx, 1i32)); // WNOHANG
                            emit!(asm.xor(r10d, r10d));
                            emit!(asm.mov(eax, 61i32));
                            emit!(asm.syscall());
                            emit!(asm.cmp(eax, -4i32));
                            emit!(asm.je(retry));
                            emit!(asm.test(rax, rax));
                            emit!(asm.jz(live));
                            emit!(asm.js(failed));
                            emit!(asm.mov(eax, dword_ptr(rsp)));
                            emit!(asm.mov(ecx, eax));
                            emit!(asm.and(ecx, 127i32));
                            emit!(asm.test(ecx, ecx));
                            emit!(asm.jne(signaled));
                            emit!(asm.shr(eax, 8u32));
                            emit!(asm.and(eax, 255i32));
                            emit!(asm.mov(dword_ptr(r13), 1i32));
                            emit!(asm.mov(dword_ptr(r14), 0i32));
                            emit!(asm.mov(dword_ptr(r15), eax));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.jmp(finished));
                            emit!(asm.set_label(&mut signaled));
                            emit!(asm.mov(dword_ptr(r13), 1i32));
                            emit!(asm.mov(dword_ptr(r14), 1i32));
                            emit!(asm.mov(dword_ptr(r15), ecx));
                            emit!(asm.xor(eax, eax));
                            emit!(asm.jmp(finished));
                        }
                        emit!(asm.set_label(&mut live));
                        emit!(asm.mov(dword_ptr(r13), 0i32));
                        emit!(asm.xor(eax, eax));
                        emit!(asm.jmp(finished));
                        emit!(asm.set_label(&mut failed));
                        if is_win64 {
                            call_ext!("GetLastError".into(), RelocKind::Plt32);
                        } else {
                            emit!(asm.neg(eax));
                        }
                        emit!(asm.mov(dword_ptr(rbx), eax));
                        emit!(asm.mov(rax, -1i64));
                        emit!(asm.set_label(&mut finished));
                        if is_win64 {
                            emit!(asm.add(rsp, 48i32));
                        } else {
                            emit!(asm.add(rsp, 16i32));
                        }
                        emit!(asm.mov(slot(dst), rax));
                        emit!(asm.pop(r15));
                        emit!(asm.pop(r14));
                        emit!(asm.pop(r13));
                        emit!(asm.pop(r12));
                        emit!(asm.pop(rbx));
                    }
                    47 => {
                        // quazi.signal.install(signal: i32, handler: CFn) -> i64:
                        // install a SA_SIGINFO | SA_RESTART handler through raw
                        // rt_sigaction with the embedded `__quazi_sigreturn`
                        // restorer (Linux without libc). Otherwise returns -1.
                        // With libc, preempting a qoroutine inside a libc call
                        // (malloc arena locks, per-thread state) is unsafe.
                        if is_win64 || is_netbsd || self.target.libc {
                            emit!(asm.mov(rax, -1i64));
                        } else {
                            emit!(asm.sub(rsp, 32i32));
                            emit!(asm.mov(rax, slot(dst + 1)));
                            emit!(asm.mov(qword_ptr(rsp), rax));
                            emit!(asm.mov(rax, 0x1400_0004i64));
                            emit!(asm.mov(qword_ptr(rsp + 8i32), rax));
                            lea_rip!(rax, "__quazi_sigreturn".to_string());
                            emit!(asm.mov(qword_ptr(rsp + 16i32), rax));
                            emit!(asm.mov(qword_ptr(rsp + 24i32), 0i32));
                            emit!(asm.mov(rdi, slot(dst)));
                            emit!(asm.mov(rsi, rsp));
                            emit!(asm.xor(edx, edx));
                            emit!(asm.mov(r10d, 8i32));
                            emit!(asm.mov(eax, 13i32));
                            emit!(asm.syscall());
                            emit!(asm.add(rsp, 32i32));
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    48 => {
                        // quazi.f64.sqrt(x: f64) -> f64: SSE2 `sqrtsd`, correctly
                        // rounded, NaN for negative input, -0.0 kept.
                        emit!(asm.movsd_2(xmm0, slot(dst)));
                        emit!(asm.sqrtsd(xmm0, xmm0));
                        emit!(asm.movsd_2(slot(dst), xmm0));
                    }
                    51..=63 => numeric_cast::emit(asm, slot(dst), id)?,
                    64 | 65 => {
                        // Overflow flag of the 64-bit product of two slots.
                        emit!(asm.mov(rax, slot(dst)));
                        if id == 64 {
                            emit!(asm.imul_2(rax, slot(dst + 1)));
                        } else {
                            emit!(asm.mul(slot(dst + 1)));
                        }
                        emit!(asm.seto(al));
                        emit!(asm.movzx(eax, al));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    66..=68 => {
                        // quazi.int.wrapping_{add,sub,mul}: two's-complement
                        // 64-bit arithmetic without overflow checks.
                        emit!(asm.mov(rax, slot(dst)));
                        match id {
                            66 => emit!(asm.add(rax, slot(dst + 1))),
                            67 => emit!(asm.sub(rax, slot(dst + 1))),
                            _ => emit!(asm.imul_2(rax, slot(dst + 1))),
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    49 | 50 => {
                        // quazi.f64.to_bits(x: f64) -> u64 and
                        // quazi.f64.from_bits(bits: u64) -> f64: registers hold
                        // the IEEE-754 bits either way, so the value stays.
                    }
                    69 => {
                        // quazi.thread.current() -> u64: a nonzero id of the
                        // calling OS thread, unique among live threads.
                        if is_win64 {
                            // TEB ClientId.UniqueThread.
                            emit!(asm.mov(rax, qword_ptr(0x48).gs()));
                        } else if is_netbsd {
                            call_ext!("_lwp_self".into(), RelocKind::Plt32);
                            emit!(asm.mov(eax, eax));
                        } else if is_freestanding {
                            // Quazi starts no threads in a freestanding image.
                            emit!(asm.mov(eax, 1i32));
                        } else {
                            emit!(asm.mov(eax, 186i32)); // gettid
                            emit!(asm.syscall());
                        }
                        emit!(asm.mov(slot(dst), rax));
                    }
                    70 => {
                        // quazi.panic.unwind(stop: *u8): run the cleanup pad
                        // (D-041) of every caller frame below `stop`, innermost
                        // first. Each frame's pad slot is cleared before its
                        // pad runs; a slot whose target lacks PAD_MAGIC (a
                        // foreign frame) is skipped, and the walk ends at a
                        // null or non-increasing frame pointer.
                        let mut walk = asm.create_label();
                        let mut next = asm.create_label();
                        let mut done = asm.create_label();
                        // 40 bytes keep `call` entering pads 16-aligned.
                        emit!(asm.sub(rsp, 40i32));
                        emit!(asm.mov(rax, slot(dst)));
                        emit!(asm.mov(qword_ptr(rsp), rax)); // stop
                        emit!(asm.mov(qword_ptr(rsp + 16), rbp)); // own frame
                        emit!(asm.mov(rax, qword_ptr(rbp))); // caller frame
                        emit!(asm.set_label(&mut walk));
                        emit!(asm.test(rax, rax));
                        emit!(asm.jz(done));
                        emit!(asm.cmp(rax, qword_ptr(rsp)));
                        emit!(asm.jae(done));
                        emit!(asm.mov(qword_ptr(rsp + 8), rax)); // frame
                        emit!(asm.mov(rcx, qword_ptr(rax + PAD_SLOT_DISP)));
                        emit!(asm.test(rcx, rcx));
                        emit!(asm.jz(next));
                        emit!(asm.mov(qword_ptr(rax + PAD_SLOT_DISP), 0i32));
                        emit!(asm.cmp(dword_ptr(rcx), u32::from_le_bytes(PAD_MAGIC) as i32));
                        emit!(asm.jne(next));
                        emit!(asm.mov(rbp, rax));
                        emit!(asm.call(rcx));
                        emit!(asm.mov(rbp, qword_ptr(rsp + 16)));
                        emit!(asm.set_label(&mut next));
                        emit!(asm.mov(rcx, qword_ptr(rsp + 8)));
                        emit!(asm.mov(rax, qword_ptr(rcx)));
                        emit!(asm.cmp(rax, rcx));
                        emit!(asm.ja(walk));
                        emit!(asm.set_label(&mut done));
                        emit!(asm.add(rsp, 40i32));
                        self.rax_slot.set(None);
                    }
                    45 => {
                        // quazi.stack.pointer() -> *u8: the current machine stack
                        // pointer (lets runtime code find the stack it runs on).
                        emit!(asm.mov(rax, rsp));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    46 => {
                        // quazi.ptr.offset_from(p: *u8, base: *u8) -> isize: the
                        // byte distance p - base. No pointer is rebuilt from it.
                        emit!(asm.mov(rax, slot(dst)));
                        emit!(asm.sub(rax, slot(dst + 1)));
                        emit!(asm.mov(slot(dst), rax));
                    }
                    44 => {
                        // quazi.runtime.state() -> *u8: the zero-initialized,
                        // 16-byte aligned 128-byte process runtime state block.
                        lea_rip!(rax, "__quazi_runtime_state".to_string());
                        emit!(asm.mov(slot(dst), rax));
                    }
                    42 => {
                        // quazi.context.switch(save: *u8, restore: *u8): store the
                        // callee-saved machine state in `save` and resume the one in
                        // `restore`. Layout (bytes): rbx 0, rbp 8, r12 16, r13 24,
                        // r14 32, r15 40, rip 48, rsp 56, rsi 64, rdi 72, mxcsr 80
                        // (u32), x87 control word 84 (u16), Windows TIB stack base
                        // 88 and limit 96, Windows xmm6-xmm15 112..272.
                        // VM registers live in the frame, so they survive.
                        let mut resume = asm.create_label();
                        emit!(asm.mov(rax, slot(dst)));
                        emit!(asm.mov(rdx, slot(dst + 1)));
                        for (offset, register) in [(0, rbx), (8, rbp), (16, r12), (24, r13), (32, r14), (40, r15), (64, rsi), (72, rdi)] {
                            emit!(asm.mov(qword_ptr(rax + offset), register));
                        }
                        emit!(asm.stmxcsr(dword_ptr(rax + 80)));
                        emit!(asm.fnstcw(word_ptr(rax + 84)));
                        emit!(asm.lea(rcx, ptr(resume)));
                        emit!(asm.mov(qword_ptr(rax + 48), rcx));
                        emit!(asm.mov(qword_ptr(rax + 56), rsp));
                        if is_win64 {
                            emit!(asm.mov(rcx, qword_ptr(0x08).gs()));
                            emit!(asm.mov(qword_ptr(rax + 88), rcx));
                            emit!(asm.mov(rcx, qword_ptr(0x10).gs()));
                            emit!(asm.mov(qword_ptr(rax + 96), rcx));
                            for (index, register) in [xmm6, xmm7, xmm8, xmm9, xmm10, xmm11, xmm12, xmm13, xmm14, xmm15].into_iter().enumerate() {
                                emit!(asm.movdqu(xmmword_ptr(rax + (112 + index * 16) as i32), register));
                            }
                            emit!(asm.mov(rcx, qword_ptr(rdx + 88)));
                            emit!(asm.mov(qword_ptr(0x08).gs(), rcx));
                            emit!(asm.mov(rcx, qword_ptr(rdx + 96)));
                            emit!(asm.mov(qword_ptr(0x10).gs(), rcx));
                            for (index, register) in [xmm6, xmm7, xmm8, xmm9, xmm10, xmm11, xmm12, xmm13, xmm14, xmm15].into_iter().enumerate() {
                                emit!(asm.movdqu(register, xmmword_ptr(rdx + (112 + index * 16) as i32)));
                            }
                        }
                        for (offset, register) in [(0, rbx), (8, rbp), (16, r12), (24, r13), (32, r14), (40, r15), (64, rsi), (72, rdi)] {
                            emit!(asm.mov(register, qword_ptr(rdx + offset)));
                        }
                        emit!(asm.ldmxcsr(dword_ptr(rdx + 80)));
                        emit!(asm.fldcw(word_ptr(rdx + 84)));
                        if is_win64 {
                            // A fresh context starts like a call whose first
                            // argument is the saved rdi; rcx is volatile otherwise.
                            emit!(asm.mov(rcx, rdi));
                        }
                        emit!(asm.mov(rsp, qword_ptr(rdx + 56)));
                        emit!(asm.jmp(qword_ptr(rdx + 48)));
                        emit!(asm.set_label(&mut resume));
                    }
                    _ => {
                        return Err(BackendError(format!("unknown intrinsic id {id}")));
                    }
                }
                // Intrinsic bodies use rax freely (strlen walks its pointer
                // in rax): it no longer caches any slot.
                self.rax_slot.set(None);
            }

            Some(Opcode::CallExt) => {
                let (dst, idx) = instr.ri16();
                let c_variadic = (instr.flags & 0x80) != 0;
                let arg_count = (instr.flags & 0x7F) as usize;
                match chunk.constants.get(idx as usize) {
                    Some(ConstPoolEntry::Str(sym)) => {
                        let sym = sym.clone();
                        if is_win64 {
                            for (i, &reg) in WIN64_REGS.iter().enumerate().take(arg_count.min(4)) {
                                emit!(asm.mov(reg, slot(i as u8)));
                            }
                            if arg_count > 4 {
                                emit!(asm.mov(rax, slot(4)));
                                emit!(asm.mov(qword_ptr(rsp + 32i32), rax));
                            }
                            if arg_count > 5 {
                                emit!(asm.mov(rax, slot(5)));
                                emit!(asm.mov(qword_ptr(rsp + 40i32), rax));
                            }
                        } else {
                            for (i, &reg) in SYSV_REGS.iter().enumerate().take(arg_count) {
                                emit!(asm.mov(reg, slot(i as u8)));
                            }
                            if c_variadic {
                                // SysV ABI requires AL to contain the number of vector registers
                                // used for variadic arguments. We currently don't pass floats
                                // to variadic functions, so we set AL (via RAX) to 0.
                                emit!(asm.xor(rax, rax));
                            }
                        }
                        call_ext!(sym, RelocKind::Plt32);
                        emit!(asm.mov(slot(dst), rax));
                    }
                    _ => {
                        emit!(asm.xor(rax, rax));
                        emit!(asm.mov(slot(dst), rax));
                    }
                }
            }

            Some(Opcode::StrLen) => {
                let (dst, src, _) = instr.rrr();
                // inline strlen: scan bytes until null
                let mut loop_lbl = asm.create_label();
                let mut done_lbl = asm.create_label();
                emit!(asm.mov(rax, slot(src))); // rax = pointer
                emit!(asm.xor(rcx, rcx)); // rcx = length = 0
                emit!(asm.set_label(&mut loop_lbl));
                emit!(asm.movzx(rdx, byte_ptr(rax))); // rdx = *rax
                emit!(asm.test(rdx, rdx)); // null?
                emit!(asm.je(done_lbl));
                emit!(asm.inc(rax));
                emit!(asm.inc(rcx));
                emit!(asm.jmp(loop_lbl));
                emit!(asm.set_label(&mut done_lbl));
                emit!(asm.mov(slot(dst), rcx));
            }

            Some(Opcode::StrToInt) => {
                let (dst, src, _) = instr.rrr();
                if is_win64 {
                    emit!(asm.mov(rcx, slot(src)));
                } else {
                    emit!(asm.mov(rdi, slot(src)));
                }
                call_ext!("atoll".into(), RelocKind::Plt32);
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::StrToFloat) => {
                let (dst, src, _) = instr.rrr();
                if is_win64 {
                    emit!(asm.mov(rcx, slot(src)));
                    emit!(asm.xor(rdx, rdx));
                } else {
                    emit!(asm.mov(rdi, slot(src)));
                    emit!(asm.xor(rsi, rsi));
                }
                call_ext!("strtod".into(), RelocKind::Plt32);
                emit!(asm.movsd_2(slot(dst), xmm0));
            }

            Some(Opcode::PrimToStr) => {
                let (dst, src, type_tag) = instr.rrr();
                let buf_sym = self
                    .bss_syms
                    .get(qzi_idx)
                    .and_then(|s| s.as_ref())
                    .cloned()
                    .unwrap_or_else(|| format!("__quazi_itoa_missing_{}", qzi_idx));

                match type_tag {
                    1 => {
                        emit!(asm.mov(rax, slot(src)));
                        if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                            emit!(asm.mov(r11, slot(instr.ops[3])));
                        } else {
                            lea_rip!(r11, buf_sym.clone());
                        }
                        emit_float_to_string(asm, 6, true).map_err(err)?;
                    }
                    2 => {
                        // bool: emit "true" or "false" directly into static buffer
                        // if (slot(src) != 0) strcpy(buf, "true") else strcpy(buf, "false")
                        let mut lbl_false = asm.create_label();
                        let mut lbl_end = asm.create_label();
                        emit!(asm.mov(rax, slot(src)));
                        emit!(asm.test(rax, rax));
                        emit!(asm.jz(lbl_false));
                        // true branch
                        if is_win64 {
                            if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                                emit!(asm.mov(rcx, slot(instr.ops[3])));
                            } else {
                                lea_rip!(rcx, buf_sym.clone());
                            }
                        } else {
                            if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                                emit!(asm.mov(rdi, slot(instr.ops[3])));
                            } else {
                                lea_rip!(rdi, buf_sym.clone());
                            }
                        }
                        // Write "true\0" — store dword "true" (LE: 0x65757274) + byte null
                        emit!(asm.mov(rax, 0x65757274u64 as i64));
                        if is_win64 {
                            emit!(asm.mov(dword_ptr(rcx), eax));
                            emit!(asm.mov(byte_ptr(rcx + 4i32), 0i32));
                        } else {
                            emit!(asm.mov(dword_ptr(rdi), eax));
                            emit!(asm.mov(byte_ptr(rdi + 4i32), 0i32));
                        }
                        emit!(asm.jmp(lbl_end));
                        emit!(asm.set_label(&mut lbl_false));
                        // false branch: "false\0" = 6 bytes
                        if is_win64 {
                            if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                                emit!(asm.mov(rcx, slot(instr.ops[3])));
                            } else {
                                lea_rip!(rcx, buf_sym.clone());
                            }
                        } else {
                            if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                                emit!(asm.mov(rdi, slot(instr.ops[3])));
                            } else {
                                lea_rip!(rdi, buf_sym.clone());
                            }
                        }
                        emit!(asm.mov(rax, 0x736c6166u64 as i64)); // "fals" LE
                        if is_win64 {
                            emit!(asm.mov(dword_ptr(rcx), eax));
                            emit!(asm.mov(word_ptr(rcx + 4i32), 0x65u32 as i32));
                        // "e\0"
                        } else {
                            emit!(asm.mov(dword_ptr(rdi), eax));
                            emit!(asm.mov(word_ptr(rdi + 4i32), 0x65u32 as i32));
                            // "e\0"
                        }
                        emit!(asm.set_label(&mut lbl_end));
                    }
                    // Integer hex/octal: compact inline conversion, no libc.
                    3..=5 => {
                        emit!(asm.mov(rax, slot(src)));
                        if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                            emit!(asm.mov(r11, slot(instr.ops[3])));
                        } else {
                            lea_rip!(r11, buf_sym.clone());
                        }
                        emit_integer_to_string(
                            asm,
                            if type_tag == 5 { 8 } else { 16 },
                            type_tag == 4,
                            false,
                        )
                        .map_err(err)?;
                    }
                    // Binary: inline bit-loop using BSR, no libc needed.
                    // Output: strip leading zeros, write '0'/'1' chars, null-terminate.
                    6 => {
                        let mut lbl_nonzero = asm.create_label();
                        let mut lbl_loop = asm.create_label();
                        let mut lbl_last_bit = asm.create_label();
                        let mut lbl_done = asm.create_label();

                        emit!(asm.mov(rax, slot(src)));
                        if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                            emit!(asm.mov(r11, slot(instr.ops[3])));
                        } else {
                            lea_rip!(r11, buf_sym.clone());
                        }

                        // Zero shortcut: write "0\0"
                        emit!(asm.test(rax, rax));
                        emit!(asm.jnz(lbl_nonzero));
                        emit!(asm.mov(byte_ptr(r11), 48i32)); // '0'
                        emit!(asm.mov(byte_ptr(r11 + 1i32), 0i32)); // '\0'
                        emit!(asm.jmp(lbl_done));

                        emit!(asm.set_label(&mut lbl_nonzero));
                        emit!(asm.bsr(rcx, rax)); // rcx = index of highest set bit
                        emit!(asm.mov(r10, r11)); // r10 = write pointer

                        emit!(asm.set_label(&mut lbl_loop));
                        emit!(asm.mov(r9, rax));
                        emit!(asm.shr(r9, cl)); // r9 = rax >> rcx
                        emit!(asm.and(r9, 1i32));
                        emit!(asm.add(r9, 48i32)); // '0' or '1'
                        emit!(asm.mov(byte_ptr(r10), r9b));
                        emit!(asm.inc(r10));
                        // If rcx == 0, this was the last (least significant) bit
                        emit!(asm.test(rcx, rcx));
                        emit!(asm.jz(lbl_last_bit));
                        emit!(asm.dec(rcx));
                        emit!(asm.jmp(lbl_loop));

                        emit!(asm.set_label(&mut lbl_last_bit));
                        emit!(asm.mov(byte_ptr(r10), 0i32)); // null terminator

                        emit!(asm.set_label(&mut lbl_done));
                    }
                    // Fixed-precision float conversion, emitted inline without libc.
                    t @ 20..=29 => {
                        let prec = t - 20;
                        emit!(asm.mov(rax, slot(src)));
                        if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                            emit!(asm.mov(r11, slot(instr.ops[3])));
                        } else {
                            lea_rip!(r11, buf_sym.clone());
                        }
                        emit_float_to_string(asm, prec, false).map_err(err)?;
                    }
                    _ => {
                        emit!(asm.mov(rax, slot(src)));
                        if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                            emit!(asm.mov(r11, slot(instr.ops[3])));
                        } else {
                            lea_rip!(r11, buf_sym.clone());
                        }
                        emit_integer_to_string(
                            asm,
                            10,
                            false,
                            instr.flags & crate::bytecode::instruction::UNSIGNED_FLAG == 0,
                        )
                        .map_err(err)?;
                    }
                }
                if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                    emit!(asm.mov(rax, slot(instr.ops[3])));
                } else {
                    lea_rip!(rax, buf_sym);
                }
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::StrAsStr) => {
                let (dst, src, _) = instr.rrr();
                emit!(asm.mov(rax, slot(src)));
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::MemFence) => {
                emit!(asm.mfence());
            }

            // Locked x86-64 read-modify-write instructions are sequentially
            // consistent; `target` must be 8-byte aligned.
            Some(Opcode::AtomicAdd) => {
                let (dst, target, delta) = instr.rrr();
                emit!(asm.mov(rcx, slot(target)));
                emit!(asm.mov(rax, slot(delta)));
                emit!(asm.lock().xadd(qword_ptr(rcx), rax));
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::AtomicCas) => {
                let (observed, target, desired) = instr.rrr();
                emit!(asm.mov(rcx, slot(target)));
                emit!(asm.mov(rdx, slot(desired)));
                emit!(asm.mov(rax, slot(observed)));
                emit!(asm.lock().cmpxchg(qword_ptr(rcx), rdx));
                emit!(asm.mov(slot(observed), rax));
            }

            Some(Opcode::FieldLoad) => {
                let (dst, obj, byte_off) = instr.field();
                emit!(asm.mov(rax, slot(obj)));
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0
                    && instr.mem_width() == MemWidth::Dword
                {
                    emit!(asm.movss(xmm0, dword_ptr(rax + byte_off as i64)));
                    emit!(asm.cvtss2sd(xmm0, xmm0));
                    emit!(asm.movsd_2(slot(dst), xmm0));
                    return Ok(());
                }
                match instr.mem_width() {
                    MemWidth::Byte if instr.mem_signed() => {
                        emit!(asm.movsx(rcx, byte_ptr(rax + byte_off as i64)))
                    }
                    MemWidth::Byte => emit!(asm.movzx(rcx, byte_ptr(rax + byte_off as i64))),
                    MemWidth::Word if instr.mem_signed() => {
                        emit!(asm.movsx(rcx, word_ptr(rax + byte_off as i64)))
                    }
                    MemWidth::Word => emit!(asm.movzx(rcx, word_ptr(rax + byte_off as i64))),
                    MemWidth::Dword if instr.mem_signed() => {
                        emit!(asm.movsxd(rcx, dword_ptr(rax + byte_off as i64)))
                    }
                    MemWidth::Dword => emit!(asm.mov(ecx, dword_ptr(rax + byte_off as i64))),
                    MemWidth::Qword => emit!(asm.mov(rcx, qword_ptr(rax + byte_off as i64))),
                }
                emit!(asm.mov(slot(dst), rcx));
            }

            Some(Opcode::FieldStore) => {
                let (val, obj, byte_off) = instr.field();
                emit!(asm.mov(rax, slot(obj)));
                if instr.flags & crate::bytecode::instruction::FLOAT_FLAG != 0
                    && instr.mem_width() == MemWidth::Dword
                {
                    emit!(asm.movq(xmm0, slot(val)));
                    emit!(asm.cvtsd2ss(xmm0, xmm0));
                    emit!(asm.movss(dword_ptr(rax + byte_off as i64), xmm0));
                    return Ok(());
                }
                emit!(asm.mov(rcx, slot(val)));
                match instr.mem_width() {
                    MemWidth::Byte => emit!(asm.mov(byte_ptr(rax + byte_off as i64), cl)),
                    MemWidth::Word => emit!(asm.mov(word_ptr(rax + byte_off as i64), cx)),
                    MemWidth::Dword => emit!(asm.mov(dword_ptr(rax + byte_off as i64), ecx)),
                    MemWidth::Qword => emit!(asm.mov(qword_ptr(rax + byte_off as i64), rcx)),
                }
            }

            Some(Opcode::New) => {
                let (dst, size_bytes) = instr.ri16();
                // calloc(1, size_bytes) — zero-initializes the allocation
                if is_win64 {
                    call_ext!("GetProcessHeap".into(), RelocKind::Plt32);
                    emit!(asm.mov(rcx, rax));
                    emit!(asm.mov(edx, 8i32));
                    emit!(asm.mov(r8, size_bytes as i64));
                    call_ext!("HeapAlloc".into(), RelocKind::Plt32);
                } else {
                    emit!(asm.mov(rdi, 1i64));
                    emit!(asm.mov(rsi, size_bytes as i64));
                    call_ext!("calloc".into(), RelocKind::Plt32);
                }
                let mut allocated = asm.create_label();
                emit!(asm.test(rax, rax));
                emit!(asm.jnz(allocated));
                emit!(asm.ud2()); // no write through a failed source-object allocation
                emit!(asm.set_label(&mut allocated));
                emit!(asm.mov(slot(dst), rax));
            }

            Some(Opcode::VtblLoad) => {
                // Load fn ptr from vtable. Operand is the vtable ptr itself (not the fat ptr).
                // vtable[slot * 8] = fn ptr.
                let (dst, vtbl_ptr, method_slot) = instr.rrr();
                emit!(asm.mov(rax, slot(vtbl_ptr)));
                emit!(asm.mov(rax, qword_ptr(rax + (method_slot as i64) * 8)));
                emit!(asm.mov(slot(dst), rax));
            }

            _ => {
                return Err(BackendError(format!(
                    "encoder does not implement opcode {:?}",
                    Opcode::from_u8(instr.opcode)
                )));
            }
        }

        Ok(())
    }
}

fn resolve_x86_64_syscall(name: &str) -> Option<u64> {
    Some(match name {
        // File I/O
        "read" => 0,
        "write" => 1,
        "open" => 2,
        "close" => 3,
        "stat" => 4,
        "fstat" => 5,
        "lstat" => 6,
        "poll" => 7,
        "lseek" => 8,
        "mmap" => 9,
        "mprotect" => 10,
        "munmap" => 11,
        "brk" => 12,
        "rt_sigaction" => 13,
        "rt_sigprocmask" => 14,
        "rt_sigreturn" => 15,
        "ioctl" => 16,
        "pread64" => 17,
        "pwrite64" => 18,
        "readv" => 19,
        "writev" => 20,
        "access" => 21,
        "pipe" => 22,
        "select" => 23,
        "sched_yield" => 24,
        "mremap" => 25,
        "msync" => 26,
        "mincore" => 27,
        "madvise" => 28,
        "shmget" => 29,
        "shmat" => 30,
        "shmctl" => 31,
        "dup" => 32,
        "dup2" => 33,
        "pause" => 34,
        "nanosleep" => 35,
        "getitimer" => 36,
        "alarm" => 37,
        "setitimer" => 38,
        "getpid" => 39,
        "sendfile" => 40,
        "socket" => 41,
        "connect" => 42,
        "accept" => 43,
        "sendto" => 44,
        "recvfrom" => 45,
        "sendmsg" => 46,
        "recvmsg" => 47,
        "shutdown" => 48,
        "bind" => 49,
        "listen" => 50,
        "getsockname" => 51,
        "getpeername" => 52,
        "socketpair" => 53,
        "setsockopt" => 54,
        "getsockopt" => 55,
        "clone" => 56,
        "fork" => 57,
        "vfork" => 58,
        "execve" => 59,
        "exit" => 60,
        "wait4" => 61,
        "kill" => 62,
        "uname" => 63,
        "semget" => 64,
        "semop" => 65,
        "semctl" => 66,
        "shmdt" => 67,
        "msgget" => 68,
        "msgsnd" => 69,
        "msgrcv" => 70,
        "msgctl" => 71,
        "fcntl" => 72,
        "flock" => 73,
        "fsync" => 74,
        "fdatasync" => 75,
        "truncate" => 76,
        "ftruncate" => 77,
        "getdents" => 78,
        "getcwd" => 79,
        "chdir" => 80,
        "fchdir" => 81,
        "rename" => 82,
        "mkdir" => 83,
        "rmdir" => 84,
        "creat" => 85,
        "link" => 86,
        "unlink" => 87,
        "symlink" => 88,
        "readlink" => 89,
        "chmod" => 90,
        "fchmod" => 91,
        "chown" => 92,
        "fchown" => 93,
        "lchown" => 94,
        "umask" => 95,
        "gettimeofday" => 96,
        "getrlimit" => 97,
        "getrusage" => 98,
        "sysinfo" => 99,
        "times" => 100,
        "ptrace" => 101,
        "getuid" => 102,
        "syslog" => 103,
        "getgid" => 104,
        "setuid" => 105,
        "setgid" => 106,
        "geteuid" => 107,
        "getegid" => 108,
        "setpgid" => 109,
        "getppid" => 110,
        "getpgrp" => 111,
        "setsid" => 112,
        "setreuid" => 113,
        "setregid" => 114,
        "getgroups" => 115,
        "setgroups" => 116,
        "setresuid" => 117,
        "getresuid" => 118,
        "setresgid" => 119,
        "getresgid" => 120,
        "getpgid" => 121,
        "setfsuid" => 122,
        "setfsgid" => 123,
        "getsid" => 124,
        "capget" => 125,
        "capset" => 126,
        "rt_sigpending" => 127,
        "rt_sigtimedwait" => 128,
        "rt_sigqueueinfo" => 129,
        "rt_sigsuspend" => 130,
        "sigaltstack" => 131,
        "utime" => 132,
        "mknod" => 133,
        "statfs" => 137,
        "fstatfs" => 138,
        "getpriority" => 140,
        "setpriority" => 141,
        "sched_setparam" => 142,
        "sched_getparam" => 143,
        "sched_setscheduler" => 144,
        "sched_getscheduler" => 145,
        "sched_get_priority_max" => 146,
        "sched_get_priority_min" => 147,
        "sched_rr_get_interval" => 148,
        "mlock" => 149,
        "munlock" => 150,
        "mlockall" => 151,
        "munlockall" => 152,
        "vhangup" => 153,
        "modify_ldt" => 154,
        "pivot_root" => 155,
        "prctl" => 157,
        "arch_prctl" => 158,
        "adjtimex" => 159,
        "setrlimit" => 160,
        "chroot" => 161,
        "sync" => 162,
        "acct" => 163,
        "settimeofday" => 164,
        "mount" => 165,
        "umount2" => 166,
        "swapon" => 167,
        "swapoff" => 168,
        "reboot" => 169,
        "sethostname" => 170,
        "setdomainname" => 171,
        "iopl" => 172,
        "ioperm" => 173,
        "gettid" => 186,
        "readahead" => 187,
        "setxattr" => 188,
        "lsetxattr" => 189,
        "fsetxattr" => 190,
        "getxattr" => 191,
        "lgetxattr" => 192,
        "fgetxattr" => 193,
        "listxattr" => 194,
        "llistxattr" => 195,
        "flistxattr" => 196,
        "removexattr" => 197,
        "lremovexattr" => 198,
        "fremovexattr" => 199,
        "tkill" => 200,
        "time" => 201,
        "futex" => 202,
        "sched_setaffinity" => 203,
        "sched_getaffinity" => 204,
        "io_setup" => 206,
        "io_destroy" => 207,
        "io_getevents" => 208,
        "io_submit" => 209,
        "io_cancel" => 210,
        "epoll_create" => 213,
        "getdents64" => 217,
        "set_tid_address" => 218,
        "fadvise64" => 221,
        "timer_create" => 222,
        "timer_settime" => 223,
        "timer_gettime" => 224,
        "timer_getoverrun" => 225,
        "timer_delete" => 226,
        "clock_settime" => 227,
        "clock_gettime" => 228,
        "clock_getres" => 229,
        "clock_nanosleep" => 230,
        "exit_group" => 231,
        "epoll_wait" => 232,
        "epoll_ctl" => 233,
        "tgkill" => 234,
        "utimes" => 235,
        "mq_open" => 240,
        "mq_unlink" => 241,
        "mq_timedsend" => 242,
        "mq_timedreceive" => 243,
        "mq_notify" => 244,
        "mq_getsetattr" => 245,
        "waitid" => 247,
        "inotify_init" => 253,
        "inotify_add_watch" => 254,
        "inotify_rm_watch" => 255,
        "openat" => 257,
        "mkdirat" => 258,
        "mknodat" => 259,
        "fchownat" => 260,
        "futimesat" => 261,
        "newfstatat" => 262,
        "unlinkat" => 263,
        "renameat" => 264,
        "linkat" => 265,
        "symlinkat" => 266,
        "readlinkat" => 267,
        "fchmodat" => 268,
        "faccessat" => 269,
        "pselect6" => 270,
        "ppoll" => 271,
        "unshare" => 272,
        "splice" => 275,
        "tee" => 276,
        "sync_file_range" => 277,
        "vmsplice" => 278,
        "move_pages" => 279,
        "utimensat" => 280,
        "epoll_pwait" => 281,
        "signalfd" => 282,
        "timerfd_create" => 283,
        "eventfd" => 284,
        "fallocate" => 285,
        "timerfd_settime" => 286,
        "timerfd_gettime" => 287,
        "accept4" => 288,
        "signalfd4" => 289,
        "eventfd2" => 290,
        "epoll_create1" => 291,
        "dup3" => 292,
        "pipe2" => 293,
        "inotify_init1" => 294,
        "preadv" => 295,
        "pwritev" => 296,
        "prlimit64" => 302,
        "fanotify_init" => 303,
        "fanotify_mark" => 304,
        "syncfs" => 306,
        "sendmmsg" => 307,
        "setns" => 308,
        "getcpu" => 309,
        "process_vm_readv" => 310,
        "process_vm_writev" => 311,
        "seccomp" => 317,
        "getrandom" => 318,
        "memfd_create" => 319,
        "bpf" => 321,
        "execveat" => 322,
        "membarrier" => 324,
        "mlock2" => 325,
        "copy_file_range" => 326,
        "preadv2" => 327,
        "pwritev2" => 328,
        "statx" => 332,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::{AbiField, ForeignGlobal};
    use crate::backend::target::{Arch, Os};
    use crate::bytecode::Instruction;
    use crate::bytecode::instruction::{call_c_reg, ri16, rrr};
    use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind, Register};

    fn pair_type() -> AbiType {
        AbiType::Aggregate {
            size: 16,
            align: 8,
            fields: vec![
                AbiField {
                    offset: 0,
                    ty: AbiType::Float64,
                },
                AbiField {
                    offset: 8,
                    ty: AbiType::Float64,
                },
            ],
        }
    }

    fn target(abi: Abi) -> TargetSpec {
        TargetSpec {
            arch: Arch::X86_64,
            os: if abi == Abi::Win64 {
                Os::Windows
            } else {
                Os::Linux
            },
            abi,
            emit_start: false,
            no_crash: true,
            libc: false,
        }
    }

    #[test]
    fn checked_contiguous_element_address_checks_bounds_before_scaling() {
        for (stride, scale) in [(1, Mnemonic::Shl), (2, Mnemonic::Imul)] {
            let mut chunk = Chunk::new("checked_address");
            chunk.reg_count = 4;
            chunk.emit(Instruction::new(
                Opcode::ContiguousElementAddr,
                [0, 1, 2, 3],
                stride,
            ));
            chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

            for abi in [Abi::SysV, Abi::Win64] {
                let (bytes, _) = encode(&chunk, abi);
                let mnemonics = mnemonics(&bytes);
                let cmp = mnemonics
                    .iter()
                    .position(|mnemonic| *mnemonic == Mnemonic::Cmp)
                    .expect("checked address must compare its index and length");
                let in_bounds = mnemonics
                    .iter()
                    .position(|mnemonic| *mnemonic == Mnemonic::Jb)
                    .expect("checked address must branch only for an in-bounds index");
                let trap = mnemonics
                    .iter()
                    .position(|mnemonic| *mnemonic == Mnemonic::Ud2)
                    .expect("checked address must trap out of bounds");
                let scale = mnemonics
                    .iter()
                    .position(|mnemonic| *mnemonic == scale)
                    .expect("checked address must scale the in-bounds index");
                assert!(
                    cmp < in_bounds && in_bounds < trap && trap < scale,
                    "bounds check must precede address scaling: {mnemonics:?}"
                );
            }
        }
    }

    fn encode(chunk: &Chunk, abi: Abi) -> (Vec<u8>, Vec<PendingReloc>) {
        encode_for(chunk, &target(abi))
    }

    /// A Linux executable linked without libc.
    fn encode_executable(chunk: &Chunk) -> (Vec<u8>, Vec<PendingReloc>) {
        let mut target = target(Abi::SysV);
        target.emit_start = true;
        encode_for(chunk, &target)
    }

    /// A Linux executable linked with `-lc`.
    fn encode_libc(chunk: &Chunk) -> (Vec<u8>, Vec<PendingReloc>) {
        let mut target = target(Abi::SysV).linking(&["-lc".to_string()]);
        target.emit_start = true;
        encode_for(chunk, &target)
    }

    fn encode_for(chunk: &Chunk, target: &TargetSpec) -> (Vec<u8>, Vec<PendingReloc>) {
        let fn_table = vec![chunk.name.clone()];
        let str_syms = vec![None; chunk.constants.len()];
        let bss_syms = vec![None; chunk.code.len()];
        FnEncoder {
            chunk,
            fn_table: &fn_table,
            fn_offset: 0,
            str_syms: &str_syms,
            bss_syms: &bss_syms,
            target,
            rax_slot: Default::default(),
            unwinding: false,
        }
        .encode()
        .expect("ABI adapter should encode")
    }

    fn mnemonics(bytes: &[u8]) -> Vec<Mnemonic> {
        let mut decoder = Decoder::new(64, bytes, DecoderOptions::NONE);
        let mut result = Vec::new();
        while decoder.can_decode() {
            result.push(decoder.decode().mnemonic());
        }
        result
    }

    #[test]
    fn multi_slot_array_load_writes_sret_in_register_block_order() {
        let mut chunk = Chunk::with_params("multi_slot_array_load", 3);
        let mut load = rrr(Opcode::ArrayLoad, 0, 1, 2);
        load.flags = 3;
        chunk.emit(load);
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

        let (bytes, _) = encode(&chunk, Abi::SysV);
        let mut decoder = Decoder::new(64, &bytes, DecoderOptions::NONE);
        let mut displacements = Vec::new();
        while decoder.can_decode() {
            let instruction = decoder.decode();
            if instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RDI
                && instruction.op1_register() == Register::RDX
            {
                displacements.push(instruction.memory_displacement64() as i64);
            }
        }

        assert_eq!(displacements, vec![0, -8, -16]);
    }

    #[test]
    fn typed_floating_power_is_self_contained_on_both_native_abis() {
        use crate::bytecode::instruction::{
            FLOAT_FLAG, POW_BASE_FLOAT_FLAG, POW_BASE_UNSIGNED_FLAG, POW_EXP_FLOAT_FLAG,
            POW_EXP_UNSIGNED_FLAG,
        };
        for flags in [
            FLOAT_FLAG | POW_BASE_FLOAT_FLAG,
            FLOAT_FLAG | POW_BASE_FLOAT_FLAG | POW_EXP_UNSIGNED_FLAG,
            FLOAT_FLAG | POW_EXP_FLOAT_FLAG,
            FLOAT_FLAG | POW_BASE_UNSIGNED_FLAG | POW_EXP_FLOAT_FLAG,
            FLOAT_FLAG | POW_BASE_FLOAT_FLAG | POW_EXP_FLOAT_FLAG,
        ] {
            let mut chunk = Chunk::with_params("floating_power", 2);
            let mut power = rrr(Opcode::Pow, 2, 0, 1);
            power.flags = flags;
            chunk.emit(power);
            chunk.emit(rrr(Opcode::Ret, 2, 0, 0));
            for abi in [Abi::SysV, Abi::Win64] {
                let (bytes, relocs) = encode(&chunk, abi);
                assert!(relocs.is_empty(), "power must not depend on libm");
                let decoded = mnemonics(&bytes);
                assert!(!decoded.contains(&Mnemonic::Call));
                if flags & POW_EXP_FLOAT_FLAG != 0 {
                    assert!(decoded.contains(&Mnemonic::Fyl2x));
                    assert!(decoded.contains(&Mnemonic::F2xm1));
                    assert!(decoded.contains(&Mnemonic::Fscale));
                } else {
                    assert!(decoded.contains(&Mnemonic::Mulsd));
                }
            }
        }
    }

    #[test]
    fn floating_remainder_reduces_until_complete_and_balances_x87_stack() {
        for abi in [Abi::SysV, Abi::Win64] {
            let mut chunk = Chunk::with_params("float_remainder", 2);
            chunk.emit(crate::bytecode::instruction::rrr_f(Opcode::Mod, 2, 0, 1));
            chunk.emit(rrr(Opcode::Ret, 2, 0, 0));
            let (bytes, relocations) = encode(&chunk, abi);
            let decoded = mnemonics(&bytes);
            assert!(relocations.is_empty());
            assert_eq!(decoded.iter().filter(|op| **op == Mnemonic::Fld).count(), 2);
            assert_eq!(
                decoded.iter().filter(|op| **op == Mnemonic::Fstp).count(),
                2
            );
            assert!(decoded.contains(&Mnemonic::Fprem));
            assert!(decoded.contains(&Mnemonic::Fnstsw));
            assert!(decoded.contains(&Mnemonic::Jne));
            assert!(!decoded.contains(&Mnemonic::Idiv));
        }
    }

    #[test]
    fn unsigned_integer_flags_select_native_instructions() {
        use crate::bytecode::instruction::UNSIGNED_FLAG;

        for abi in [Abi::SysV, Abi::Win64] {
            let mut unsigned_div = Chunk::with_params("unsigned_div", 2);
            let mut division = rrr(Opcode::Div, 2, 0, 1);
            division.flags |= UNSIGNED_FLAG;
            unsigned_div.emit(division);
            unsigned_div.emit(rrr(Opcode::Ret, 2, 0, 0));
            let (bytes, _) = encode(&unsigned_div, abi);
            let decoded = mnemonics(&bytes);
            assert!(decoded.contains(&Mnemonic::Div));
            assert!(!decoded.contains(&Mnemonic::Idiv));

            let mut signed_div = Chunk::with_params("signed_div", 2);
            signed_div.emit(rrr(Opcode::Div, 2, 0, 1));
            signed_div.emit(rrr(Opcode::Ret, 2, 0, 0));
            let (bytes, _) = encode(&signed_div, abi);
            let decoded = mnemonics(&bytes);
            assert!(decoded.contains(&Mnemonic::Idiv));

            for (opcode, expected) in [
                (Opcode::Jg, Mnemonic::Ja),
                (Opcode::Jge, Mnemonic::Jae),
                (Opcode::Jl, Mnemonic::Jb),
                (Opcode::Jle, Mnemonic::Jbe),
            ] {
                let mut branch = Chunk::with_params("unsigned_branch", 2);
                branch.emit(rrr(Opcode::Cmp, 0, 0, 1));
                let mut jump = ri16(opcode, 0, 3);
                jump.flags |= UNSIGNED_FLAG;
                branch.emit(jump);
                branch.emit(ri16(Opcode::MovI, 2, 0));
                branch.emit(rrr(Opcode::Ret, 2, 0, 0));
                let (bytes, _) = encode(&branch, abi);
                assert!(mnemonics(&bytes).contains(&expected));
            }
        }
    }

    #[test]
    fn safety_trap_encodes_as_ud2_for_supported_abis() {
        for abi in [Abi::SysV, Abi::Win64] {
            let mut chunk = Chunk::new("trap");
            chunk.emit(rrr(Opcode::Trap, 0, 0, 0));
            let (bytes, _) = encode(&chunk, abi);
            assert!(mnemonics(&bytes).contains(&Mnemonic::Ud2));
        }
    }

    #[test]
    fn netbsd_hostname_intrinsic_encodes_with_one_label_per_instruction() {
        // NetBSD os.hostname() uses intrinsic 28. It previously emitted two
        // consecutive labels (done/finish) on the same instruction, which
        // iced-x86 rejects during assembly.
        let mut chunk = Chunk::with_params("netbsd_hostname", 2);
        let mut hostname = ri16(Opcode::Intrinsic, 0, 28);
        hostname.flags = 2;
        chunk.emit(hostname);
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

        let fn_table = vec![chunk.name.clone()];
        let str_syms = vec![None; chunk.constants.len()];
        let bss_syms = vec![None; chunk.code.len()];
        let (bytes, relocs) = FnEncoder {
            chunk: &chunk,
            fn_table: &fn_table,
            fn_offset: 0,
            str_syms: &str_syms,
            bss_syms: &bss_syms,
            target: &TargetSpec::x86_64_netbsd(),
            rax_slot: Default::default(),
            unwinding: false,
        }
        .encode()
        .expect("NetBSD hostname intrinsic must assemble");

        assert!(!bytes.is_empty());
        assert!(relocs.iter().any(|reloc| reloc.symbol == "gethostname"));
    }

    #[test]
    fn freestanding_console_intrinsics_call_image_functions() {
        let encode = |id: u16, args: u8| {
            let mut chunk = Chunk::with_params("freestanding_io", 3);
            let mut call = ri16(Opcode::Intrinsic, 0, id);
            call.flags = args;
            chunk.emit(call);
            chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
            let fn_table = vec![chunk.name.clone()];
            let str_syms = vec![None; chunk.constants.len()];
            let bss_syms = vec![None; chunk.code.len()];
            FnEncoder {
                chunk: &chunk,
                fn_table: &fn_table,
                fn_offset: 0,
                str_syms: &str_syms,
                bss_syms: &bss_syms,
                target: &TargetSpec::x86_64_none(),
                rax_slot: Default::default(),
                unwinding: false,
            }
            .encode()
        };
        for (id, args, symbol) in [(0, 3, "write"), (1, 3, "read"), (2, 1, "exit"), (11, 2, "write")] {
            let (bytes, relocs) = encode(id, args).expect("console intrinsic must encode");
            assert!(relocs.iter().any(|reloc| reloc.symbol == symbol), "{id} calls {symbol}");
            assert!(!bytes.windows(2).any(|pair| pair == [0x0f, 0x05]), "{id} emits no syscall");
        }
        let (bytes, relocs) = encode(69, 0).expect("thread.current must encode");
        assert!(relocs.is_empty() && !bytes.windows(2).any(|pair| pair == [0x0f, 0x05]));
        let error = encode(12, 1).expect_err("sleep needs an operating system");
        assert!(error.0.contains("quazi.sleep_ms"), "{}", error.0);
    }

    #[test]
    fn system_random_intrinsics_encode_for_sysv_and_win64() {
        for id in [35, 36] {
            let mut chunk = Chunk::with_params("system_random", 1);
            let mut random = ri16(Opcode::Intrinsic, 0, id);
            random.flags = 1;
            chunk.emit(random);
            chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

            let (linux_bytes, linux_relocs) = encode(&chunk, Abi::SysV);
            assert!(!linux_bytes.is_empty());
            assert!(linux_relocs.is_empty());

            let (windows_bytes, windows_relocs) = encode(&chunk, Abi::Win64);
            assert!(!windows_bytes.is_empty());
            assert!(windows_relocs
                .iter()
                .any(|reloc| reloc.symbol == "BCryptGenRandom"));
        }
    }

    #[test]
    fn process_handle_intrinsics_encode_for_linux_and_windows() {
        let cases: &[(u16, u8, &[&str])] = &[
            (38, 4, &["WaitForSingleObject", "GetExitCodeProcess", "CloseHandle"]),
            (39, 5, &["WaitForSingleObject", "GetExitCodeProcess", "CloseHandle"]),
            (40, 2, &["TerminateProcess"]),
            (41, 2, &["WaitForSingleObject", "TerminateProcess", "CloseHandle"]),
        ];

        for &(id, params, expected_windows_imports) in cases {
            let mut chunk = Chunk::with_params("process_handle", params as usize);
            let mut intrinsic = ri16(Opcode::Intrinsic, 0, id);
            intrinsic.flags = params;
            chunk.emit(intrinsic);
            chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

            let (linux_bytes, linux_relocs) = encode(&chunk, Abi::SysV);
            assert!(linux_relocs.is_empty(), "process intrinsic {id} must be syscall-only on Linux");
            assert!(mnemonics(&linux_bytes).contains(&Mnemonic::Syscall));

            let (windows_bytes, windows_relocs) = encode(&chunk, Abi::Win64);
            assert!(!windows_bytes.is_empty());
            for expected in expected_windows_imports {
                assert!(
                    windows_relocs.iter().any(|reloc| reloc.symbol == *expected),
                    "process intrinsic {id} must import {expected} on Win64"
                );
            }
        }
    }

    #[test]
    fn sleep_intrinsic_is_libc_free_on_linux_and_calls_sleep_on_windows() {
        let mut chunk = Chunk::with_params("sleep", 1);
        let mut sleep = ri16(Opcode::Intrinsic, 0, 12);
        sleep.flags = 1;
        chunk.emit(sleep);
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

        let (linux_bytes, linux_relocs) = encode(&chunk, Abi::SysV);
        assert!(!linux_bytes.is_empty());
        assert!(linux_relocs.is_empty());
        assert!(mnemonics(&linux_bytes).contains(&Mnemonic::Syscall));

        let (windows_bytes, windows_relocs) = encode(&chunk, Abi::Win64);
        assert!(!windows_bytes.is_empty());
        assert_eq!(
            windows_relocs
                .iter()
                .filter(|reloc| reloc.symbol == "Sleep")
                .count(),
            2,
            "large and final Windows sleep paths must each call Sleep"
        );
        let windows_mnemonics = mnemonics(&windows_bytes);
        assert!(windows_mnemonics.contains(&Mnemonic::Cmp));
        assert!(windows_mnemonics.contains(&Mnemonic::Sub));
        assert!(windows_mnemonics.contains(&Mnemonic::Push));
        assert!(windows_mnemonics.contains(&Mnemonic::Pop));
        let mut decoder = Decoder::new(64, &windows_bytes, DecoderOptions::NONE);
        let mut shadow_space_allocations = 0;
        let mut shadow_space_restorations = 0;
        while decoder.can_decode() {
            let instruction = decoder.decode();
            if instruction.op0_register() != Register::RSP || instruction.immediate64() != 40 {
                continue;
            }
            match instruction.mnemonic() {
                Mnemonic::Sub => shadow_space_allocations += 1,
                Mnemonic::Add => shadow_space_restorations += 1,
                _ => {}
            }
        }
        assert_eq!(shadow_space_allocations, 2);
        assert_eq!(shadow_space_restorations, 2);
    }

    #[test]
    fn power_of_two_hints_lower_to_shifts_without_multiply_or_divide() {
        for (opcode, unsigned) in [
            (Opcode::Mul, false),
            (Opcode::Div, true),
            (Opcode::Div, false),
            (Opcode::Mod, true),
            (Opcode::Mod, false),
        ] {
            let mut chunk = Chunk::with_params("reduced", 2);
            let mut instruction = rrr(opcode, 0, 0, 1);
            instruction.ops[3] = 4; // 2^3
            if unsigned {
                instruction.flags = crate::bytecode::instruction::UNSIGNED_FLAG;
            }
            chunk.emit(instruction);
            chunk.emit(rrr(Opcode::Ret, 0, 0, 0));
            let (bytes, _) = encode(&chunk, Abi::SysV);
            let mnemonics = mnemonics(&bytes);
            for slow in [Mnemonic::Imul, Mnemonic::Idiv, Mnemonic::Div] {
                assert!(!mnemonics.contains(&slow), "{opcode:?}: {mnemonics:?}");
            }
        }
    }

    #[test]
    fn thread_spawn_checks_linux_allocation_and_creation_failures() {
        let mut chunk = Chunk::with_params("thread_spawn", 1);
        let mut spawn = ri16(Opcode::Intrinsic, 0, 18);
        spawn.flags = 1;
        chunk.emit(spawn);
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

        let (_, embedded_relocs) = encode_executable(&chunk);
        assert!(embedded_relocs
            .iter()
            .any(|reloc| reloc.symbol == "__quazi_thread_spawn"));
        assert!(!embedded_relocs
            .iter()
            .any(|reloc| reloc.symbol == "pthread_create"));
        // Objects and libraries may be linked into a libc program.
        let (_, object_relocs) = encode(&chunk, Abi::SysV);
        assert!(object_relocs
            .iter()
            .any(|reloc| reloc.symbol == "pthread_create"));

        let (linux_bytes, linux_relocs) = encode_libc(&chunk);
        let linux_mnemonics = mnemonics(&linux_bytes);
        assert!(linux_relocs.iter().any(|reloc| reloc.symbol == "malloc"));
        assert!(linux_relocs
            .iter()
            .any(|reloc| reloc.symbol == "pthread_create"));
        assert!(linux_relocs.iter().any(|reloc| reloc.symbol == "free"));
        assert!(linux_mnemonics.contains(&Mnemonic::Je));
        assert!(linux_mnemonics.contains(&Mnemonic::Jne));

        let (windows_bytes, windows_relocs) = encode(&chunk, Abi::Win64);
        assert!(!windows_bytes.is_empty());
        assert!(windows_relocs
            .iter()
            .any(|reloc| reloc.symbol == "CreateThread"));
        assert!(!windows_relocs.iter().any(|reloc| reloc.symbol == "free"));
    }

    #[test]
    fn thread_join_guards_zero_before_native_handle_use() {
        use iced_x86::Register;

        let mut chunk = Chunk::with_params("thread_join", 1);
        let mut join = ri16(Opcode::Intrinsic, 0, 19);
        join.flags = 1;
        chunk.emit(join);
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

        let (_, embedded_relocs) = encode_executable(&chunk);
        assert!(embedded_relocs
            .iter()
            .any(|reloc| reloc.symbol == "__quazi_thread_join"));

        let (linux_bytes, linux_relocs) = encode_libc(&chunk);
        let mut decoder = Decoder::new(64, &linux_bytes, DecoderOptions::NONE);
        let mut instructions = Vec::new();
        while decoder.can_decode() {
            instructions.push(decoder.decode());
        }
        let guard = instructions
            .iter()
            .position(|instruction| instruction.mnemonic() == Mnemonic::Je)
            .expect("join must branch around native work for a zero handle");
        let handle_deref = instructions
            .iter()
            .position(|instruction| instruction.memory_base() == Register::RBX)
            .expect("Linux join must load pthread_t through its storage handle");
        assert!(guard < handle_deref);
        assert!(linux_relocs
            .iter()
            .any(|reloc| reloc.symbol == "pthread_join"));
        assert!(linux_relocs.iter().any(|reloc| reloc.symbol == "free"));

        let (windows_bytes, windows_relocs) = encode(&chunk, Abi::Win64);
        assert!(mnemonics(&windows_bytes).contains(&Mnemonic::Je));
        assert!(windows_relocs
            .iter()
            .any(|reloc| reloc.symbol == "WaitForSingleObject"));
        assert!(windows_relocs
            .iter()
            .any(|reloc| reloc.symbol == "CloseHandle"));
    }

    #[test]
    fn foreign_float_and_aggregate_call_encodes_for_sysv_and_win64() {
        let params = vec![
            pair_type(),
            AbiType::Float64,
            AbiType::Float32,
            AbiType::Integer {
                bytes: 4,
                signed: true,
            },
            AbiType::Integer {
                bytes: 8,
                signed: false,
            },
        ];
        let foreign = ForeignSymbol {
            symbol: "native_transform".to_string(),
            signature: AbiSignature {
                params: params.clone(),
                return_type: pair_type(),
                variadic: false,
            },
        };
        let mut chunk = Chunk::with_params("call_native", params.len());
        let constant = chunk.add_constant(ConstPoolEntry::ForeignSymbol(foreign));
        for index in 0..params.len() {
            chunk.emit(rrr(Opcode::CallArg, index as u8, 0, 0));
        }
        chunk.emit(ri16(Opcode::CallExt, params.len() as u8, constant));
        chunk.emit(rrr(Opcode::Ret, params.len() as u8, 0, 0));

        for abi in [Abi::SysV, Abi::Win64] {
            let (bytes, relocs) = encode(&chunk, abi);
            assert!(!bytes.is_empty());
            assert!(relocs
                .iter()
                .any(|reloc| reloc.symbol == "native_transform"));
            assert!(relocs.iter().any(|reloc| reloc.symbol == "malloc"));
        }
    }

    #[test]
    fn c_function_pointer_call_encodes_for_sysv_and_win64() {
        let signature = AbiSignature {
            params: vec![
                AbiType::Integer {
                    bytes: 4,
                    signed: true,
                },
                AbiType::Float64,
            ],
            return_type: AbiType::Float64,
            variadic: false,
        };
        let mut chunk = Chunk::with_params("call_callback", 3);
        let constant = chunk.add_constant(ConstPoolEntry::ForeignSymbol(ForeignSymbol {
            symbol: "<function-pointer>".to_string(),
            signature,
        }));
        chunk.emit(rrr(Opcode::CallArg, 1, 0, 0));
        chunk.emit(rrr(Opcode::CallArg, 2, 0, 0));
        chunk.emit(call_c_reg(3, 0, constant));
        chunk.emit(rrr(Opcode::Ret, 3, 0, 0));

        for abi in [Abi::SysV, Abi::Win64] {
            let (bytes, relocs) = encode(&chunk, abi);
            assert!(!bytes.is_empty());
            assert!(!relocs
                .iter()
                .any(|reloc| reloc.symbol == "<function-pointer>"));
        }
    }

    #[test]
    fn foreign_global_address_encodes_as_data_relocation() {
        let mut chunk = Chunk::new("read_global");
        let constant = chunk.add_constant(ConstPoolEntry::ForeignGlobal(ForeignGlobal {
            symbol: "native_counter".to_string(),
            ty: AbiType::Integer {
                bytes: 4,
                signed: true,
            },
        }));
        chunk.emit(ri16(Opcode::MovConst, 0, constant));
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

        for abi in [Abi::SysV, Abi::Win64] {
            let (bytes, relocs) = encode(&chunk, abi);
            assert!(!bytes.is_empty());
            assert!(relocs.iter().any(|reloc| {
                reloc.symbol == "native_counter" && reloc.kind == RelocKind::Pc32
            }));
        }
    }

    #[test]
    fn exported_float_and_aggregate_adapter_encodes_for_sysv_and_win64() {
        let signature = AbiSignature {
            params: vec![pair_type(), AbiType::Float32, AbiType::Float64],
            return_type: pair_type(),
            variadic: false,
        };
        let mut chunk = Chunk::with_params("export_adapter", signature.params.len());
        chunk.export = Some(ForeignSymbol {
            symbol: "quazi_transform".to_string(),
            signature,
        });
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

        for abi in [Abi::SysV, Abi::Win64] {
            let (bytes, relocs) = encode(&chunk, abi);
            assert!(!bytes.is_empty());
            assert!(relocs.is_empty());
        }
    }
}
