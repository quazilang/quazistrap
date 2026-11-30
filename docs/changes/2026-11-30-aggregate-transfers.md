# Moving and returning values that hold borrows (D-037 item 3)

Date: 2026-11-30

Audience: Quazi users ([D-037](../decisions/d014-completion.md)).

A value holding borrows (a struct or enum with `str`, `&T` or `&T!` fields,
`Option[&T]`, `Array[&T]`) keeps its sources borrowed wherever it goes:
moved to another binding, assigned over another holder, stored in a struct
or an array, passed through and returned from functions and methods,
selected by `if`/`match`, or swapped through a temporary. Touching a source
while the moved holder is used is an S10 error.

New in this change:

- `if`/`match` expressions may produce such values
  (`const h = if c { H { r: &a } } else { H { r: &b } };`); an exclusive
  reference in any arm keeps its owner exclusively borrowed (before, an
  `&x!` inside an `if` arm was tracked only as a shared loan).
- A match binding whose payload is itself only borrows
  (`match m { Some(v) => v, None => ... }` on `m: Option[H]`) borrows what
  `m` borrowed, not `m`'s storage, so it may outlive `m`.

Regressions: `scripts/check_aggregate_transfers.py` (74 transfers, each with
and without touching the owner).
