# Moves inside loops along paths; loans end inside a statement; references in aggregate arguments; rebinding and returning local references; closures in fields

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

## Rebinding references (plan item 37)

- A `var` reference binding may be rebound: `var a: &i32 = &z; a = &x;`
  (also `&T!` and reference parameters). The old referent is released and
  the new one stays borrowed while `a` is used, also after an assignment
  inside a branch or a loop; it was S07 (`cannot be rebound`) before. The
  new value must have the shape of a reference initializer.
- A rebinding on a `break` path (`if c { a = &x; break; }`) holds after the
  loop: the borrows of outer bindings at each `break` join the state after
  the loop.
- A returned reference must point into what the caller passed: a reference
  parameter rebound to a local (`p = &local; ret p;`) is S10 ("cannot
  return a reference to `local`"). A `&str` is the view itself, so
  rebinding it to a local `str` returns what that `str` views (static data
  is fine; a view of a local `String` is S10).
- `a = &x!` while `a` itself borrows `x` is accepted: when the new value does
  not read `a`, the old value's loans end before the new one is taken.

- A `match` statement may rebind references in its arms
  (`match o { Some(_): a = &x, None: a = &z };`); it was S10 ("match
  expressions cannot produce shared references"). Using the value of such
  a `match` stays S10.

## Returning local reference bindings (plan item 40)

- A local reference binding derived from parameters may be returned:
  `fn pick(a: &i32, b: &i32, c: bool) &i32 { var r: &i32 = a; if c { r = b; } ret r; }`
  was S10 ("a returned reference must be a reference parameter ...").
  Result retention follows the binding, so a caller of
  `const r: &i32 = a; ret r;` keeps only `a` borrowed. A binding that may
  point to a local is S10 ("cannot return a reference to `l`").

## Closures in struct fields and enum payloads (plan item 39)

- `struct Handler { run: fn() i32 }` and `enum E { F(fn() i32) }` are
  accepted (they were S10, "cannot own a Quazi function value"). The
  aggregate owns the closure: its captures are destroyed once, when the
  aggregate is, when the field is reassigned, or by whoever moved it out.
- A field callee `(h.run)()` borrows the field. Before (with the rule
  lifted), it was treated as a temporary and the environment was freed
  while the struct still held it; discarding `c.name;` or `xs[0];` as a
  statement likewise no longer destroys the place's value.
- Generic holders own closures too (plan item 41): `Option[fn() i32]`,
  `G[fn() i32]`, a generic function's `T = fn() i32`, and `Array[fn() i32]`
  (plan item 42; `remove` takes one out), and fixed arrays
  `[fn() i32; 2]`. Closures in slices stay rejected.
- Fix: `a[i] = value` on a fixed array destroys the element it replaces;
  for owning elements (`[Tok; 2]`, `[String; 2]`) the old value leaked.
- Fix: `*p = value` through an exclusive reference `p: &T!` destroys the
  value it replaces; for owning `T` (`String`, a struct with `free`) the old
  value leaked.
- A closure may be called through a reference: `(*r)()` with
  `r: &fn() i32`, `(*a.get_ref(0))()` (was S10, "cannot materialize").

Regressions: `scripts/check_closure_fields.py`.

## Review fixes for closures in fields (2026-12-07)

- A field reached through a reference result (`(get(&c).f)()`,
  `(a.get_ref(0).g)()`) is not destroyed when called or discarded: the
  environment was freed while the owner still held it.
- A discarded field of a temporary struct (`mkc().f;`, `mk2().b;`) is
  destroyed once, with the temporary (it was destroyed twice).
- `x[0].f = v` on a fixed-array element destroys the old field (it leaked).
- Assigning a whole row of a nested fixed array (`a[1] = [6, 7]`) is a code
  generation error ("not supported yet"); it wrote into the wrong slots.
- `remove` moves out any owned element of an `Array` (a struct holding a
  closure or a view, `Option[fn() T]`); it was S10 ("cannot store an
  aggregate containing string views or references without source
  result-retention facts"). The removed value borrows what the elements
  borrow, not the array.
- Indexing a fixed-array temporary (`mkarr()[0];`, `mkarr()[1]()`)
  destroys the other elements (they leaked). The selected element is a
  temporary of the full expression: reading its field or calling a method
  on it (`mkt()[i].id`, `mkt()[i].get()`, `"{mks()[0]}"`) destroys it
  after the statement (it leaked), and it may move out
  (`const x = mkt()[0];`, `take(mkt()[i])`; was S10 "cannot move out of
  ... indexed element"). The same holds for `?` producers (`mkr()?[i].id`)
  and nested arrays (`mkn()[i][j].id`, `mkn()[i];`, `row(mkn()[i])`),
  whose other rows leaked.
- Fix (soundness, 2026-12-08): a view of the selected element
  (`const t: str = mks()[i].as_str();`) is S10 "borrowed from a temporary
  owner", like `mk().as_str()`; it read freed memory once the element was
  destroyed after the statement.
- Fix (soundness, pre-existing): a view of a temporary owner stored into a
  container by a method (`a.push(mk().as_str())`) was accepted and read
  freed memory; it is S10 now. Regressions: `check_aggregate_views.py`
  (`err_push_temporary_view`), `check_fixed_arrays.py`.
- Fix (pre-existing): a method storing a reference to or view of the
  holder's own field into the holder (`h.items.push(&h.x)`,
  `h.items.push(h.s.as_str())`) is S10 "inside `h` itself", like the field
  assignment `h.r = &h.x`; afterwards `h.x = 9` or `h.s = ...` was accepted
  while the stored reference observed (or, for `String`, outlived) it.
- Fix (soundness): moving an element out through a call that returns a
  reference to an array (`take(pick(&arr)[i])`) was accepted and freed the
  element twice; it is S10 now, like any indexed place.
- Fix (D-041): a panic in an isolated qoroutine whose frame holds a fixed
  array of two or more owning elements crashed in cleanup: the pad's scratch
  registers overwrote the later elements before they were destroyed.

## Analysis scaling (D-038 item 11)

- The ownership control-flow limits (1,000,000 nodes / 250,000 blocks /
  500,000 edges) apply to each function; the whole program may use 64
  times as much. Before, a program of about 10,000 lines failed with S14
  ("ownership control flow exceeds its aggregate compiler limit").
- Type and ownership analysis looked up expression annotations by a linear
  scan over the whole program, and each statement collected the names of
  the rest of its block: checking time was quadratic in the number of
  functions and in a function's length. A 14,400-line program took 11.7 s
  and now takes 4.3 s; doubling either dimension doubles the time.
- Code generation looked annotations up the same way; `qz build` of 1,600
  functions went from 4.9 s to 3.3 s and grows linearly.

Regressions: `scripts/check_analysis_scaling.py`.

## Two-phase exclusive borrows (D-038 item 8 audit)

- An exclusive receiver (`self: &T!`) or `&x!` argument is reserved while
  the call's other arguments run and activated when the call begins. The
  arguments may read the owner: `a.push(a.len())`, `a.push(*a.get_ref(0))`
  with a primitive element, `add(&x!, x)`. They were S10.
- A loan an argument passes into the call still conflicts with the
  activation (`s.push_str(s.as_str())`, `two(&x!, &x)`), and moving the
  owner as another argument (`give(&s!, s)`) is reported as a use after
  move.
- Dereferencing a call's reference result to copy out a primitive scalar
  (`*a.get_ref(0)`) ends that result's loan at once instead of at the end
  of the enclosing call.

Regressions: `loader::tests::exclusive_receivers_and_arguments_are_two_phase`.
