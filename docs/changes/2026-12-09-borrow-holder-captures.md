# Closure captures, `fn` value moves, `*r` of `Copy` values, `&a[i]`, type parameter and borrow soundness fixes

Date: 2026-12-09

Audience: Quazi users ([D-038](../decisions/borrow-checker-completion.md)).

## Closures

- A closure may capture an aggregate that holds borrows (a struct with a
  `&T` or `str` field, `W[&T]`, `Array[&T]`). It was rejected with S10
  "a closure cannot capture `a`: its type is not `Transfer`", although
  capturing the reference itself was accepted. The closure holds what the
  aggregate borrows: it cannot outlive the owners, is rejected where it
  crosses a thread (`thread.spawn`, `qo`), and the owners stay borrowed
  while it lives.

  ```quazi
  struct Item { name: str }
  const owner = String.from("quazi");
  const item = Item { name: owner.as_str() };
  const size = || item.name.len();
  ```

- A closure may capture fixed arrays (`[String; 2]`), other closures
  (`const g: fn() usize = || s.len(); const f = || g() + 1;`) and exclusive
  references (`const p = &a!; const add: fn(i32) void = |v| p.push(v);`).
  A closure holding an exclusive reference keeps it exclusively borrowed
  until its last use and cannot lend: its result cannot hold borrows and
  none of its parameters or captures may store a borrow (S10 "a closure
  capturing the exclusive reference `p` cannot return a borrowed value").
- Exclusive arguments of a call through a `fn` value are borrowed only for
  the call: `f(&s!); io.println("{s}");` was rejected with "cannot use `s`
  while it is exclusively borrowed".
- A `void` closure body may be an assignment (`|v| p.n = v`); it was S01
  "closure return type mismatch: expected void, got i32".

  Owned values that are not transferable (trait objects, `@thread_local`
  types, user types holding raw pointers) still cannot be captured.

## `fn` values

- A `fn` owner may be moved on only one path (`if c { eat(f); }`, one
  `match` arm, a short-circuit operand, a loop iteration that breaks); it
  was S10 "cannot move function owner `f` on only one control-flow path".
  Cleanup destroys it only where it was not moved.
- `match` and `if` may yield `fn` values (`const f: fn() i32 = if c { || 1
  } else { g };`); it was S10 "match expressions cannot produce owned
  function values". Calling such a temporary (`(if c { f } else { g })()`)
  moves the selected owner.
- A reference, slice or raw pointer to a closure may appear in declared
  types (`struct H { f: &fn() i32 }`); it borrows the closure.
- A `void` closure body may be an assignment, also of an owned value (`|v|
  p.name = v`); an integer literal body takes the declared result type
  (`const f: fn() usize = || 0;` was S01).

## Dereferencing

- `*r` copies a `Copy` pointee: `@derive(Copy)` structs and enums,
  `Option[i32]`, fixed arrays of plain `Copy` words (`[i32; 2]`, `[str; 2]`);
  the copy holds what the referent holds. It was S10 "cannot
  materialize `Pt` through a shared reference"; for owning pointees the
  message is now "cannot copy `String` out of a reference: it is not
  `Copy`".

## Addresses of fixed-array elements

- `&a[i]` and `&a[i]!` of a fixed array (also nested, inside struct
  fields, and through `&[T; N]`/`&[T; N]!`) are references to the element;
  they were S14 "address-of currently requires a local variable ...". The
  index is bounds-checked, the reference borrows the whole array, and a
  function may return `&a[i]` of a reference parameter. `&a[i]` of an
  `Array` is S14 with a hint to `a.get_ref(i)`.
- Explicit reference type arguments (`id[&i32](&x)`) are tracked like
  inferred ones; they were S10 "shared references cannot be generic type
  arguments".

## Other language changes

- A struct literal may name its type through a module:
  `geometry.Point { x: 1, y: 2 }` (it was a parse error "expected ;").
- Closures may take and return fixed arrays of closures
  (`fn([fn() i32; 2]) i32`).
- Several diagnostics that said "not yet" / "until ... is implemented" now
  state the permanent rule and a fix: moving out of a reference or of an
  indexed element, a by-value method through `&T`, a `match` yielding a
  reference into its own pattern binding (a reference stored in a binding's
  field, `Some(h): h.r`, is accepted now), closure captures and capture
  mutation (capture `&n!` to write), references inside C storage.

- A function or method may return an exclusive reference derived from an
  exclusive parameter (`fn second(a: &[i32; 2]!) &i32! { ret &a[1]!; }`);
  it was S10 "may return only a plain shared reference". The caller keeps
  the argument exclusively borrowed while the result is used (also through
  QZI libraries).

- A `match` on a temporary that carries exclusive capabilities
  (`match Some(p)`, `match Some(f(&w!))`) and a `for` over such a temporary
  (`for r : [f(&w!)]`) keep their roots exclusively borrowed in the arms and
  the loop body; they were accepted and aliased (use after free).
- A view of a fixed-array element (`sa[0].as_str()`) borrows the array; it
  was not tracked (use after free after `&sa[0]!` or `sa[0] = ..`).

- `&Self!` methods may be called on an element of a mutable fixed array
  (`sa[0].push_str("x")`, `a[i].push_str(..)` with `a: &[String; 2]!`);
  it was S07 "exclusive receiver requires a mutable local variable".

## Type parameters

- A concrete value is no longer accepted as a type parameter's value (and
  the other way round) inside a generic body: `fn fabricate[T](v: i64, h:
  T) T { ret v; }` compiled, and `fabricate(12345, &y)` dereferenced the
  integer as a pointer (a crash in safe code).

