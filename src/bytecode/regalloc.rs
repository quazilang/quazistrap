// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap, HashSet};

use super::chunk::Chunk;
use super::instruction::Instruction;
use super::opcode::Opcode;

const JUMPS: [Opcode; 11] = [
    Opcode::Jmp,
    Opcode::Je,
    Opcode::Jne,
    Opcode::Jg,
    Opcode::Jge,
    Opcode::Jl,
    Opcode::Jle,
    Opcode::Ja,
    Opcode::Jb,
    Opcode::Jz,
    Opcode::Jnz,
];

pub(crate) fn jump_target(instr: &Instruction) -> Option<usize> {
    JUMPS
        .iter()
        .any(|op| instr.opcode == *op as u8)
        .then(|| u16::from_le_bytes([instr.ops[1], instr.ops[2]]) as usize)
}

/// Removes control flow that does nothing: instructions no path reaches,
/// `jmp` to the next instruction, and jumps to a `jmp` (retargeted to its
/// final destination). Jump targets are renumbered by `strip_nops_fix_jumps`.
pub fn simplify_control_flow(chunk: &mut Chunk) {
    let len = chunk.code.len();
    if len == 0 {
        return;
    }
    // Thread jumps through chains of unconditional jumps (bounded).
    for index in 0..len {
        let Some(mut target) = jump_target(&chunk.code[index]) else {
            continue;
        };
        let mut steps = 0;
        while target < len && chunk.code[target].opcode == Opcode::Jmp as u8 && steps < 8 {
            let next = jump_target(&chunk.code[target]).unwrap_or(target);
            if next == target {
                break;
            }
            target = next;
            steps += 1;
        }
        let [lo, hi] = (target.min(u16::MAX as usize) as u16).to_le_bytes();
        chunk.code[index].ops[1] = lo;
        chunk.code[index].ops[2] = hi;
    }
    // Reachability from the entry.
    let mut reachable = vec![false; len];
    let mut pending = vec![0usize];
    while let Some(index) = pending.pop() {
        if index >= len || reachable[index] {
            continue;
        }
        reachable[index] = true;
        let instr = &chunk.code[index];
        if let Some(target) = jump_target(instr) {
            pending.push(target);
        }
        let falls_through = instr.opcode != Opcode::Jmp as u8
            && instr.opcode != Opcode::Ret as u8
            && instr.opcode != Opcode::Trap as u8;
        if falls_through {
            pending.push(index + 1);
        }
    }
    for index in 0..len {
        if !reachable[index] {
            chunk.code[index] = Instruction::nop();
        }
    }
    // A jump to the next live instruction does nothing.
    for index in 0..len {
        if chunk.code[index].opcode != Opcode::Jmp as u8 {
            continue;
        }
        let target = jump_target(&chunk.code[index]).unwrap_or(usize::MAX);
        let mut next = index + 1;
        while next < len && chunk.code[next].opcode == Opcode::Nop as u8 {
            next += 1;
        }
        if target == next {
            chunk.code[index] = Instruction::nop();
        }
    }
    strip_nops_fix_jumps(chunk);
}

pub fn elim_dead_regs(chunk: &mut Chunk) {
    loop {
        let use_set = compute_use_set(&chunk.code);
        let dead = find_dead_defs(&chunk.code, &use_set);
        if dead.is_empty() {
            break;
        }
        for idx in dead {
            chunk.code[idx] = Instruction::nop();
        }
    }
    strip_nops_fix_jumps(chunk);
    compact_regs(chunk);
}

fn strip_nops_fix_jumps(chunk: &mut Chunk) {
    // Nops are deleted. Build old-index → new-index map.
    // If an instruction is a Nop, jumping to it is equivalent to jumping to
    // the next valid instruction. So we map Nop to the current `new_idx`.
    let mut new_idx = 0usize;
    let mut old_to_new: Vec<usize> = Vec::with_capacity(chunk.code.len());

    for ins in &chunk.code {
        old_to_new.push(new_idx);
        if ins.opcode != Opcode::Nop as u8 {
            new_idx += 1;
        }
    }
    // Also push a mapping for the end of the chunk (length).
    old_to_new.push(new_idx);

    if new_idx == chunk.code.len() {
        return; // No Nops to strip.
    }

    // Fix jump targets before stripping.
    for instr in &mut chunk.code {
        let op = instr.opcode;
        let is_jump = op == Opcode::Jmp as u8
            || op == Opcode::Je as u8
            || op == Opcode::Jne as u8
            || op == Opcode::Jg as u8
            || op == Opcode::Jge as u8
            || op == Opcode::Jl as u8
            || op == Opcode::Jle as u8
            || op == Opcode::Ja as u8
            || op == Opcode::Jb as u8
            || op == Opcode::Jz as u8
            || op == Opcode::Jnz as u8;
        if !is_jump {
            continue;
        }
        let old_target = u16::from_le_bytes([instr.ops[1], instr.ops[2]]) as usize;
        let new_target = old_to_new
            .get(old_target)
            .copied()
            .unwrap_or(old_target)
            .min(u16::MAX as usize) as u16;
        let [lo, hi] = new_target.to_le_bytes();
        instr.ops[1] = lo;
        instr.ops[2] = hi;
    }

    chunk.code.retain(|ins| ins.opcode != Opcode::Nop as u8);
}

