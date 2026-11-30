# Borrows through `fn` values and `dyn` calls (D-037 item 4)

Date: 2026-11-30

Audience: Quazi users ([D-037](../decisions/d014-completion.md)).

A call through a `fn` value or a `dyn Trait` method whose possible targets
are known (a program with `main` whose functions all have source bodies,
named functions or trait implementations only) is now checked with its
targets' borrow summaries, like a direct call:

```quazi
const f: fn(&i32) R = wrap;
const r = f(&x);     // `x` stays borrowed while `r` is used
x = 2;               // S10 while `r` is used
```

- What any target stores through a reference parameter or keeps of an
  exclusive capability is applied at the call.
- The result borrows what any target's result retains.
- The call's temporary loans end after it, as for direct calls.

Before, such a result was rejected ("without source result-retention
facts") and loans next to the call lasted until the end of the scope. Also
fixed: every program importing the standard library counted as "open"
because re-exported prelude names (`format`, `panic`, ...) looked like
functions without bodies, so closed-target effects never applied outside
the compiler's own tests.

Still conservative: calls whose target set contains a closure literal, and
programs with QZI dependencies, keep the old rules.

Regressions: `scripts/check_indirect_borrows.py`.
