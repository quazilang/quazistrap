# Borrow-checker audit, round 1: soundness fixes

Date: 2026-12-14 (plan item C20, D-038 item 11). Kind: soundness fixes.

Three independent reviewers probed moves and destruction, loans through
calls, closures, generics and threads, and aggregates and views (about 515
programs). Five accepted programs were unsound; each is now rejected or
compiled correctly:

- **References to reference variables.** `&r` with `r: &T` borrowed only
  `r`'s referent, not `r` itself, so `o = Some(&r)` from an inner scope,
  `w.rr = &r`, `a.push(&r)` and `ret W { rr: &s }` of a parameter `s`
  outlived `r` and read a dead stack slot. `&r` now borrows `r` too. A value
  whose type cannot hold a reference to a reference (`*pp`, `R { r: *pp }`,
  a `&T` call result) keeps only what `r` refers to, so those stay accepted.
- **Temporary iterables holding views.** `for k : [s.as_str(), "b"] {
  s.push_str(..) }` (also `Some(..)` elements, call results and iterator
  literals) did not keep `s` borrowed during the loop. It now does.
- **Assigning the iterated local.** `for r : v { v = Array.new(); }` freed the
  array the loop was reading. The loop now owns an owning `v` until it ends;
  mutating `v` in the body is S10. `Copy` fixed arrays (iterated as a copy)
  and references are unaffected.
- **Whole `self` in a `free` hook.** `sink(self)`, `var s = self;` or a
  closure capturing `self` inside `free` ran the hook again until the stack
  overflowed. It is S10; moving fields out of `self`, and handing `self` to a
  consuming method of its own type (`self.close()`), are still allowed.
- **Array literals with an early exit.** In `[x, chk(f)?]`,
  `[[mk(1)], [chk(f)?]]` and `[E.A(mk(1)), E.A(chk(f)?)]` the elements built
  before the `?` leaked. Elements stay in their full-expression slots until
  the literal is complete, so the early exit destroys them.

The reviewers' false positives (C20f-C20m) remain open in the plan.

Regressions: `scripts/check_indirect_borrows.py` (`err_ref_to_*`,
`ok_ref_to_ref_uses`), `scripts/check_aggregate_views.py`
(`err_for_temporary_*`, `err_for_call_result_views`,
`ok_for_temporary_views_released`), `scripts/check_loop_moves.py`
(`iterated_assigned`), `scripts/check_drop_hooks.py` (`SELF_ESCAPE`,
`array_try`).
