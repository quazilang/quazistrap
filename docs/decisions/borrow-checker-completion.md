# D-038: no known borrow-checker limitations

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
  (`MoveEnv::release_holder`). Unknown attribution (method or call
  stores, branches attributing different field paths) keeps the
  conservative loan. Regressions: `check_aggregate_views.py`
  (`*_holder_*`). Extended 2026-12-21 (plan C20cc, C20cd): the
  attribution is keyed by field path (`h.i.s`, nested literals split), a
  local holding nothing borrowed is attributed trivially, branch and
  `break` joins merge equal attributions per path, a field read (`q.a`)
  holds only what that path holds, and a binding copied from it joins
  only those loans.
- Item 7 (2026-12-01): `ret self.r`, `ret holder.r`, `ret match e { Has(r):
  r, .. }` from parameters; locals bound to `h.r` or to an `if`/`match`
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
- Report 12 (2026-12-01): a reference result keeps borrowed only the
  arguments in its callee's result retention (source facts, QZI
  certificates, or the union over closed `fn`-value targets); a closed
  `fn`-value call whose targets are all eligible source functions ends its
  temporary argument loans like a direct call. Compiler-lowered accessors
  (`@contiguous_element_*`) have no source retention facts. Regressions:
  `check_reference_results.py`.
- Review of item 1 (2026-12-01), all fixed: a value that can hold borrows
  (closures included) is unusable once a borrowed owner is gone however the
  borrow reached it (`put(&g!, || *r)`); a variadic slice's buffer belongs
  to the call (`Owner` origin of the slice itself; elements keep the
  caller's origins) and slices are view values, so `ret xs` and closures
  capturing `xs` (or an alias) cannot be returned, while element reads,
  `xs[0].v` and `str` results drop the buffer; thread crossings use
  declaration slots (receiver = slot 0, associated calls), count only
  arguments that can hold borrows (raw pointers are `unsafe`), and a
  `Transfer` bound crosses only parameters mentioning the bounded type
  parameter (never the receiver). Calls through `fn` values and trait
  dispatch (`dyn`, trait-bounded generics, also inside QZI libraries)
  carry no crossing: a function that sends a borrow-capable parameter (or
  a receiver taken by reference) to a thread cannot become a `fn` value,
  and a trait method implementation (or default body) that does so is
  rejected. QZI `@thread_crossing` slots are attached by item span
  (same-named functions in two modules) and read for methods too. A QZI
  callee with a complete certificate ends temporary argument loans like a
  source call (its retained slots stay borrowed). Regressions:
  `check_indirect_borrows.py`, `check_qzi_borrows.py` (`module_crossings`,
  inherent methods, released arguments).
- Item 9 (2026-12-07): moves inside loops are checked along paths (the
  body is checked again from the back-edge state until the moved set is
  stable; `break`, the loop condition and `continue` carry their moves);
  `if`/`else` branches that all reassign a moved owner make it valid; a
  moved field may be assigned again, and code generation clears its
  drop-guard bits so the old value is destroyed once. Inside a statement a
  loan ends after its holders' last use at operands of known order
  (operators, positional call arguments, assignment values), unless an
  earlier operand that is still pending mentions the root. References
  inside aggregate arguments (`take(R { r: &x })`, `get(Some(&x))`) keep
  their owners borrowed through a reference result; the constructor form
  was accepted unsoundly before. Regressions: `check_loop_moves.py`,
  `check_exclusive_reborrows.py`, `check_partial_moves.py`,
  `check_struct_release.py`, unit tests
  `reborrow_loans_end_inside_a_statement_after_the_last_use` and
  `references_inside_aggregate_arguments_borrow_through_the_result`.
- Found 2026-12-07 (items 8/11), done the same day: a `var` reference
  binding may be rebound (`a = &x;`; the referent loan is extended to the
  binding, `break` states join after the loop, a returned reference is
  checked against its referents), and a local reference binding derived
  from parameters may be returned (result retention follows it). Two
  read-only reviews found four holes on the way (return of a rebound
  parameter, `break`-path rebinding, write-through skip on method
  receivers, untracked holders in `for x:` bodies); all fixed with
  regressions in `mod.rs` unit tests.
- Plan item 39 (2026-12-07): a struct field or enum payload may hold a
  closure; structural and payload drops free its environment, and a field
  callee (`(c.f)()`) is no longer treated as a temporary (its environment
  was freed while the struct still held it). Regressions:
  `check_closure_fields.py`.
- Plan item 41 (2026-12-07): generic structs and enums (`Option[fn() T]`,
  `G[fn() T]`) and generic type arguments own closures; their payload and
  field drops free the environment, and borrows captured by such closures
  are tracked like any holder's. Regressions: `check_closure_fields.py`.
- Plan item 42 (2026-12-07): `Array[fn() T]` owns closures; `remove`
  moves one out borrowing what the elements borrow, not the container.
- Calls through a reference to a closure (`(*r)()`) are accepted
  (2026-12-07); the dereferenced callee is retained storage in code
  generation. Copying a closure out of a reference stays S10.
- Fixed arrays of closures are accepted (2026-12-07). Assigning a fixed
  array element (`a[i] = v`) now destroys the element it replaces; it
  leaked before for every owning element type (a `[Tok; 2]` element
  replaced by `a[0] = Tok { .. }` never ran `Tok.free`).
- `*p = value` through `&T!` destroys the replaced value (2026-12-07); it
  leaked before for every owning `T`.
- A `match` statement may rebind references in its arms (2026-12-07).
- Closures in slices (variadic tails) done 2026-12-08 (plan item 49).
- Item 8 (2026-12-09): closures capture aggregates holding borrows,
  fixed arrays, other `fn` values and exclusive references (`&T!`); before,
  these were S10 "until owned and borrowed capture lifetimes are
  implemented" or "not `Transfer`". A closure holding an exclusive
  capability cannot lend (no borrowed result, no parameter or capture that
  can store a borrow), the same restriction as Rust's `FnMut`; without it a
  view from one call dangled after the next (found by probes). Calls
  through `fn` values are no longer opaque boundaries: a Quazi `fn` value
  keeps an argument only in its result or another argument, so exclusive
  argument loans end after the call (`f(&s!); use(s)` was rejected). Also:
  a dependency package's `free` hook is user code (a value of its type
  could hold a freed view). Regressions: `check_indirect_borrows.py`
  (`*capture_*`, `*lending_closure_*`), `check_qzi_borrows.py`
  (`*exclusive_*_lib`, `*holder_capture_lib`), `check_drop_hooks.py`.
  A read-only review found 7 holes, all fixed: a captured `&T!` is now an
  exclusive reborrow of its variable; an operand carrying an exclusive
  capability (closure, `W { r: p }`, `W { r: &a! }`) conflicts with other
  operands of the same call or literal using its root (pre-existing for
  aggregates); a holder's reference field passed as an argument stores
  into its referent (pre-existing); a `fn`-value call stores the value's
  own borrows into exclusive arguments (pre-existing). Regressions:
  `check_indirect_borrows.py` (`err_review_*`, `*carried_*`,
  `*store_through_*`).
- Item 8 (2026-12-09, continued): `fn` owners move on one path (the S10
  was stale), `match`/`if` yield `fn` values (codegen: a temporary callee
  moves its arm's owner), `&fn`/slices/raw pointers of closures in declared
  types borrow; `*r` copies `Copy` values (and fixed arrays of plain `Copy`
  words; whether such arrays are `Copy` themselves is asked as В49). Remaining "not yet" diagnostics are plan item 53.
- Item 8 closed (2026-12-22): a focused re-audit (seven rounds) and two
  fresh independent audits (~175 programs). They found three unsafe
  families, all fixed with regressions in `check_borrow_audit.py`: stores
  through `&r!` into a reference variable's own slot, loop passes that
  did not reach a fixed point, and loans ended before a `break`/`continue`
  edge. The last audit found no hole.
