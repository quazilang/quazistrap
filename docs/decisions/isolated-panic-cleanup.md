# D-041: an isolated panic destroys the owners of the frames it abandons

Decided 2026-12-01 (maintainer report: a panic inside a qoroutine or an
isolated thread leaked memory, file descriptors and other resources because
pending destructors never ran). Narrows the "no unwinding" statements of
D-006 and the qoroutine and thread decisions for isolated panics only: a
fatal panic (main thread, raw thread callbacks, qoroutine workers) still
ends the process without destructors.

## Behavior

When a panic ends only a qoroutine or a `thread.spawn` thread, the frames
between the panic and the body's entry are unwound innermost first before
they are abandoned. In each frame the initialized owners (drop locals whose
guard is set and produced expression temporaries) are destroyed exactly as
at a scope exit; moved and already destroyed values are skipped. A panic
raised by a destructor during this cleanup is a panic while panicking and
ends the process.

## Mechanism (table-free landing pads)

- Every native frame of a program that can isolate a panic has a pad slot
  at `[rbp - 8]`, cleared in the prologue of each function that calls.
- Before a call, `SetPad` stores the address of the cleanup pad for the
  owners live at that point (`NO_PAD` clears it); redundant stores on all
  paths are removed (`elim_redundant_pads`).
- Pads are compiled after the body as a tree of prefixes: a node destroys
  one owner (through shared drop glue when the action is not a single
  call) and jumps to its parent's node; a root ends with `PadEnd` (`ret`).
  A node the unwinder enters starts with `PadBegin` (`nop dword
  [rax+0x51]`, the marker the unwinder checks).
- `quazi.panic.unwind(stop)` walks the frame-pointer chain from its caller
  up to `stop` (the stack pointer recorded where the runtime entered the
  body: `__qo_run`, `__qo_isolated_entry`), clears each slot and calls its
  pad with `rbp` set to that frame.
- Register allocation keeps a pad's inputs live at every body instruction
  where that pad may be in the slot (`reaching_pads`; repeated `SetPad`s
  are removed, so the `SetPad` sites alone are not enough: plan C36) and
  gives pad-local registers their own slots (`pad_area`, `pad_inputs`). A pad that finds no free slots is dropped (its calls name
  none; a panic there leaks, as before).
- A program in which no qoroutine starts and no thread is isolated (no
  `__qo_entry` or `__qo_isolate` survives tree shaking) has no pads, no pad
  slot and no `SetPad`: its code is unchanged.

QZI format 20 (new opcodes `SetPad`, `PadBegin`, `PadEnd`; intrinsic 70).
Cost measured on the examples: 0% for programs without qoroutines or
threads (quazifetch), +0.7% to +1.4% of code with them.

Regressions: `scripts/check_isolated_cleanup.py`; parser/codegen tests count
only body code (`body_code`).
