# Pending array and produced `fn` arguments are destroyed on a panic

Date: 2026-12-14 (plan item C35). Kind: leak fix (D-041).

When a later call operand panicked, these pending arguments leaked:

- a fixed array (`wa(a, boom(1))`) or an array literal
  (`wa([make(3), make(4)], boom(1))`): the full-expression slot that keeps
  a pending owner held one word, while a fixed array is a register block.
  The slot is now a block of the array's width, filled with a block copy;
  cleanup pads already destroy multi-slot owners element by element.
- a `fn` value or trait object produced by a call
  (`wf(mkf(t), boom(1))`): a produced value in an argument position now
  gets a slot too. A produced `fn` value that is not an argument (a callee,
  `mk()()`) keeps its own ownership path.

Regression: `scripts/check_isolated_cleanup.py --valgrind`
(`pending_arrays_and_produced_fns`).
