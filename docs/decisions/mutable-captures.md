# D-044: closures mutate captured variables through an implicit exclusive borrow

Decided 2026-12-13 by the maintainer (question В48). The first answer (В,
explicit `&n!` only) was revised the same day to Б.

A closure body may assign a captured outer variable directly:

```quazi
var n: i32 = 0;
if true {
    const inc: fn() void = || n += 1;
    inc();
    inc();
}
// n == 2
```

- When the closure is created, the compiler takes `&n!` for every captured
  variable the body assigns (or borrows exclusively) and stores that
  reference in the closure environment; the body uses it as `n`.
- While the closure value is live, `n` is exclusively borrowed: reading,
  writing, moving or borrowing `n` outside the closure is an error (S07/S10
  with a note naming the closure). After the closure's last use `n` is
  available again with the value the calls left.
- Only `var` bindings can be captured this way; assigning a captured `const`
  stays an error.
- Such a closure follows the rules of a closure holding `&T!` (as explicit
  `&n!` captures do today): it cannot lend (no borrowed results, no storing
  borrows into its arguments), it cannot cross threads, and it cannot outlive
  `n` (returning it from `n`'s scope is a borrow error).
- The explicit form (`const p = &n!; || *p = *p + 1`) keeps working.
- Captures that are only read keep today's by-value semantics.

Status: implemented 2026-12-14 (plan C16). The parser lowers each such
closure to the explicit form (`src/parser/captures.rs`): a hidden
`const n'<offset> = &n!;` before the statement creating the closure, and
`n` in the body becomes that reference (`*r`, or `r` itself for fields,
methods, indexing and `&n`/`&n!`). Exclusive method receivers called on
the bare name (`|| w.bump()`) need types and stay S07 with a hint to write
`(&w!).bump()`. Regression: `scripts/check_mutable_captures.py`.