fn compute_use_set(code: &[Instruction]) -> HashSet<u8> {
    let mut set = HashSet::new();
    for instr in code {
        for r in instr_uses(instr) {
            set.insert(r);
        }
    }
    // Lea(rdst, rbase, 0) creates a pointer to rbase's stack slot; rbase..rbase+N-1 are
    // accessed via pointer arithmetic without direct register reads.
    // Two patterns emitted by codegen:
    //   Variadic args:    Lea(ptr, base, 0)  followed by  MovI(len, N)  — N = arg count
    //   Static array iter: MovI(len, N)  followed by  Lea(base_addr, ptr, 0) — N = array length
    for i in 0..code.len().saturating_sub(1) {
        if code[i].opcode != Opcode::Lea as u8 {
            continue;
        }
        let offset = i16::from_le_bytes([code[i].ops[2], code[i].ops[3]]);
        if offset != 0 {
            continue;
        }
        let base = code[i].ops[1];
        let n_explicit = code[i].flags as u16;
        let n_after = if n_explicit == 0 && code[i + 1].opcode == Opcode::MovI as u8 {
            u16::from_le_bytes([code[i + 1].ops[1], code[i + 1].ops[2]])
        } else {
            0
        };
        let n_before = if n_explicit == 0 && i > 0 && code[i - 1].opcode == Opcode::MovI as u8 {
            u16::from_le_bytes([code[i - 1].ops[1], code[i - 1].ops[2]])
        } else {
            0
        };
        let n = n_explicit.max(n_after).max(n_before);
        for j in 0..n {
            set.insert(base.wrapping_add(j as u8));
        }
    }
    set
}

fn find_dead_defs(code: &[Instruction], use_set: &HashSet<u8>) -> Vec<usize> {
    let mut dead = Vec::new();
    for (i, instr) in code.iter().enumerate() {
        let Some(op) = Opcode::from_u8(instr.opcode) else {
            continue;
        };
        let Some(dst) = instr_def(instr) else {
            continue;
        };
        if !use_set.contains(&dst) && is_side_effect_free(op) {
            dead.push(i);
        }
    }
    dead
}

fn compact_regs(chunk: &mut Chunk) {
    let mut all_regs: BTreeSet<u8> = BTreeSet::new();
    for instr in &chunk.code {
        for r in instruction_registers(instr) {
            all_regs.insert(r);
        }
    }

    // Preserve calling-convention slots and every explicitly contiguous block.
    // Remapping these before linear scan would irreversibly destroy adjacency.
    // Multi-slot value blocks move as a unit: their numbering then does not
    // depend on where inlining placed them (identical bodies stay identical).
    let pinned = compute_fixed_pins(chunk);
    // Overlapping blocks (codegen reuses released registers) merge into one
    // group that moves as a unit.
    let mut spans: Vec<(u16, u16)> = chunk
        .reserved_blocks
        .iter()
        .filter(|&&(base, count)| !(0..count).any(|offset| pinned.contains(&base.wrapping_add(offset))))
        .map(|&(base, count)| (base as u16, base as u16 + count as u16))
        .collect();
    spans.sort_unstable();
    let mut merged: Vec<(u16, u16)> = Vec::new();
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start < last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut group_of: HashMap<u8, (u8, u8)> = HashMap::new();
    for (start, end) in merged {
        if end > u8::MAX as u16 + 1 {
            continue;
        }
        for register in start..end {
            group_of.insert(register as u8, (start as u8, (end - start) as u8));
        }
    }
    let mut remap: HashMap<u8, u8> = HashMap::new();
    for &register in &pinned {
        remap.insert(register, register);
    }
    let mut next = 0u16;
    for r in all_regs.iter().copied().chain(group_of.keys().copied().collect::<BTreeSet<_>>()) {
        if remap.contains_key(&r) {
            continue;
        }
        let (base, count) = group_of.get(&r).copied().unwrap_or((r, 1));
        // Find `count` consecutive free numbers.
        loop {
            while next <= u8::MAX as u16 && pinned.contains(&(next as u8)) {
                next += 1;
            }
            let fits = (0..count as u16)
                .all(|offset| next + offset <= u8::MAX as u16 && !pinned.contains(&((next + offset) as u8)));
            if fits {
                break;
            }
            next += 1;
            assert!(next <= u8::MAX as u16, "register compaction exhausted the bytecode register space");
        }
        assert!(
            next + count as u16 - 1 <= u8::MAX as u16,
            "register compaction exhausted the bytecode register space"
        );
        for offset in 0..count {
            remap.entry(base.wrapping_add(offset)).or_insert((next + offset as u16) as u8);
        }
        next += count as u16;
    }
    chunk.reserved_blocks = chunk
        .reserved_blocks
        .iter()
        .map(|&(base, count)| (*remap.get(&base).unwrap_or(&base), count))
        .collect();

    for instr in &mut chunk.code {
        super::codegen::remap_instr_regs(instr, |r| *remap.get(&r).unwrap_or(&r));
    }
    chunk.reg_count = remap
        .values()
        .copied()
        .max()
        .map_or(0, |register| register.saturating_add(1));
    chunk.include_reserved_blocks();
}

