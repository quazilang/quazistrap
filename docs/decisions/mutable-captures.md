# D-044: closures do not mutate captured variables implicitly

Decided 2026-12-13 by the maintainer (question В48, answer В).

Captured variables stay immutable inside a closure. To mutate an outer
variable, a closure captures an explicit exclusive reference:

```quazi
var n: i32 = 0;
if true {
    const p = &n!;
    const inc: fn() void = || *p = *p + 1;
    inc();
    inc();
}
// n == 2
```

Such a closure holds the exclusive borrow of `n` while it lives and cannot
lend (no borrowed results, no storing borrows into its arguments). A closure
body that assigns a captured variable directly (`|| n += 1`) is a permanent
error whose message shows the `&n!` form.

Status: decided; diagnostic and docs pending (implementation_plan C16).
