# Borrow-checker audit, round 2: soundness fixes

Date: 2026-12-15 (plan item C20, D-038 item 11). Kind: soundness fixes.

Three independent reviewers probed generics, traits and `dyn` values;
`match`, patterns and closures; and the rules changed in round 1 (about 450
programs). The accepted unsafe programs fixed in this round:

- **Moves in match guards.** `Some(x) if consume(x)` or `5 if consume(t)`
  moved a value before the arm was chosen; when the guard failed, a later
  arm used it again. A guard may only borrow: moving a binding, an outer
  local or a field in a guard (also by capturing it in a closure) is S10.
- **Consuming matches of non-enum values.** A by-value `match` of a
  `String`, a struct, an `Array`, a closure or a `dyn` value (a local, a
  parameter or a field) was treated as moved by the checker but not
  consumed by code generation: moving a binding on (`match s { t: take(t) }`,
  `Job { id, label }: take(label)`) freed the value twice. Every owned
  scrutinee is now consumed like an enum. A struct or enum with its own
  `free` hook stays whole until the arm ends and its hook runs once; the
  bindings of its parts may be read and borrowed, but moving or capturing
  one is S10 (the hook used to run on a moved part).
- **Inline fixed-array fields in struct patterns.** `Q { id, a }` with
  `a: [String; 2]` bound one word of the inline array (wrong values,
  crashes). The binding now holds the whole array.
- **Closures capturing match bindings.** `match o { Some(x): || x.len(), .. }`
  returned a closure that read `x` after the arm freed it. The closure now
  owns the binding.
- **Struct patterns through references.** `match p { P { a }: a }` with
  `p: &P` moved an owned field out from under the reference. Like enum
  payloads, a struct pattern through a reference binds only plain `Copy`
  fields.
- **Views through an exclusive reference binding.** `const r = &d!; const
  v = r.as_str(); grow(r);` passed `r` to a call that may reallocate what
  `v` points into. Passing `r` as `&T!` now conflicts with live views of its
  referent.
- **Trait calls with unknown implementations.** A `self: &Self!` method
  called through `&dyn T!` was not a write of the referent; a `dyn` call in
  a program that links other libraries, and a call on a trait-bounded
  generic receiver, ignored what the method may store into its receiver.
  The trait signature now decides: `&Self!` writes, and every argument may
  be stored through the receiver and each `&T!` parameter.
- **Implicitly borrowed receivers.** `d.reg(&out!)` with
  `fn reg(self: &P, out: &Array[str]!)` storing `self.n.as_str()` into `out`
  did not keep `d` borrowed (`P.reg(&d, &out!)` did).
- **By-value loop elements.** `for x : a { keep = x.as_str(); }` and
  `for x : a { ret x.as_str(); }` (also variadic `...xs: String`) kept a
  view of an element destroyed with its iteration; moving `x` while a view
  of it lived was accepted. Loop variables are now tracked with their
  element type.
- **User `Index` keys.** `m[s.as_str()]` through
  `impl Index[str, str]` returning the key did not keep `s` borrowed.
- **Closures returning a parameter slot.** `|r| &r` typed
  `fn(&String) &&String` returned the address of the closure's own
  parameter.
- **Hooked enums.** An enum with its own `free` hook leaked its active
  payload and its storage after the hook ran.
- **Fields moved before an early exit.** In `Q { x: p.a, y: chk(f)? }`,
  `two(p.a, chk(f)?)` and `two(self.a, chk(f)?)` the moved field leaked when
  the later operand exited with `?` (round 1 covered whole locals). The
  field now stays in its full-expression slot until the call or literal
  completes.
- **Fields of `self` assigned in a `free` hook.** `self.a = String.from(..)`
  in the hook leaked the old value. The hook's receiver tracks moved fields
  (D-028), so the assignment now destroys the old value unless it moved out.

Found by the review of these fixes (also accepted before this round unless
noted):

- **`?` on a place.** `r?.len()` moved the payload out of `r` but the
  checker did not treat `r` as moved, so a second `r?.len()` (or `r`'s own
  drop) read freed memory. `r?` now always moves its operand.
