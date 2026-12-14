# Panics destroy values produced for a pending call in `qo` and closures

Date: 2026-12-14 (plan item C23). Kind: leak fix (D-041).

When a later call operand panicked, the values already produced for the
call were not destroyed in two places:

- The body of a `qo` call (`qo work(make(2), boom(1))`, `qo work(t,
  boom(1))`, a `Copy` aggregate argument): the body ran in the frame
  entered directly from `__qo_run`, which recorded the unwinding bound; that
  frame lies at or above the bound, so the unwinder skipped its cleanup pad.
  The body now runs one frame further down (`__qo_call_body`).
- Any closure body without owned by-value parameters
  (`|| work(make(4), boom(1))`): it had no cleanup pad at all. Every closure
  body now tracks pads.

- A capture the body of a `qo` call only reads (`qo two(t.id, u.id)`):
  a `once` closure has no drop glue, so its body now owns every owned
  capture like a by-value parameter. Before, such captures were never
  destroyed, with or without a panic.
- A moved `fn` or trait-object binding pending as a call argument
  (`wf(f, boom(1))`): full-expression slots now cover it like named types.
  Still leaking on a panic (plan C35): fixed arrays pending as arguments
  (a register block does not fit the one-word slot) and `fn` values
  produced by a call (`wf(mkf(t), boom(1))`), which keep a separate
  ownership path.

Regression: `scripts/check_isolated_cleanup.py --valgrind`
(`qo_pending_operands`, `qo_read_captures_and_fn_operands`).