pub fn linear_scan_alloc(chunk: &mut Chunk) {
    if chunk.code.is_empty() {
        return;
    }

    let pinned = compute_pinned(chunk);
    let intervals = compute_intervals(chunk);

    if intervals.is_empty() {
        return;
    }

    // Sort intervals by start position.
    let mut sorted: Vec<(usize, usize, u8)> =
        intervals.iter().map(|(&r, &(s, e))| (s, e, r)).collect();
    sorted.sort_unstable();

    let mut slot_map: HashMap<u8, u8> = HashMap::new();
    // Min-heap by interval end for active non-pinned intervals.
    let mut active: BinaryHeap<Reverse<(usize, u8)>> = BinaryHeap::new();
    // Min-heap of available slot numbers for reuse (smallest slot first).
    let mut free_slots: BinaryHeap<Reverse<u8>> = BinaryHeap::new();
    let mut next_fresh: u8 = 0;
    let mut max_slot: u8 = 0;

    for (start, end, reg) in sorted {
        // Expire intervals whose end is strictly before this interval's start.
        while let Some(&Reverse((ae, ar))) = active.peek() {
            if ae < start {
                active.pop();
                if let Some(&s) = slot_map.get(&ar) {
                    free_slots.push(Reverse(s));
                }
            } else {
                break;
            }
        }

        if pinned.contains(&reg) {
            slot_map.insert(reg, reg);
            if reg > max_slot {
                max_slot = reg;
            }
        } else {
            // Reuse a free slot (skipping any that coincide with a pinned number) or
            // allocate fresh, skipping pinned slot numbers.
            let slot = loop {
                if let Some(Reverse(s)) = free_slots.pop() {
                    if !pinned.contains(&s) {
                        if s > max_slot {
                            max_slot = s;
                        }
                        break s;
                    }
                } else {
                    while pinned.contains(&next_fresh) {
                        next_fresh = next_fresh.wrapping_add(1);
                    }
                    let s = next_fresh;
                    next_fresh = next_fresh.wrapping_add(1);
                    if s > max_slot {
                        max_slot = s;
                    }
                    break s;
                }
            };
            slot_map.insert(reg, slot);
            active.push(Reverse((end, reg)));
        }
    }

    for instr in &mut chunk.code {
        super::codegen::remap_instr_regs(instr, |r| *slot_map.get(&r).unwrap_or(&r));
    }

    chunk.reg_count = max_slot + 1;
    chunk.include_reserved_blocks();
}

/// Gives the most used registers the lowest free slot numbers. A native
/// slot within 128 bytes of the frame pointer is addressed with a one-byte
/// displacement instead of four, so frequent slots shrink every access.
/// Pinned registers (parameters, contiguous blocks) keep their numbers; the
/// others are permuted among the numbers they already occupy, which cannot
/// create a collision.
pub fn order_slots_by_use(chunk: &mut Chunk) {
    let pinned = compute_pinned(chunk);
    let mut uses: HashMap<u8, usize> = HashMap::new();
    for instr in &chunk.code {
        for register in instruction_registers(instr) {
            if !pinned.contains(&register) {
                *uses.entry(register).or_default() += 1;
            }
        }
    }
    let mut numbers: Vec<u8> = uses.keys().copied().collect();
    numbers.sort_unstable();
    let mut by_use: Vec<(usize, u8)> = uses.iter().map(|(&register, &count)| (count, register)).collect();
    // Most used first; ties keep the lower register first (deterministic).
    by_use.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let remap: HashMap<u8, u8> = by_use
        .into_iter()
        .zip(numbers)
        .map(|((_, register), number)| (register, number))
        .collect();
    for instr in &mut chunk.code {
        super::codegen::remap_instr_regs(instr, |r| *remap.get(&r).unwrap_or(&r));
    }
}