- **Parts of hooked values, again.** A field of a part binding
  (`Some(HJ { j, n }): take(j.label)`) and a part used with `?`
  (`A(r): r?.len()`) moved out of a value with a `free` hook (new in this
  round's code generation; double frees). Both are S10 now.
- **Reference parts.** `Some(r)` of an `Option[&String]` was a "plain
  `Copy`" binding that borrowed nothing (a regression of this round), so
  `keep = match o { Some(r): r, .. }` outlived `s`, and a callee storing
  `r` had an incomplete store summary.
- **Copied elements through a reference value.** `const r = &arr; for x :
  r { keep = x.unwrap(); }` took the views of `r`'s referent owner instead
  of what the elements hold (a regression of this round).
- **`&T!` arguments of methods and in fields.** `g.grow(r)` and
  `grow(h.r)` with `h.r: &String!` were not checked against live views
  through `r` (the C20t rule covered function arguments of plain names).
- **Fresh scrutinee values.** `match (s as String) { t: take(t) }`,
  `match (P { .. }) { P { a, b }: take(a) }` and `match (if c { u } else
  { v }) { t: take(t) }` freed the value twice; `match [x, y] { a: .. }`
  leaked it. Every fresh scrutinee value is consumed now.
- **Closures over borrowed bindings.** `match &s { t: || t.len() }` made
  the closure own (and free) `s` (a regression of this round).
- **Generic struct patterns.** `G { v, n, w }` of a `G[str]` read fields at
  the declaration's one-word offsets instead of the instance's
  (wrong values, crashes).
- **Generic trait bounds and generic implementations.** A call on a
  receiver bounded by a generic trait (`S: Sink[str]`) was not recognized as
  a trait call, and a generic implementation's summary
  (`fn put(self: &Bx[T]!, v: T) { self.v = v; }`) misses stores of its `T`
  values: `d.put(s.as_str())` stored a dying view. Such implementations,
  and a trait with no visible implementation, now get the conservative
  store rule.

Also fixed: a closure capturing a fat `str` pattern binding
(`Some(x): || x.len()` on `Option[str]`) failed code generation, and a
`void` closure whose body calls a closure with a `Copy` result
(`|| (|| n += 1)()`) was S01.

False positives fixed:

- a returned closure capturing a plain `Copy` pattern binding (`A(n): || n`)
  was said to borrow the scrutinee;
- `ret xs[:]` of `...xs: i32` was said to borrow the call's variadic buffer;
- a `Copy` loop element (`for x : arr` over `Array[Option[str]]`) was taken
  to point into the container instead of holding what the element holds;
- `match &o { Some(x): x, None: &t }` with `o: Option[&String]` was said to
  yield a reference into the arm's own binding;
- a call whose callee has exact store summaries (a D-031-eligible,
  non-generic body) also got the conservative rule that every `&x!`
  argument receives the other arguments, so `copy(&a!, &b!)` storing `b`'s
  view into `a` was "a reference to `a` inside `a` itself". Generic callees
  keep the conservative rule: a template's summary does not see that a `T`
  may hold views (`fn put[T](slot: &T!, v: T)`). A callee that makes a
  `dyn` call is not D-031 eligible and keeps it too (open).

Not a defect: a `free` hook that hands `self` to an own consuming method
which drops or re-wraps it recurses until the runtime reports the stack
overflow, like any unbounded recursion; std relies on the protocol
(`Child.free` calls `self.close()`). The limit is documented in
[safety](../language/safety.md#free-methods).

Open findings of this round, listed in the plan: two mutating closures in
sibling arms of one statement (the documented D-044 rule), `*pp` and
`*pp = &y` through a reference to a reference (they need dereference
levels in borrow summaries, like C20g) and the `dyn` case above.

Fixed after the round's commit: an inline fixed-array field moved into an
operand before a `?` exit (`twoa(q.arr, chk(f)?)`, `Q2 { arr: q.arr, y:
chk(f)? }`) and a whole local array in a struct literal leaked their
elements on the error path (plan C20ay).

Regressions: `scripts/check_match_ownership.py` (11 programs run exactly
under valgrind, 13 rejected) and `scripts/check_borrow_audit.py` (14 run
exactly under valgrind, 19 rejected).
