# D-038: no known borrow-checker limitations before self-hosting

Decided 2026-12-01 by the maintainer. Extends
[D-037](d014-completion.md): the bootstrap's borrow checker and the D-014
model are not complete while any known limitation remains. Work starts
after the confirmed bugs and the linker are finished.

"No known limitations" is meant literally: every known safe construct the
checker rejects is either supported or tracked as an open item, and every
unsafe program is rejected. It does not promise to accept every
theoretically safe program; a sound static checker is conservative, and a
reported false rejection becomes a new tracked item.

## Required (each with positive and negative regressions, also across
modules and for QZI libraries without sources)

1. Closures capturing references and borrowed views (`str`, slices).
2. Nested references, including `Option[&&T]`.
3. Slices and fixed arrays of references.
4. Function values with borrows in parameters and results
   (`fn(&i32) &i32`).
5. Independent borrows of disjoint fields (no join of two field loans to
   the whole root).
6. Overwriting a holder's field ends the old field's loan.
7. Returning references and views read from struct and enum fields,
   including `ret self.r`.
8. Complete borrow tracking through nested aggregates, generics, closures,
   `dyn` and indirect calls.
9. Correct analysis of moves, partial moves, reinitialization, reborrows,
   branches, loops and destruction.
10. Ownership/effect certificates in QZI extended and verified for all of
    the above.
11. A full audit of the borrow checker: remove unjustified restrictions and
    false conflicts, and fix unsafe programs it wrongly accepts.

## Rules

- No lifetime annotations, user contracts or new syntax: contracts are
  inferred (D-014).
- No `unsafe`, workarounds, weakened checks or artificial restrictions in
  place of a correct implementation; what cannot be proven safe is a
  meaningful compile-time error.
- Analysis time, memory and scaling on large projects are part of the
  requirement.
- The specification, documentation and examples are updated after the
  implementation. The borrow checker is not declared complete while a
  known limitation remains or a stated guarantee is unverified.

## Progress

- Item 5 (2026-12-01): loans record a bit set of first-level fields by
  declaration index (`Analyzer::bc_field_bit`); loans of different fields
  unite their bits instead of covering the whole root, and observations of
  `p.f` pin only `f`. Regressions: `check_aggregate_views.py` (`*_fields_*`).
- Item 6 (2026-12-01): a struct local bound from a literal records which
  field holds which origins (`OwnedVar::field_origins`); `h.f = v` replaces
  that field's origins and releases a root no other field holds
  (`MoveEnv::release_holder`). Unknown attribution (after branch merges,
  method or call stores) keeps the conservative loan. Regressions:
  `check_aggregate_views.py` (`*_holder_*`).
- Item 7 (2026-12-01): `ret self.r`, `ret holder.r`, `ret match e { Has(r)
  => r, .. }` from parameters; locals bound to `h.r` or to an `if`/`match`
  of references (arms' loans extended to the binding; an arm's own pattern
  binding cannot be addressed). QZI callees returning a field reference
  are covered by the certificate. Regressions: `check_aggregate_views.py`
  (`*_return_*`), `check_qzi_borrows.py`.
- Item 3 (2026-12-01): array literals of references/views are holders
  (checked where bound, stored or returned; `&T!` elements reborrow);
  slices (variadic `...xs: &T`) of references; `ret xs[0]` and `refs[0]`
  bindings. Regressions: `check_aggregate_views.py` (`*_array_*`).
- Item 2 (2026-12-01): `&&T`, `Option[&&T]`, `&Option[&T]` and `&&T` fields
  are tracked like references to holders; `ret *rr` / `const p = *rr`;
  prefix `**` parses as two dereferences. Regressions:
  `check_aggregate_views.py` (`*_nested2_*`).
- Item 4 (2026-12-01): `fn` value types with borrowed parameters and
  results (`fn(&i32) &i32`) in locals and parameters; closed target sets use
  their summaries, open ones keep every borrowed argument. Function values
  in struct fields remain rejected by the separate closure-environment
  rule. Regressions: `check_indirect_borrows.py` (`*_fnref_*`).
- Item 1 (2026-12-01): closures capture `&T`, `str` and slices (also
  variadic parameters; multi-slot environment captures); a closure value is
  a holder of what it captured (lifetime, conflicts, return, reassignment).
  Thread boundaries: arguments holding borrows are rejected at `Transfer`
  calls and at every function whose parameter reaches one
  (`param_thread_crossings` fixed point), exported to QZI interfaces as the
  generated `@thread_crossing(slot)` attribute. Also: reassigning a holder
  variable releases loans only the old value held. Regressions:
  `check_indirect_borrows.py` (`*_closure_*`), `check_qzi_borrows.py`
  (`*closure*`, `*fn_value*`), `check_thread_transfer.py`.
