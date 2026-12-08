# Closures with borrowed parameters and results (D-038 plan item 48)

Date: 2026-12-08

Audience: Quazi users ([D-038](../decisions/borrow-checker-completion.md)).

## Closures

- Closure parameters and results may be references (`&T`, `&T!`), `str`
  views and slices; before, only plain scalars were allowed ("closure
  parameters of type `&i32` are unavailable ...").

  ```quazi
  const same: fn(&i32) &i32 = |a| a;
  const longer: fn(str, str) str = |a, b| if a.len() > b.len() { a } else { b };
  const bump: fn(&i32!) i32 = |p| *p + 1;
  ```

- Closure parameters and results may also be owned values (`String`,
  structs, enums, generic containers, fixed arrays): the closure destroys
  a by-value parameter when the call ends unless the body moves it
  (`|t| take(t)`, `|p| p.a`, also on one branch); an owned result moves to
  the caller (`fn(i32) Tok = |n| Tok { id: n }`). `fn` values and trait
  objects qualify too (`fn(fn() i32) i32 = |g| g()`, `fn(i32) fn() i32 =
  |n| || n + 1`, `fn(dyn Get) i32`); a call through a `fn` value needs no
  result summary, since its result borrows only what the arguments and the
  value borrow. A closure returning `dyn T` converts a concrete body
  (`fn(i32) dyn Get = |n| Tok { id: n }`).
- A closure result may borrow what its reference and view parameters and its
  captured references and views borrow, and the enclosing function's
  reference parameters. It may not point into the closure's own environment
  (`|| &k` with a copied `k`, `|| owner.as_str()` with a moved `owner`) or
  into a by-value parameter (`|n| &n`): S10. Capture a view instead
  (`const v = owner.as_str(); || v`). This keeps higher-order functions
  sound without borrowing the `fn` value itself:
  `fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }` returns a
  reference that keeps the caller's `x`, and what `f`'s captures borrow,
  borrowed.
- A call through a `fn` value borrows what its arguments and the value
  borrow; a closure literal may be a call argument of a reference result
  (`apply(|a| a, &x)`).
- A function may return a `fn` type with references in its signature
  (`fn pick() fn(&i32, &i32) &i32`).
- Multi-slot closure parameters and results (`str`, slices) use the
  register-block call convention (they failed in code generation).

## `if` expressions yielding references

- `if c { a } else { b }` (and a `match` whose arms bind nothing) may yield
  a reference when every arm is a lexical reference (`&x`, a reference
  variable or parameter); before, only a place scrutinee with payload arms
  qualified ("match expressions cannot produce shared references").
  Such a reference refers to every arm's referent: as a call argument
  (`id(if c { &y } else { &x })`) the result keeps both borrowed, and a
  closure cannot return `if c { a } else { &n }` with a by-value `n`.

## Fixes

- Parser: a call without arguments (`f()`) had the same span as its callee
  (`f`), so their type annotations collided: `make()()` with a `str` result
  failed in code generation, and a call of a closure value was analyzed as
  if the callee had the result type.
- Soundness (QZI certificates, pre-existing): a library compiled with
  cleanup pads places a `SetPad` marker between a call's arguments and the
  call; the certificate analysis dropped those arguments, so
  `refs.longer(refs.first, o.as_str(), p.as_str())` did not keep `o`
  borrowed (use after free once `o` grew). Old QZI artifacts with such a
  record fail verification and are treated as uncertified.

Regressions: `scripts/check_closure_signatures.py`,
`scripts/check_indirect_borrows.py` (`*closure_*`),
`scripts/check_qzi_borrows.py` (`*closure_*`, `err_named_str_longer`),
`bytecode::effects::tests::call_arguments_before_a_cleanup_pad_marker_reach_the_result`,
`semantic::tests::closures_reject_untracked_ownership_and_mutable_captures`.

## QZI destructor hooks

- Fix (leak, pre-existing): a QZI library's private `free(self: T)` hook
  was neither compiled into the library (no library root) nor declared in
  its interface, so consumers never destroyed such values. The hook is now
  a library root and is declared without `pub`. Regression:
  `scripts/check_drop_hooks.py`.

## Generic calls with closure arguments

- A generic function called without type arguments infers its type
  parameters from the other arguments before checking a closure argument:
  `map(|a| a + 1, 3)`, `conv(3, |a| a.to_string())` with
  `fn conv[T, U](x: T, f: fn(T) U) U`, `apply(|a| a, &x)`. Before, the
  closure saw the unbound `T` ("`+` not valid for T", "expected &T, got
  &i32"); only `map[i32](...)` worked. Regression:
  `scripts/check_closure_signatures.py` (`generic_*`).

## Range slicing of arrays

- `a[i:j]` of a fixed array, `Array` or slice is S04 "`[i32; 3]` cannot be
  sliced" (only text has range slicing, D-034); it failed in code
  generation before. Array slicing itself waits on a maintainer decision.

## Borrow checker audit fixes (D-038 item 11)

Soundness fixes for programs that were accepted and read freed memory:

- A view taken through a holder's exclusive reference field
  (`struct C { buf: &String! }`: `const v = c.buf.as_str();`) kept its
  owner borrowed only as `s`, so writing through the same field
  (`c.buf.push_str(..)`, `*c.buf = ..`) or exclusively using the holder
  (`o.reset()` with `self: &Out!` writing `self.r.s`) was accepted. Such
  writes now conflict with a live view or reference of the referent.
- A view of a temporary trait object (`mk().get()` with `fn mk() dyn Get`,
  also `mk().unwrap().get()` and `a.push(mk().get())`) is S10 like the same
  view of a temporary struct.
- A function returning a view of its own by-value generic or `dyn`
  parameter (`fn g[T: Get](d: T) str { ret d.get(); }`) is S10: a type
  parameter or trait object may own storage.

Regressions: `scripts/check_aggregate_views.py` (audit 2026-12-08 cases).

Safe programs that were rejected:

- A reference result of a call with a computed scalar argument
  (`a.get_ref(i as usize)`, `a.get_ref(k + 1)`) may be bound.
- A reference out of an `Option[&T]` or `Result[&T, E]` returned by such a
  call may be bound through `?` or a method (`first(&a)?`,
  `first(&a).unwrap()`); it keeps `a` borrowed.
- `Option[T]` and `Result[T, E]` are `Copy` when their arguments are
  (`Option[i32]`, `Option[&T]`): matching one by value in a loop no longer
  moves it. An owning payload (`Option[String]`, `Option[&T!]`) keeps them
  move-only.
- `const r: &T = p` with `p: &T!` (or a `&T!` field `c.buf`) reborrows it
  shared instead of moving it: `p` stays readable while `r` lives and
  writes through it conflict.
- A closure created inside a closure that may run more than once captures
  the outer closure's owned captures by reference into its environment;
  returning it (directly or in a struct) from the outer closure is S10
  ("the closure's own capture"). Review 2026-12-08: it pointed into a
  freed environment.

## Variadic tails (plan item 49)

- Fix (leak, pre-existing): owned values passed in a variadic tail were
  never destroyed unless the callee moved each one out
  (`fn count(...xs: Tok) usize { ret xs.len(); }` leaked every `Tok`). The
  callee owns the elements: a by-value iteration (`for x : xs`) moves each
  into the loop variable (destroyed at the end of the iteration unless
  moved, as `Array.from` does with `push`), and the elements not consumed
  (none iterated, or those after a `break`) are destroyed when the callee
  returns, also when a panic abandons an isolated frame (D-041 pads).
  Forwarding `...xs` passes them on to a callee that owns its tail (not to
  a `Display` variadic, which only reads them).
- A `[T]` slice parameter of owning elements borrows them: iterating it by
  value is S10 (pre-existing double free: the loop moved the caller's
  elements out).
- Fix (pre-existing): a call of a generic variadic function
  (`g(1, 2, 3)` with `fn g[T](...xs: T)`) passed its values instead of
  the packed slice (`xs.len()` was wrong).
- Closures may be passed in a variadic tail (`sum(|| 1, || k)` with
  `...fs: fn() i32`) and slices of closures may be parameters; elements
  are called in place (`(fs[i])()`) or iterated, and cannot be moved out
  by index.
- Fix (pre-existing): a local `fn` value shadows a global variadic or
  `Display` function of the same name; a program declaring `fn f(...)`
  made the library's `qo`/`thread.spawn` trampolines (which call their
  parameter `f()`) call the user's `f`.
- `...values` forwarding is checked: it must be the whole variadic tail of
  a call (not `g(x, ...xs)`), and a template formatting function
  (`io.println(template, ...)`) accepts only another formatting tail. Other forms failed in code
  generation; they are S08 now. Forwarding into a generic variadic works.

## Second audit round (2026-12-08)

- Forwarding `...xs` of owned elements moves the tail: forwarding it
  twice, in a loop, or using it afterwards is S10 (the elements were
  destroyed twice).
- A reference chosen by an `if`/`match` and passed to a call keeps its
  referents borrowed for the call: `put(&s!, if c { &s } else { &t })` is
  S10 (the callee saw `s` both exclusively and shared).
- An array literal indexed in place (`[mk(1), mk(2)][1].id`) is a
  temporary like an array returned by a call: the other elements are
  destroyed and a view of the selected one is S10 (they leaked). A
  temporary array's `len()` (`mka().len()`, `[..].len()`) destroys it.
- Safe programs that were rejected: a `&T!` argument for a `&T` parameter
  of a call without a direct summary is reborrowed, not moved
  (`const r = fst(p);` with `fn fst(a: &T) &U`); a closure may capture an
  `Option`/`Result` of references (thread crossings are still checked);
  an `if`/`match` checked against an expected type types each arm with it
  (`ret if c { None } else { Some(n) }`).
- An array literal infers a bare `None` element from the others
  (`[Some(&s), None]`, `[None, Some(3)]`).
