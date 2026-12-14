# D-045: fixed arrays of `Copy` elements are `Copy`

Decided 2026-12-13 by the maintainer (question В49, answer А).

A fixed array `[T; N]` is `Copy` when `T` is `Copy`: integers, floats,
`bool`, `rune`, `str`, shared references, raw pointers, nested such arrays,
and `@derive(Copy)` structs and enums. Copying an array of `@derive(Copy)`
aggregates copies every element. An array of owning elements stays a move
type.

The Copy/Move classification of parameter and result types is part of QZI
ownership certificates, so the ownership format version changes; older QZI
files keep their recorded classification.

Implementation in stages: arrays of plain `Copy` words first, then arrays of
`@derive(Copy)` structs and enums.

Status: implemented 2026-12-14 (plan C17, `scripts/check_copy_arrays.py`).
Stage 1: arrays of plain `Copy` words. Stage 2: arrays of `@derive(Copy)`
structs and enums (each element, also inside an inline array field or an
enum payload, gets its own storage shell). No QZI format change: arrays of
plain words were already bit-copied (`MoveKind::Plain`) and arrays of
aggregates keep `MoveKind::Owned` like the aggregates themselves (a
consumed argument is a fresh copy the callee owns); the Copy/Move
classification is derived from signature types, so a library built before
behaves the same.
