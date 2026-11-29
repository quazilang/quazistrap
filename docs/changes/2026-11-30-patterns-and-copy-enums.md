# Constant patterns, borrowed enum payloads and `Copy` enums

Date: 2026-11-30

Audience: Quazi users.

- A `match` pattern naming a module-level constant compares with its value
  (`LIMIT =>`, `limits.MAX =>`, an imported `MIN =>`); a local binding of
  the same name shadows it. Computed constants (D-032) work too.
- A borrowed enum's payloads can be tested against literals and bound when
  they are plain `Copy` values (numbers, `bool`, `str`, references, raw
  pointers); before, only the variant could be inspected.
- `@derive(Copy)` applies to enums whose payloads are all `Copy`: using one
  by value copies its current variant.
- Fixed: compile-time evaluation compared integer patterns as numbers while
  the program compares 64-bit words (a negative constant pattern differed);
  `Enum.Variant` of a `Copy` enum used as a value leaked the constructed
  value (it was copied as if it were a place).

Regressions: `scripts/check_enum_copies.py` (native, QZI, `--valgrind`),
`scripts/check_const_evaluation.py` (constant patterns).
