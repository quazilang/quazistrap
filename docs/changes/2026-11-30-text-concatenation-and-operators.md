# Owned text concatenation and operator traits (D-035)

Date: 2026-11-30

Audience: Quazi users ([decision](../decisions/concatenation-and-operator-traits.md),
[migration](../migrations/text-concatenation.md)).

- `str + str` returns an owned `String` that is freed automatically (it
  leaked before). `String` takes part in `+` too, and `s += x` appends to a
  `String`.
- Two compile-time constants concatenated stay a constant `str`; a module
  `str` constant may be computed from `String` text at compile time.
- `+ - * / %` and their compound forms call `add`/`sub`/`mul`/`div`/`rem`
  of the prelude `Add`/`Sub`/`Mul`/`Div`/`Rem` traits for user types.

Implementation: the analysis records operator expressions that lower into
calls (`SemanticReport::operator_calls`); `resolve_compile_time_constants`
rewrites them into `string.__text_concat(a, b)` (and the `String` variants)
or `a.add(b)` before the final analysis, so ownership and code generation
see ordinary calls.

Regressions: `scripts/check_operators.py` (native, QZI, `--valgrind`).
