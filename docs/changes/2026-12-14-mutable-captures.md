# Closures change captured `var`s (D-044)

Date: 2026-12-14 (plan item C16).

A closure body may assign a captured `var` (`|| n += 1`, `|| w.v = 2`,
`|| a[i] += 1`, `|| ++n`) or borrow it exclusively (`|| add(&w!)`,
`|| (&items!).push(x)`). The closure takes `&n!` where it is created, so the
change is visible after the closure's last use; until then `n` is
exclusively borrowed (S10 naming the closure's position as "borrowed at").
Such a closure follows the rules of one holding `&T!`: it cannot outlive
`n`, reach another thread or lend borrowed values. Before, all of these were
S07 ("captures are immutable").

The parser lowers the closure to the explicit form (`src/parser/captures.rs`);
analysis, the borrow checker, code generation and QZI libraries see a hidden
`const n'<offset> = &n!;` before the statement.

Still S07: changing a captured `const` or parameter, and calling a method
with an exclusive receiver on the bare name (`|| w.bump()`; write
`(&w!).bump()`).

Regression: `scripts/check_mutable_captures.py` (valgrind).
