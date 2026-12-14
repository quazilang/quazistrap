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

A sixth hole was found while fixing the slice false positives: a view of an
owned variadic element (`fn first(...xs: String) str { ret xs[0].as_str(); }`)
was returned although the variadic buffer dies with the call. It is now
rejected; variadic views and references (`...xs: str`) are still returned.
Likewise `b[i]` through a user `impl Index` returning a reference into
`self` left `b` unborrowed; it now keeps `b` borrowed like the equivalent
`b.index(i)` call.

False positives fixed in the same round: slicing a local fixed array of
views and `ret xs[:]` of a `[str]` parameter (they were "a call result
without result-retention facts"); `xs[0].as_str()` of a `[String]`
parameter; a slice copy, an indexed `str` element or a consuming loop
variable of an `Array[str]` keeping the array itself borrowed. Moving a field
out while a different field is borrowed (`const r = &p.b; take(p.a);`) is
now allowed (D-037 per-field loans). The other
false positives (C20f, C20g, C20h, C20i, C20m and `for x : &a` holders)
remain open in the plan.

Regressions: `scripts/check_indirect_borrows.py` (`err_ref_to_*`,
`ok_ref_to_ref_uses`), `scripts/check_aggregate_views.py`
(`err_for_temporary_*`, `err_for_call_result_views`,
`ok_for_temporary_views_released`), `scripts/check_loop_moves.py`
(`iterated_assigned`), `scripts/check_drop_hooks.py` (`SELF_ESCAPE`,
`array_try`); for the slice and element fixes `check_aggregate_views.py`
(`ok_fixed_array_slice_of_static_views`, `ok_slice_parameter_*`,
`ok_array_*`, `ok_consuming_loop_view_elements`, `ok_variadic_view_element`,
`err_variadic_owned_element_view`, `err_slice_parameter_view_scope`,
`err_array_slice_copy_keeps_views`, `err_loop_view_element_owner_mutated`,
`err_index_view_element_owner_dropped`, `err_user_index_*`,
`ok_user_index_reference_released`); `check_partial_moves.py`
(`DISJOINT_LOANS`, `OVERLAPPING_LOANS`).
