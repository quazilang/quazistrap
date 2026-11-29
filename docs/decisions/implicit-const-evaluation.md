# D-032: implicit compile-time evaluation of `const`

Decided 2026-11-28 (asks В38, answer Б with a context requirement).

There is no `comptime` keyword. The compiler decides what to evaluate at
compile time:

- A `const` (module level or inside a function) is evaluated at compile
  time whenever its initializer can be: literals, operators, other
  constants, and calls of functions that are pure for the given arguments
  (no I/O, raw pointers, global writes or unmodeled effects, judged by the
  D-014 effect summaries) with compile-time-known arguments.
- Where the context requires a compile-time value (a module constant, a
  fixed-array length, any other position that needs a constant), failing to
  evaluate is a compile error that names the reason (an impure call, an
  unknown argument, a limit).
- Elsewhere a `const` that cannot be evaluated silently stays an immutable
  runtime binding.

Implementation requirements (review notes, 2026-11-28):

- Determinism: "no I/O and no global writes" is not enough. A function that
  reads mutable global state (or anything whose value can change between
  compile time and run time: environment, time, randomness, raw memory) is
  not evaluable at compile time; only reads of compile-time constants are.
- Evaluation limits: compile-time evaluation has explicit step, recursion
  and memory budgets. Exhausting a budget makes a local `const` fall back to
  a runtime binding; in a context that requires a constant it is a compile
  error naming the exhausted limit.
- Identical semantics: arithmetic, checked overflow (D-022, the same panic
  becomes a compile error in a required context), integer power (D-016),
  floating point (the same IEEE operations and rounding as the target
  code), division by zero and every other failure behave exactly as at run
  time. A compile-time result must equal what the program would compute.

Status: implemented 2026-11-29 (`src/semantic/const_eval.rs`; user docs in [constants](../language/declarations.md#constants)). Fixed-array lengths still accept integer literals only.

Documentation obligation (user request): the implementation lands with an
explicit, detailed user-facing description in `docs/language/`
(declarations, expressions): what is evaluated at compile time, which calls
qualify, which contexts require a constant and their exact diagnostics,
the silent runtime fallback elsewhere, evaluation limits, and examples of
every case; plus a `docs/changes/` entry and a tutorial mention.
