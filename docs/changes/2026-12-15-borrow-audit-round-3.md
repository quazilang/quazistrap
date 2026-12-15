# Borrow-checker audit, round 3: soundness fixes

Date: 2026-12-15 (plan items C20bb–C20bk, D-038 item 11). Kind:
borrow-checker and code-generation fixes (memory safety).

Three independent reviewers probed threads, `qo` and closures; control
flow, `?` and loops; and std containers and views (about 340 programs,
all run under valgrind). They found five accepted unsafe or leaking
program families and five false positives. This record lists each fix as
it lands.

## Operands of interpolations and literals (C20bd)

An operand of a string interpolation, a struct literal or a fixed-array
literal is evaluated before the value is built. The checker kept a
temporary view's loan only to the end of that operand, so a later operand
could clear, replace or move the owner while the view was still waiting:
`"{s.as_str()}{s.clear()}"` and `W { a: s.as_str(), n: take(s) }` read
freed memory, and `"{s}{take(s)}"` formatted a moved `String`. Every
operand now keeps what it reads or views borrowed until the value is built,
as call arguments already did (`println("{} {}", s, take(s))` was S10).

Regressions: `scripts/check_borrow_audit.py` (`interpolation_view_then_clear`,
`interpolation_owner_then_move`, `struct_literal_view_then_move`,
`fixed_array_view_then_reset`; valid `literal_operands_share_owner`).

## Items of user iterators (C20be)

`for x : it` over a type with `has_next` and `next` never destroyed the loop
variable nor released the `Option` that `next` returned: every iteration
leaked (16 bytes for `Option[i64]`), owned items leaked whole, and a `free`
hook of the item type never ran. A multi-slot item (`str`) also lost its
second word. The loop variable now owns its item for one iteration, like
the element of a consumed `Array` (destroyed at the end of the iteration,
on `break`, `continue`, `ret` and `?`, unless the body moves it), and the
`Option` storage is released after its payload moves out (also for the
final `None`).

Regression: `scripts/check_borrow_audit.py` (`iterator_items_destroyed`,
under valgrind).

## `?` in a match guard (C20bf)

A by-value `match` consumes its scrutinee before the guards run, but a `?`
that left the function from a guard did not destroy it: the value leaked
and a `free` hook never ran. The consumed scrutinee is now owned by the
match while a guard runs, so the early exit (and a panic) destroys it.

Regression: `scripts/check_match_ownership.py`
(`guard_try_destroys_scrutinee`, under valgrind).

## Open findings

The other findings are open plan items: a closure parameter crossing a
thread (C20bb), a closure storing a view of its own parameter or
environment through a call (C20bc), and five false positives
(C20bg–C20bk).
