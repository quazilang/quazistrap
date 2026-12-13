# A closure owns a copy of a captured `Copy` aggregate

Date: 2026-12-14. Kind: soundness fix.

A closure capturing a multi-word `Copy` struct or enum (`@derive(Copy)
struct P { a: i64, b: i64 }`, `Option[i32]`) by value shared the outer
variable's storage shell: the environment took over freeing it while the
variable, being `Copy`, stayed usable. When the closure died first
(`if c { const f = || p.a; f(); } p.b = 7;`) the variable was used after
free, and writes to the variable were visible to the closure.

The environment now owns its own copy of the shell; the variable keeps
its own and is freed by its scope.

Regression: `scripts/check_mutable_captures.py` (`copy_struct_capture`,
valgrind). Known remaining leak: a `qo` call with a `Copy` struct
argument (plan C25).