// Registers that must keep their current slot numbers.
// Params obey the calling convention. Consecutive groups and the multi-slot
// return ABI must stay consecutive because the encoder infers adjacent slots by
// arithmetic.
fn compute_pinned(chunk: &Chunk) -> HashSet<u8> {
    let mut pinned = compute_fixed_pins(chunk);
    // Multi-slot values (fixed arrays, fat `str`) are addressed as base + k.
    for &(base, count) in &chunk.reserved_blocks {
        for offset in 0..count {
            pinned.insert(base.wrapping_add(offset));
        }
    }
    pinned
}

/// Registers whose numbers are fixed: parameters and ABI-addressed blocks.
fn compute_fixed_pins(chunk: &Chunk) -> HashSet<u8> {
    let mut pinned = HashSet::new();

    // Params r0..r_{param_count-1} are fixed by the calling convention.
    for p in 0..chunk.param_count as u8 {
        pinned.insert(p);
    }

    // Intrinsic/Syscall with flags>1 access ops[0]..ops[0]+flags-1 consecutively.
    for instr in &chunk.code {
        let op = instr.opcode;
        if (op == Opcode::Intrinsic as u8 || op == Opcode::Syscall as u8) && instr.flags > 1 {
            for i in 0..instr.flags {
                pinned.insert(instr.ops[0].wrapping_add(i));
            }
        }
        if op == Opcode::ArrayStore as u8 && instr.flags > 1 {
            for i in 0..instr.flags {
                pinned.insert(instr.ops[0].wrapping_add(i));
            }
        }
        if op == Opcode::Ret as u8 && instr.flags > 1 {
            // Multi-slot returns use r0 as the hidden sret pointer and write
            // the value block from the fixed ABI registers r1..rN.
            for i in 0..=instr.flags {
                pinned.insert(i);
            }
        }
    }

    // Lea(dst, base, 0) adjacent to MovI(_, N): base..base+N-1 must stay consecutive
    // because Lea creates a pointer into that contiguous stack region.
    for i in 0..chunk.code.len() {
        let instr = &chunk.code[i];
        if instr.opcode != Opcode::Lea as u8 {
            continue;
        }
        let offset = i16::from_le_bytes([instr.ops[2], instr.ops[3]]);
        if offset != 0 {
            continue;
        }
        let base = instr.ops[1];
        let n_explicit = instr.flags as u16;
        let n_after = if n_explicit == 0
            && i + 1 < chunk.code.len()
            && chunk.code[i + 1].opcode == Opcode::MovI as u8
        {
            u16::from_le_bytes([chunk.code[i + 1].ops[1], chunk.code[i + 1].ops[2]])
        } else {
            0
        };
        let n_before = if n_explicit == 0 && i > 0 && chunk.code[i - 1].opcode == Opcode::MovI as u8
        {
            u16::from_le_bytes([chunk.code[i - 1].ops[1], chunk.code[i - 1].ops[2]])
        } else {
            0
        };
        let n = n_explicit.max(n_after).max(n_before);
        for j in 0..n {
            pinned.insert(base.wrapping_add(j as u8));
        }
    }

    pinned
}

fn compute_intervals(chunk: &Chunk) -> HashMap<u8, (usize, usize)> {
    let mut intervals: HashMap<u8, (usize, usize)> = HashMap::new();

    // Params are live from the function entry.
    for p in 0..chunk.param_count as u8 {
        intervals.insert(p, (0, 0));
    }

    for (i, instr) in chunk.code.iter().enumerate() {
        if let Some(dst) = instr_def(instr) {
            let e = intervals.entry(dst).or_insert((i, i));
            if i < e.0 {
                e.0 = i;
            }
            if i > e.1 {
                e.1 = i;
            }
        }
        for r in instr_uses(instr) {
            let e = intervals.entry(r).or_insert((i, i));
            if i < e.0 {
                e.0 = i;
            }
            if i > e.1 {
                e.1 = i;
            }
        }
        if instr.opcode() == Some(Opcode::Lea) && instr.flags != 0 {
            let base = instr.ops[1];
            for register in (0..instr.flags).filter_map(|offset| base.checked_add(offset)) {
                let interval = intervals.entry(register).or_insert((i, i));
                interval.1 = interval.1.max(i);
            }
        }
    }

    // Extend intervals across loop back-edges.
    // A backward jump at position `j` targeting `t < j` forms a loop body [t, j].
    // Variables defined before the loop (start < t) but with a use inside it (end >= t)
    // must remain live until the back-edge — otherwise linear scan recycles their slot
    // during the loop body and corrupts values on the second iteration.
    for j in 0..chunk.code.len() {
        let instr = &chunk.code[j];
        let is_jump = matches!(
            Opcode::from_u8(instr.opcode),
            Some(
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
            )
        );
        if !is_jump {
            continue;
        }
        let target = u16::from_le_bytes([instr.ops[1], instr.ops[2]]) as usize;
        if target >= j {
            continue; // forward jump — not a back-edge
        }
        for interval in intervals.values_mut() {
            if interval.0 < target && interval.1 >= target && interval.1 < j {
                interval.1 = j;
            }
        }
    }

    intervals
}

