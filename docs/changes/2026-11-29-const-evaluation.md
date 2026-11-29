# Compile-time evaluation of `const`

Date: 2026-11-29

Audience: Quazi users; implements [D-032](../decisions/implicit-const-evaluation.md).

- A `const` is evaluated at compile time whenever its initializer can be,
  including calls of non-generic Quazi functions without effects
  (arithmetic, `str`, locals, `if`/`match`/loops, recursion). The rules and
  limits are in [constants](../language/declarations.md#constants).
- Module constants require a value: `const N: i32 = f();` is accepted when
  `f()` can be evaluated and is otherwise error S06 naming the reason
  (an effect, a panic such as overflow, an exhausted limit, a cycle).
  Previously any call was rejected ("needs a constant expression").
- Module constants may use constants declared later or in other modules.
- Local constants with evaluable calls are folded; others keep running at
  run time, unchanged.
- A QZI library exports computed `pub const` values (previously only
  literal ones).
- Functions called only to compute constants are not reported as dead code.

Implementation: `src/semantic/const_eval.rs` interprets the type-checked
initializers after function bodies are checked, using the annotated types
and resolved callees; budgets of 1,000,000 steps, 128 nested calls and
1 MiB of text.

Regressions: `scripts/check_const_evaluation.py` (module, local and
run-time results agree for 14 calls; 7 rejections; run-time fallback; QZI
consumer), semantic unit tests `module_constants_evaluate_pure_calls` and
`local_constants_fold_pure_calls_and_keep_others_at_run_time`.
