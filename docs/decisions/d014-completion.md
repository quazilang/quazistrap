# D-037: D-014 must be completed before self-hosting

Decided 2026-11-30 by the maintainer.

[D-014](whole-program-ownership.md) (whole-program ownership without lifetime
annotations) is **not complete** until all of the following are implemented
and verified, and the compiler does not move on to self-hosting before that:

1. **Borrowed values inside structs and enums.** References (`&T`, `&T!`),
   `str` and other borrowed views may be fields and payloads. Their regions
   are inferred automatically; there is no lifetime syntax.
2. **Field-level provenance.** The origin and region of each borrow are
   tracked per field, including nested aggregates and generic arguments.
3. **Aggregates moved, assigned and returned.** Borrow analysis stays correct
   when an aggregate holding borrows is moved, assigned, stored, or returned
   from a function (the caller keeps every source borrowed).
4. **Indirect calls.** Effects *and borrows* are analyzed through `dyn`
   dispatch, closures and function values (closed target sets), not only
   effects.
5. **QZI certificates** record all of the above, are machine-checked on
   load, and compose into the consumer's analysis transitively.

Rules:

- No manual lifetime annotations and no new user syntax: every contract is
  inferred by the compiler and propagated through the call graph.
- When safety cannot be proven the program is rejected with a clear
  compile-time error; guarantees are never weakened.
- Every item gets positive and negative regression tests, and the model and
  its guarantees are documented in `docs/internals/` and `docs/language/`.

## Progress

- **Stage 1 (2026-11-30): `str` views in structs, enums, generic structs and
  arrays.** An aggregate holding a view is itself a view value whose origins
  are its fields' origins; binding, moving, returning and storing it are
  checked like a `str` (owner borrowed while the aggregate is used, no escape
  past the owner, interprocedural view-store summaries for callees). A view
  stored into a field or element of a local aggregate borrows its owner for
  the aggregate's life. A value whose type runs a user `free` hook cannot
  hold a local's view: the hook runs after the owner may have changed.
  Regressions: `scripts/check_aggregate_views.py` (28 programs). Granularity
  is still the whole aggregate (item 2), references (`&T`) in fields are
  still rejected, and array literals of views are rejected.
- **Stage 2a (2026-11-30): shared references `&T` in struct fields and enum
  payloads.** `&place` stored in an aggregate borrows the place's root
  owner exactly like a view; the same escape, scope and interprocedural
  store checks apply (`out.r = p` through a parameter is summarized in
  `param_view_stores`; storing a local's reference through a parameter,
  directly, via a reference variable or read back from another holder's
  field, is rejected). A reference read out of a field borrows what its
  holder borrows. A value cannot hold a view of or reference to itself
  (`s.r = &s.a`), also through `s: &S!` or `self`. Writing a field of a
  value aggregate that holds views is no longer mistaken for a write through
  the view. Still rejected: `&T!` fields (they need exclusive loans, stage
  2b), references nested in other types or generic arguments, and
  reference-holding results of uncertified QZI callees. Regressions:
  `scripts/check_aggregate_views.py` (66 programs).
- **Stage 2b (2026-11-30): exclusive references `&T!` in fields and
  payloads.** A holder receiving an exclusive capability (`&x!`, a `&T!`
  variable or another holder's `&T!` field) keeps its root *exclusively*
  borrowed for the holder's life, through bindings, field stores, calls
  that retain arguments and callee store summaries; storing a `&T!`
  variable or field reborrows instead of moving it. Item 1 (borrowed
  values in structs and enums) is complete for plain fields and payloads;
  references nested in other types or generic arguments remain rejected
  and belong to item 2. Regressions: `scripts/check_aggregate_views.py`
  (104 programs).
- **Item 2, part 1 (2026-11-30): references inside other types.**
  `Option[&T]`, `Array[&T]` and generic holders are checked like structs
  with reference fields (b3a7f1e).
- **Item 2, part 2 (2026-11-30): field-level loans.** `&p.a` and `&p.a!`
  borrow only the first field below the root; writes, reads and further
  borrows of other fields do not conflict, also when the reference is kept
  in an aggregate (origins carry the field, `OwnerRoot::field`). Loans of
  different fields of one root join to a whole-root loan; loop back edges
  recheck widened loans. `str` views of a field (`p.name.as_str()`) and
  method receivers on a field borrow only that field. Item 2 is complete;
  precision limits: two fields of one root join to the whole root, and an
  overwritten holder field keeps its old loan.
- **Item 3 (2026-11-30): transfers of holders.** Audited with a matrix of
  5 holder kinds (`str` view, `&T`, `&T!`, `Option[&T]`, enum payload) and
  15 transfers (move, assign, store in a struct or array, pass through and
  return from functions and methods, generic `id`, `if`/`match`, swap,
  inner scope). Fixes: exclusive capabilities in `if`/`match` arms, in
  temporary scrutinees and in consumed receivers; `if`/`match` may produce
  holders; payload bindings that are only borrows borrow what the
  scrutinee borrowed. Regressions: `scripts/check_aggregate_transfers.py`.
- **Item 4 (2026-11-30): indirect calls.** A `fn`-value or `dyn` call with
  a closed set of named targets applies their result retention, parameter
  store and exclusive-capture summaries and ends its temporary loans like a
  direct call. Trait objects are owners and may hold views; `dyn` receiver
  modes come from the trait's declared `self`. Closures cannot take, capture
  or return borrows (rejected), and a closure in the target set or a QZI
  dependency keeps the conservative rules. `is_closed_program` recognizes
  re-exported prelude names, so programs using std are closed.
  Regressions: `scripts/check_indirect_borrows.py`.
- **Item 5 (2026-11-30): QZI certificates.** Ownership schema 3 records
  direct store/return subsets; the bytecode verifier tracks direct and
  loaded provenance and models the chunk's own registers reached through
  `Lea` (sret results, frame copies, frame addresses passed to calls) as one
  frame cell. A QZI callee's verified record yields its result retention,
  stores into parameters that may hold `&T!` and exclusive captures; an
  incomplete record counts its unknown slots everywhere. Stores through a
  holder of exclusive references also land in their referents, which stay
  borrowed (also for source callees). Known precision limit: a scalar read
  through a frame copy of a non-scalar parameter keeps that parameter's
  owner borrowed. Regressions: `scripts/check_qzi_borrows.py`.

**D-037 is complete (2026-11-30).** Exclusive capabilities kept by a callee (`self.r` moved
  into a returned or stored holder) are summarized per parameter slot
  (`param_exclusive_captures`) so callers freeze the argument; a call may
  not pass an exclusive reference together with another use of its root.
  Loops recheck loans carried by any outer view-holding aggregate.
