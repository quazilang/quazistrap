# Moves inside loops along paths; loans end inside a statement; references in aggregate arguments

Date: 2026-12-07

Audience: Quazi users ([safety](../language/safety.md)); D-038 item 9.

- Moves inside loops are checked along paths: moving an owner declared
  outside the loop is allowed when every path assigns it again before its
  next use (fields: before the iteration ends) or leaves the loop with
  `break`/`ret`. Every path that leaves the loop (`break`, the condition
  after any iteration or `continue`, the end of a `for x:` iteration) carries
  its moves past the loop; a C-style update runs on `continue` paths too.
  Before, any such move was rejected (`cannot move 't' inside a loop`).
- An owner moved before an `if` with an `else` is valid after it when every
  branch that continues assigns it again.
- A moved field may be assigned again (`p.a = ...`, also `p.a = f(p.a)`),
  and its old value is not destroyed twice; a `free` hook may do the same
  with `self` fields.
- A loan held by references declared in the block ends inside a statement
  after their last use, when the operands run in a known order: with
  `const r: &P! = p;`, `take(r) + take(p)` is accepted (it was rejected
  because loans ended only after the last statement using `r`).
  `both(r, take(p))` and `take(p) + r.v` stay errors.

- A reference result may come out of an aggregate argument built in place:
  `const y = take(R { r: &x });` and `first([&a, &b])` are accepted, and
  the references inside keep their owners borrowed while the result is
  used. Before, such initializers were rejected, and a constructor argument
  (`unwrap(Some(&x), &z)`) was accepted without keeping `x` borrowed, so
  `x = 6;` before the last use of the result compiled (a soundness bug).

Regressions: `scripts/check_loop_moves.py`, unit test
`reborrow_loans_end_inside_a_statement_after_the_last_use`,
`references_inside_aggregate_arguments_borrow_through_the_result`,
`scripts/check_exclusive_reborrows.py`.
