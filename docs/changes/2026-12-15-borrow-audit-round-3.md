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

## Closure parameters (C20bb, C20bc)

The checker declared a closure's parameters like its locals, without what
they reach of the caller. Calls through `fn` values apply no summaries, so
two families of programs were accepted and read freed memory:

- a parameter able to hold borrows crossed a thread inside the body
  (`|x| qo work(x.len())` with `x: &String`, `|c, f| c.send(f)`,
  `|f| thread.spawn(f)`, `|p| start(p)` with a sending `start`);
- the body stored a view of its by-value parameter or of its own
  environment through a parameter by a call (`|a, t| a.push(t.as_str())`,
  `|a| a.push(s.as_str())` with a moved `s`, `|a| a.push(&k)`).

A closure's reference and view-holding parameters now reach the caller's
storage like a function's (an owned `String` parameter reaches nothing).
What crosses a thread through them is S10 in the body, and so is storing a
view of the closure's own values through them. Nothing is recorded in the
enclosing function's summaries: before the fix a closure parameter could
be mistaken for the enclosing function's parameter of the same slot.

Regressions: `scripts/check_borrow_audit.py` (seven `closure_*` rejected
programs; valid `closure_parameters_checked_in_body`).

The review of these fixes found that the store rule also rejected a
captured view or reference stored through a closure parameter
(`const v = s.as_str(); |a| a.push(v)`), which is safe: the closure holds a
view of `s`, and a call through it keeps `s` borrowed in the caller. Only
the closure's own values (its by-value parameters and the captures in its
environment) are now rejected there; a view of an outer owner may still not
outlive that owner (`closure_stores_captured_view`,
`closure_stored_view_outlives_owner`).

## Capabilities carried by a holder (C20bp)

The same review found an older hole: a local or parameter holding an
exclusive reference inside another value (`o: Option[&Array[str]!]`) hands
it to a consuming call's result, and a store through that result
(`o.unwrap().push(s.as_str())`) was recorded nowhere. The view outlived `s`
in the caller's array, also through a function's store summary and in
closures. Such a holder is now an exclusive root of the result: the store is
recorded at the holder, which reaches the capability's owner, as for
`const r = o.unwrap(); r.push(..)`.

Regressions: `scripts/check_borrow_audit.py` (`carried_capability_*`).

## Destructors of generic temporaries (C20bl)

A generic owner's specialized destructor (`Box.free<D>`, a generic hook
`H.free<String>`) was requested only for the types of parameters and
declared locals. A value that only a temporary held (`mkb(4);`,
`match mkb(4) { x: 1 }`, a guard's scrutinee) or that an iterator item
held (`Option[Box[D]]` from `next`) leaked: `Box[D]` had no destructor at
all and `H[String]` fell back to the unspecialized hook, which ran but left
the storage. The types of call results and loop variables are now
destructor roots as well.

Regression: `scripts/check_borrow_audit.py`
(`generic_owner_temporaries_destroyed`, under valgrind).

## False positives C20bh and C20bj

A reference rebound in both branches of an `if`/`else`
(`if c { r = &b; } else { r = &b; }`) kept its old referent `a` borrowed
after the join, so `a = 5` was rejected. The join now releases a loan that
no continuing branch keeps; a branch that leaves the function does not
count, and a branch that does not rebind keeps the loan.

A closure returning an owned field of its by-value parameter
(`|p: P| p.name` with `name: String`) was rejected as returning a view of
`p`. An owned field holds no borrow and is moved out, so it is accepted; a
view of the field (`p.name.as_str()`) stays rejected.

Regressions: `scripts/check_borrow_audit.py` (`rebound_on_every_path`,
`rebound_on_one_path`).

## Interpolated temporaries (C20bs, C20bw)

An interpolated literal used as an owned temporary
(`t += "{n} .."`, `"{n} ..".as_str()`, `"{n} ..".len()`) had no
full-expression owner, so the formatted `String` leaked. It is now a
temporary like a call result. Fixing it showed that compile-time folding
read such a literal as its raw template: `"{n} ab".len()` was 6 instead of
4, and `"{{a}}".len()` counted both braces. Folding now applies D-020: `{{`
is one brace and a literal with placeholders is not folded.

Regression: `scripts/check_borrow_audit.py`
(`interpolated_temporaries_destroyed`, under valgrind).

## Open findings

The false positives (C20bg, C20bi, C20bk, C20bn, C20bq, C20br) are open plan items.
