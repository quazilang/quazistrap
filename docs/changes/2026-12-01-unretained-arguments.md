# Reference results borrow only what they may hold; closure fixes

Date: 2026-12-01

Audience: Quazi users ([safety](../language/safety.md),
[D-038](../decisions/borrow-checker-completion.md)).

- A call returning a reference keeps borrowed only the arguments its result
  may hold. `const r = first(&a, &b); b = 9;` is accepted when `first`
  returns `a`; `a = 9;` is still rejected while `r` is used.
- The same applies to methods, QZI callees with ownership certificates and
  calls through `fn` values whose possible targets are known.
- `Array.get_ref` and other compiler-lowered element accessors keep their
  container borrowed (their placeholder bodies are no longer summarized).
- A `free` hook is no longer reported as an unused function (W03): it runs
  from generated cleanup code.
- Closures holding borrows: storing one through `&fn() T!` no longer lets
  it outlive the borrowed owner; a closure capturing a variadic parameter
  (or the variadic slice itself) cannot be returned; methods, associated
  functions and QZI methods are checked at thread boundaries. A function
  that sends a parameter able to hold borrows to another thread cannot be
  used as a `fn` value, and a trait method implementation cannot send one.
- A QZI callee with a complete ownership certificate ends temporary
  argument loans after the call even when it returns a reference; only the
  arguments its result may hold stay borrowed.

Regressions: `scripts/check_reference_results.py`, semantic test
`drop_hooks_are_not_unused_functions`.