// ── Per-instruction def / use ─────────────────────────────────────────────────

pub(crate) fn instr_def(instr: &Instruction) -> Option<u8> {
    let Some(op) = Opcode::from_u8(instr.opcode) else {
        return None;
    };
    match op {
        Opcode::Nop
        | Opcode::Ret
        | Opcode::MemFence
        | Opcode::Trap
        | Opcode::Jmp
        | Opcode::Je
        | Opcode::Jne
        | Opcode::Jg
        | Opcode::Jge
        | Opcode::Jl
        | Opcode::Jle
        | Opcode::Ja
        | Opcode::Jb
        | Opcode::Jz    // ops[0] is condition SOURCE
        | Opcode::Jnz
        | Opcode::Cmp
        | Opcode::CallArg
        | Opcode::Drop
        | Opcode::Store
        | Opcode::FieldStore
        | Opcode::ArrayStore => None,
        // Multi-slot ArrayLoad writes through ops[0], which is a hidden sret
        // pointer rather than a destination register.
        Opcode::ArrayLoad if instr.flags > 1 => None,
        _ => Some(instr.ops[0]),
    }
}

pub(crate) fn instr_uses(instr: &Instruction) -> Vec<u8> {
    let Some(op) = Opcode::from_u8(instr.opcode) else {
        return vec![];
    };
    match op {
        // A multi-slot return writes r1..rN through the hidden sret pointer
        // in ops[0]. The regular form returns only ops[0] in the native result
        // register.
        Opcode::Ret if instr.flags > 1 => (0..=instr.flags).collect(),
        Opcode::Ret => vec![instr.ops[0]],

        Opcode::Nop
        | Opcode::MemFence
        | Opcode::Trap
        | Opcode::Jmp
        | Opcode::Je
        | Opcode::Jne
        | Opcode::Jg
        | Opcode::Jge
        | Opcode::Jl
        | Opcode::Jle
        | Opcode::Ja
        | Opcode::Jb
        // RI16: dst + immediate, no source regs.
        | Opcode::MovI
        | Opcode::MovConst
        | Opcode::New
        | Opcode::NewObj
        | Opcode::CallIdx => vec![],

        // After inlining, these use consecutive arg registers ops[0]..ops[0]+flags-1.
        Opcode::Intrinsic | Opcode::Syscall | Opcode::CallExt => {
            (0..instr.flags as usize).map(|i| instr.ops[0].wrapping_add(i as u8)).collect()
        }

        // Jz/Jnz always test the register in ops[0]; the backend compares
        // slot(ops[0]) with zero, so r0 is a real condition register too.
        Opcode::Jz | Opcode::Jnz => vec![instr.ops[0]],

        // Single source: ops[0] is the register.
        Opcode::CallArg | Opcode::Drop => vec![instr.ops[0]],

        // Single source: ops[0]=dst, ops[1]=src.
        Opcode::Mov
        | Opcode::Move
        | Opcode::Dup
        | Opcode::Neg
        | Opcode::Not
        | Opcode::Inc
        | Opcode::Dec
        | Opcode::IntAbs
        | Opcode::FloatAbs
        | Opcode::FloatSqrt
        | Opcode::FloatFloor
        | Opcode::FloatCeil
        | Opcode::FloatRound
        | Opcode::StrLen
        | Opcode::StrToInt
        | Opcode::StrToFloat
        | Opcode::StrAsStr
        | Opcode::VtblLoad   // ops[2]=slot (not reg)
        | Opcode::FieldLoad  // ops[2]=byte offset (not reg)
        | Opcode::Load       // ops[0]=dst, ops[1]=base
        | Opcode::Lea        // ops[0]=dst, ops[1]=base
        | Opcode::CallReg    // ops[0]=dst, ops[1]=fn_ptr
        | Opcode::CallCReg   // ops[0]=dst, ops[1]=C fn ptr, ops[2..3]=signature
        | Opcode::Spawn      // ops[0]=dst, ops[1]=fn_ptr
        => vec![instr.ops[1]],

        // PrimToStr: ops[2] is a type tag; a caller buffer adds ops[3].
        Opcode::PrimToStr => {
            if instr.flags & crate::bytecode::instruction::PRIM_TO_STR_BUFFER_FLAG != 0 {
                vec![instr.ops[1], instr.ops[3]]
            } else {
                vec![instr.ops[1]]
            }
        }

        // Store: ops[0]=val, ops[1]=base.
        Opcode::Store => vec![instr.ops[0], instr.ops[1]],

        // FieldStore: ops[0]=val, ops[1]=obj, ops[2]=byte_offset.
        Opcode::FieldStore => vec![instr.ops[0], instr.ops[1]],

        // Cmp: reads ops[1] and ops[2].
        Opcode::Cmp => vec![instr.ops[1], instr.ops[2]],

        // ArrayStore: ops[0]=val, ops[1]=base, ops[2]=idx — all sources.
        // The multi-slot form reads a contiguous value block from ops[0].
        Opcode::ArrayStore if instr.flags > 1 => {
            let mut uses: Vec<_> = (0..instr.flags)
                .map(|offset| instr.ops[0].wrapping_add(offset))
                .collect();
            uses.extend([instr.ops[1], instr.ops[2]]);
            uses
        }
        Opcode::ArrayStore => vec![instr.ops[0], instr.ops[1], instr.ops[2]],

        // A single-slot ArrayLoad defines ops[0]. The multi-slot form writes
        // through its ops[0] sret pointer, so all three operands are sources.
        Opcode::ArrayLoad if instr.flags > 1 => {
            vec![instr.ops[0], instr.ops[1], instr.ops[2]]
        }
        Opcode::ArrayLoad => vec![instr.ops[1], instr.ops[2]],

        // A checked dense element address reads the storage base, requested
        // index, and initialized length. Its destination is the computed
        // element address; the stride lives in `flags`, not a register.
        Opcode::ContiguousElementAddr => vec![instr.ops[1], instr.ops[2], instr.ops[3]],

        // Two-source RRR: ops[0]=dst, ops[1]=src1, ops[2]=src2.
        Opcode::Add
        | Opcode::Sub
        | Opcode::Mul
        | Opcode::Div
        | Opcode::Mod
        | Opcode::Pow
        | Opcode::And
        | Opcode::Or
        | Opcode::Xor
        | Opcode::Shl
        | Opcode::Shr
        | Opcode::Sar
        | Opcode::StrConcat
        | Opcode::AtomicAdd
        | Opcode::IntMin
        | Opcode::IntMax
        | Opcode::FloatMin
        | Opcode::FloatMax => vec![instr.ops[1], instr.ops[2]],
        // ops[0] holds the expected value on entry and the observed value on
        // exit, so it is both used and defined.
        Opcode::AtomicCas => vec![instr.ops[0], instr.ops[1], instr.ops[2]],
    }
}

