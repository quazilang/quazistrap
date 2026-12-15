# Generic implementations reached through a trait bound: parameter layout

Date: 2026-12-15 (plan item C20ba). Kind: code-generation fix (memory
safety).

A call on a receiver bounded by a trait (`fill[S: Sink[str]](d: &S!, s:
str) { d.put(s); }`) whose concrete type has a generic implementation
(`impl Sink[T] for Slot[T] { fn put(self: &Slot[T]!, v: T) .. }`) compiled
the specialization `Slot.put<str>` without its internal-ABI layout. Code
generation then gave each parameter one slot: a `str` argument lost its
length (reads past the text) and a `[i64; 3]` argument crashed. Calling
the method directly as well hid the defect, because that call recorded
the layout.

The specialization requested for a bounded call now records its layout
like every other specialization. Regression: `scripts/check_trait_bounds.py`
(`str` and `[i64; 3]` through `Sink[X]`).
