# `!` across the C boundary; `std = true` on x86_64-none; `&T!` reborrows; `qz fmt` options; no `any`

Date: 2026-12-06

Audience: Quazi users ([FFI](../FFI.md), [bare metal](../BARE_METAL.md)).

- `@api` imports and `@export` functions may return `!`
  (`@api("abort") unsafe fn abort() !;`). It crosses as a C `void` function;
  `qz header` declares such exports `QUAZI_NORETURN void ...`.
- x86_64-none projects may set `std = true`: the prelude (`String`, `Array`,
  `Option`, `Result`, formatting, `panic`) compiles for freestanding images.
  The image supplies `malloc`/`free`/`realloc`/`calloc` and `write`/`read`/
  `exit`; Quazi emits no system call there. Intrinsics that need an
  operating system are compile errors on x86_64-none.
- A program linked with QZI dependencies keeps D-041 cleanup pads through
  code generation and drops them after linking when nothing can isolate a
  panic: an isolating `thread.spawn` inside a QZI library now unwinds the
  consumer's frames too (it failed to link with `conflicting QZI definitions
  for symbol panic.panic` before).
- With `std = false`, `str[i]`, `str[a:b]` and `str` methods other than
  `len()` are S04 errors (the prelude defines them). They compiled before
  and read garbage, e.g. a corrupted serial log in a kernel.
- Binding an exclusive reference read from a `&T!` variable or field
  (`const q = p;`, `const p = self.pmm;`) reborrows it instead of moving
  it (D-038 item 9): the source is usable again after the binding's last
  use. Before, `const p = self.pmm` was rejected ("cannot move out of a
  reference") and `const q = p` made `p` unusable for the rest of the
  function. A reborrow stored into an outer holder from an inner block or
  loop body keeps its source frozen after that block (loans now survive a
  scope exit while an outer holder may carry them). Regressions:
  `scripts/check_exclusive_reborrows.py`.
- `qz fmt` options choose what is formatted: indentation width or tabs,
  token spacing, blank-line limit, block breaking and item separation
  (`[fmt]` in `quazi.toml`, or `--indent-width`, `--tabs`, `--no-spacing`,
  `--max-blank-lines`, `--no-break-blocks`, `--no-separate-items`); see
  [formatter](../tooling/formatter.md).
- The reserved `any` keyword is removed: `any` names functions, methods and
  variables (`fn any(...)`, `flags.any()`); as a type it is an unknown
  name (D-010).