## Soundness fixes (review 2026-12-09)

- An operand that carries an exclusive capability (`W { r: p }`, a closure
  capturing `p`, `W { r: &a! }`) conflicts with any other operand of the
  same call or literal that uses `p` (`Q { w: W { r: p }, q: p }` was
  accepted and aliased `p`).
- Passing a holder's reference field (`put(v, m.r)`) stores into its
  referent: the view keeps its owner borrowed (was a use after free).
- A closure call stores the closure's own captured views into exclusive
  arguments (`|q| q.push(r)` with a captured `r`; was a use after free).
- Calling a `match`/`if` temporary (`(if c { f } else { g })()`) and a
  discarded `match` statement (`match k { 1: a, _: b };`) move the yielded
  owner: it was destroyed twice (also for `String`).
- A copy made by `*r` holds the views its referent holds (`const c = *r;
  keep = c.s;` read freed text) and no longer keeps the referent itself
  borrowed when the value cannot hold borrows.
- A by-value parameter's closure field is owned storage: `ret Some(b.get())`
  returning `&b.f` is S10.
- An associated call `Bx.cb(&b)` returning a reference borrows `b` like
  `b.cb()` does (`ret Some(Bx.cb(&b))` escaped).
- `None` of `Option[i32]` (a `Copy` `Option`) leaked 16 bytes per
  evaluation.
- An exclusive field argument is disjoint from the holder's other fields:
  `w.r.push(w.n)` and `two(w.r, w.m)` were rejected with "cannot pass the
  exclusive reference `w` together with another use of `w`".

## Destruction hooks

- A value whose type has a `free` hook declared in a dependency package
  (not the standard library) may no longer hold a view of a local: the
  hook may read the view after its owner is gone. Such a program was
  accepted and read freed memory; it is now S10 "a value of `Note` runs a
  `free` hook when destroyed, so it cannot hold a view of `s`", the same
  rule as for hooks in the program's own package. Store an owned copy.

Regressions: `scripts/check_indirect_borrows.py` (`*capture_*`,
`*lending_closure_*`), `scripts/check_qzi_borrows.py` (`*_lib`),
`scripts/check_drop_hooks.py` (dependency hook).