/// Registers explicitly addressed by an instruction. QZI validation and the
/// native frame layout share this with regalloc so their opcode knowledge
/// cannot drift apart.
pub(crate) fn instruction_registers(instr: &Instruction) -> Vec<u8> {
    let mut registers = instr_uses(instr);
    if let Some(register) = instr_def(instr) {
        registers.push(register);
    }
    if instr.opcode() == Some(Opcode::Lea) && instr.flags != 0 {
        let base = instr.ops[1];
        registers.extend((0..instr.flags).filter_map(|offset| base.checked_add(offset)));
    }
    registers.sort_unstable();
    registers.dedup();
    registers
}

fn is_side_effect_free(op: Opcode) -> bool {
    matches!(
        op,
        Opcode::Mov
            | Opcode::MovI
            | Opcode::MovConst
            | Opcode::Add
            | Opcode::Sub
            | Opcode::Mul
            | Opcode::Div
            | Opcode::Mod
            | Opcode::Pow
            | Opcode::Neg
            | Opcode::Not
            | Opcode::Inc
            | Opcode::Dec
            | Opcode::And
            | Opcode::Or
            | Opcode::Xor
            | Opcode::Shl
            | Opcode::Shr
            | Opcode::Sar
            | Opcode::Load
            | Opcode::Lea
            | Opcode::Move
            | Opcode::Dup
            | Opcode::New
            | Opcode::NewObj
            | Opcode::FieldLoad
            | Opcode::VtblLoad
            | Opcode::ArrayLoad
            | Opcode::StrLen
            | Opcode::StrConcat
            | Opcode::StrToInt
            | Opcode::StrToFloat
            | Opcode::PrimToStr
            | Opcode::StrAsStr
            | Opcode::IntAbs
            | Opcode::IntMin
            | Opcode::IntMax
            | Opcode::FloatAbs
            | Opcode::FloatSqrt
            | Opcode::FloatFloor
            | Opcode::FloatCeil
            | Opcode::FloatRound
            | Opcode::FloatMin
            | Opcode::FloatMax
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::instruction::{mem_lea_block, mem_load, ri16, rrr};

    #[test]
    fn a_condition_in_r0_keeps_its_definition_and_slot() {
        // r0 = 1; r1 = 7 (unrelated); if r0 == 0 skip; ret r1.
        let mut chunk = Chunk::new("condition_r0");
        chunk.reg_count = 2;
        chunk.emit(ri16(Opcode::MovI, 0, 1));
        chunk.emit(ri16(Opcode::MovI, 1, 7));
        chunk.emit(ri16(Opcode::Jz, 0, 4));
        chunk.emit(ri16(Opcode::MovI, 1, 9));
        chunk.emit(rrr(Opcode::Ret, 1, 0, 0));
        assert_eq!(instr_uses(&chunk.code[2]), [0]);
        elim_dead_regs(&mut chunk);
        linear_scan_alloc(&mut chunk);
        let condition_def = chunk
            .code
            .iter()
            .find(|instruction| instruction.opcode() == Some(Opcode::MovI) && instruction.ri16().1 == 1)
            .expect("the condition definition must survive dead-register elimination");
        let jump = chunk
            .code
            .iter()
            .find(|instruction| instruction.opcode() == Some(Opcode::Jz))
            .expect("jump");
        assert_eq!(condition_def.ops[0], jump.ops[0], "the jump must test the condition's slot");
    }

    #[test]
    fn frequently_used_registers_get_the_lowest_slots() {
        // r0 is a parameter (pinned); r1 is used once, r2 four times.
        let mut chunk = Chunk::with_params("hot", 1);
        chunk.reg_count = 3;
        chunk.emit(ri16(Opcode::MovI, 1, 5));
        chunk.emit(ri16(Opcode::MovI, 2, 7));
        chunk.emit(rrr(Opcode::Add, 2, 2, 0));
        chunk.emit(rrr(Opcode::Add, 2, 2, 1));
        chunk.emit(rrr(Opcode::Ret, 2, 0, 0));
        order_slots_by_use(&mut chunk);
        assert_eq!(chunk.code[1].ri16().0, 1, "the hot register takes the lowest free slot");
        assert_eq!(chunk.code[0].ri16().0, 2);
        assert_eq!(chunk.code[2].rrr(), (1, 1, 0), "the parameter keeps slot 0");
        assert_eq!(chunk.code[3].rrr(), (1, 1, 2));
    }

    #[test]
    fn atomic_cas_reads_and_writes_its_expected_register() {
        let cas = rrr(Opcode::AtomicCas, 1, 0, 2);
        assert_eq!(instr_uses(&cas), [1, 0, 2]);
        assert_eq!(instr_def(&cas), Some(1));
        let add = rrr(Opcode::AtomicAdd, 3, 0, 1);
        assert_eq!(instr_uses(&add), [0, 1]);
        assert_eq!(instr_def(&add), Some(3));
    }

    #[test]
    fn scalar_address_taken_slot_is_never_reused() {
        let mut chunk = Chunk::new("address_taken");
        chunk.reg_count = 5;
        chunk.emit(ri16(Opcode::MovI, 0, 7));
        chunk.emit(mem_lea_block(0, 1, 0, 1));
        chunk.emit(ri16(Opcode::MovI, 2, 11));
        chunk.emit(rrr(Opcode::Add, 3, 2, 2));
        chunk.emit(mem_load(1, 4, 0));
        chunk.emit(rrr(Opcode::Ret, 4, 0, 0));

        linear_scan_alloc(&mut chunk);

        let address = chunk
            .code
            .iter()
            .find(|instruction| instruction.opcode() == Some(Opcode::Lea))
            .expect("Lea must remain");
        let pointee_slot = address.ops[1];
        let later_value_slot = chunk.code[2].ops[0];
        assert_ne!(
            later_value_slot, pointee_slot,
            "a later value reused the address-taken stack slot"
        );
    }

    #[test]
    fn compaction_fills_holes_below_a_high_pinned_slot_without_aliasing() {
        let mut chunk = Chunk::new("high_address_taken");
        chunk.reg_count = 202;
        for register in 0..=200 {
            chunk.emit(ri16(Opcode::MovI, register, register as u16));
        }
        chunk.emit(mem_lea_block(200, 201, 0, 1));

        compact_regs(&mut chunk);

        let mapped: HashSet<u8> = chunk.code[..=200]
            .iter()
            .map(|instruction| instruction.ops[0])
            .collect();
        assert_eq!(mapped.len(), 201, "distinct registers must not alias");
        assert_eq!(chunk.code[200].ops[0], 200, "pinned slot must stay fixed");
        assert_eq!(chunk.code[201].ops[0], 201, "next free slot is preserved");
        assert_eq!(chunk.reg_count, 202);
    }

    #[test]
    fn multi_slot_array_load_is_not_eliminated_as_a_dead_register_definition() {
        let mut chunk = Chunk::with_params("array_load_sret", 4);
        chunk.emit(mem_lea_block(0, 1, 0, 3));
        let mut load = rrr(Opcode::ArrayLoad, 1, 2, 3);
        load.flags = 3;
        chunk.emit(load);
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

        elim_dead_regs(&mut chunk);

        assert!(
            chunk
                .code
                .iter()
                .any(|instruction| instruction.opcode() == Some(Opcode::ArrayLoad)),
            "a multi-slot ArrayLoad writes through its sret pointer and must survive DCE"
        );
    }

    #[test]
    fn multi_slot_array_store_keeps_every_value_register_live() {
        let mut chunk = Chunk::with_params("array_store_block", 2);
        chunk.emit(ri16(Opcode::MovI, 3, 4));
        chunk.emit(ri16(Opcode::MovI, 4, 5));
        chunk.emit(ri16(Opcode::MovI, 5, 6));
        let mut store = rrr(Opcode::ArrayStore, 3, 0, 1);
        store.flags = 3;
        chunk.emit(store);
        chunk.emit(rrr(Opcode::Ret, 0, 0, 0));

        elim_dead_regs(&mut chunk);

        assert_eq!(
            chunk
                .code
                .iter()
                .filter(|instruction| instruction.opcode() == Some(Opcode::MovI))
                .count(),
            3,
            "a multi-slot ArrayStore must retain every source slot"
        );
    }

    #[test]
    fn checked_contiguous_element_address_remaps_every_register_operand() {
        let mut chunk = Chunk::new("checked_address_remap");
        chunk.reg_count = 8;
        chunk.emit(ri16(Opcode::MovI, 4, 64));
        chunk.emit(ri16(Opcode::MovI, 5, 1));
        chunk.emit(ri16(Opcode::MovI, 6, 2));
        chunk.emit(Instruction::new(
            Opcode::ContiguousElementAddr,
            [7, 4, 5, 6],
            3,
        ));
        chunk.emit(rrr(Opcode::Ret, 7, 0, 0));

        compact_regs(&mut chunk);

        let address = chunk
            .code
            .iter()
            .find(|instruction| instruction.opcode() == Some(Opcode::ContiguousElementAddr))
            .expect("checked address must remain");
        assert_eq!(address.ops, [3, 0, 1, 2]);
        assert_eq!(address.flags, 3);
    }

    #[test]
    fn multi_slot_return_keeps_every_result_register_live() {
        let mut chunk = Chunk::with_params("return_sret", 4);
        chunk.emit(ri16(Opcode::MovI, 1, 4));
        chunk.emit(ri16(Opcode::MovI, 2, 5));
        chunk.emit(ri16(Opcode::MovI, 3, 6));
        let mut ret = rrr(Opcode::Ret, 0, 0, 0);
        ret.flags = 3;
        chunk.emit(ret);

        elim_dead_regs(&mut chunk);

        assert_eq!(
            chunk
                .code
                .iter()
                .filter(|instruction| instruction.opcode() == Some(Opcode::MovI))
                .count(),
            3,
            "a multi-slot return must retain every result register"
        );
    }

    #[test]
    fn multi_slot_return_keeps_result_slots_in_abi_order() {
        let mut chunk = Chunk::with_params("return_sret", 1);
        chunk.emit(ri16(Opcode::MovI, 4, 4));
        chunk.emit(ri16(Opcode::MovI, 5, 5));
        chunk.emit(ri16(Opcode::MovI, 6, 6));
        chunk.emit(rrr(Opcode::Mov, 1, 4, 0));
        chunk.emit(rrr(Opcode::Mov, 2, 5, 0));
        chunk.emit(rrr(Opcode::Mov, 3, 6, 0));
        let mut ret = rrr(Opcode::Ret, 0, 0, 0);
        ret.flags = 3;
        chunk.emit(ret);

        linear_scan_alloc(&mut chunk);

        let result_copies: Vec<_> = chunk
            .code
            .iter()
            .filter(|instr| instr.opcode == Opcode::Mov as u8)
            .map(|instr| (instr.ops[0], instr.ops[1]))
            .collect();
        assert_eq!(result_copies, vec![(1, 4), (2, 5), (3, 6)]);
    }
}
