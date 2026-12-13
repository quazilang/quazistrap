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

Status: stage 1 implemented 2026-12-14 (plan C17,
`scripts/check_copy_arrays.py`): arrays of plain `Copy` words are `Copy`.
Stage 1 changes no QZI format: such arrays were already bit-copied in the
internal ABI (`MoveKind::Plain`), and a consumer derives the Copy/Move
classification of a dependency's parameters from their types, so a library
built before treats them the same way. Stage 2 (arrays of `@derive(Copy)`
aggregates, whose elements are storage shells) is pending.
