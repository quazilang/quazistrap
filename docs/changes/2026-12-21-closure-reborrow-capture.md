# 2026-12-21: closures carry what a captured `&T!` reborrows

A closure capturing an exclusive reference declared in an inner block
(`if true { const m = &t!; f = || m.push_str(..); }`) and stored in an
outer `fn` variable held only a loan of `m`. The loan of `t` ended with
`m`'s block, so `const v = t.as_str(); f();` reallocated `t` under `v`
(valgrind: invalid read). A closure capturing `m: &T!` now also holds
exclusively the roots `m` reborrows, and a closure value passed on
(`f = g`) carries the exclusive loans it holds. Plan C20de; regressions
in `check_borrow_audit.py` (two unsafe, two safe programs).

The review of the fix found the same hole through captured holders and
`fn` values read out of holders: a closure capturing a closure `g`, a
holder `w` with `w.r: &T!` or an array `[&t!]`, and `f = h.f`, `f =
a[0]`, `f = o.unwrap()`. Any non-reference value that may carry a
capability (`bc_may_carry_held_capability`), captured or read out of a
place, now carries the exclusive loans its base variable holds. Six more
regressions.
