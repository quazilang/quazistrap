# Cleanup-pad inputs stay live at every call they cover

Date: 2026-12-14 (plan item C36). Kind: soundness fix (D-041, register
allocation).

A cleanup pad reads body registers (drop guards, full-expression slots,
locals) when a call unwinds during an isolated panic. Register allocation
kept those registers live only at the `SetPad` instruction, and
`elim_redundant_pads` removes a `SetPad` that repeats the slot's value, so
later calls under the same pad had dead inputs: their registers were
reused. In `ret wt((x = make(2)), boom(1))` inside a `qo` body, the guard
of `x` and a temporary slot became call-argument registers and the pad
destroyed `x`'s value twice (invalid read and free).

A shared forward dataflow (`reaching_pads`) now gives the pads each body
instruction may see; `elim_redundant_pads` uses it, and each pad's inputs
are live at every instruction where that pad may be in the slot.

Regression: `scripts/check_isolated_cleanup.py --valgrind`
(`pad_inputs_live_across_calls`).
