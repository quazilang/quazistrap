# 2026-12-20: Pure intrinsics and closed `fn`-value calls keep effects complete

A caller trusts a callee's borrow summaries only when the callee's effects
are fully described (D-031). Two kinds of calls made a callee opaque and
its callers fall back to conservative rules (exclusive arguments borrowed
for the whole statement, every view argument assumed stored into every
exclusive argument):

- A compiler intrinsic. A safe, non-generic, non-variadic intrinsic taking
  only plain scalars and `str` and returning a plain scalar or nothing
  (`__string_strlen`, `__string_byte_at`) can neither store nor hand back a
  view: it now has complete effects. So `String.len`, `str.rune_len` and
  their callers do too (plan C20br: `outer(&arr!, &s)` with `b.len()`
  inside tied `arr` to `s`).
- A call through a `fn` value. In a closed program its targets are the
  address-taken functions and closure literals of its shape; the call is
  complete when all of them are (plan C20bq).

Only the prelude's own intrinsic declarations qualify.

Fixed a hole (pre-existing) found by the review: a closure typed over its
creator's type parameter `S` that shadows a declared `struct S` was
compared as that struct and skipped as a possible target of a `fn` value,
so its stores were missed (plan C20cl). Such closures, and call sites whose
type names a type parameter in scope, now fail closed.

Pointer, allocation, thread and generic intrinsics (`__ptr_store[T]`)
stay opaque, so a callee that pushes onto an `Array` is still opaque
(plan C20ck).

Regressions: `scripts/check_borrow_audit.py`
(`complete_effects_through_len_and_local_closure` and three rejected
stores), unit test `closed_function_value_calls_keep_source_effects_verified`.

## Container mutators (plan C20ck)

A user function calling `a.push(..)` was opaque too: `Array.push` reaches
the generic `__ptr_store`. Safe prelude methods of a `@contiguous_elements`
type that return a scalar or nothing (`Array.push`, `Array.len`,
`Array.is_empty`, `Array.free`) now keep complete effects. They are generic
templates, so a direct call to them still uses the conservative store
rules: what a callee pushes is still assumed stored. Regressions:
`callee_push_keeps_effects_complete`, `store_through_callee_push`.

## Stores of what another parameter views (plan C20cn)

`fn f(a: &Array[str]!, b: &Array[str]!, s: str) { b.push(s); a.push(b[0]); }`
records the store `a <- b`. At a call `f(&a!, &b!, s.as_str())` that store
kept `a` tied to `b` itself (and later uses of `b` were errors). When every
target can retain only `str` views and the source is `&v` of a `v` owning
no text, a stored `str` can only point where `v`'s views point: the store
now records those, not `v`, like a `str` result (C20bk). A target that can
hold references (`Array[&Array[str]]`) still borrows `v`, and so does a
reference variable `v` (`&r` of `r = &s` lends `s`; found by the review). Regressions:
`element_view_of_second_parameter_is_not_its_borrow`,
`element_view_through_second_parameter`, `reference_into_second_parameter`.

Fixed a hole (pre-existing, plan C20cp) found by the review: a `str`
result through `&r` of a reference variable (`r = &s; o = g(&r)`) was not
tied to `s`, because the C20bk rule saw `r` as owning no text. Reference
variables are excluded there too. Regression:
`str_result_through_reference_variable`.

## Element contracts (plan C20co)

`get_ref` and `set` of `Array` (`@contiguous_element_borrow`,
`@contiguous_element_replace`) are lowered by the compiler; their
placeholder bodies called `panic`, so every user function reading through
`get_ref` was opaque. They now keep complete effects: their result
retention ignores the placeholder body and keeps every reference argument
(`get_ref`'s result borrows the array), and as generic templates their
stores stay conservative. `remove` stays opaque: its owned result carries
what the array viewed, which a derived store summary of the caller missed
(`a.push(b.remove(0))`, found by the review). Regressions:
`get_ref_callee_keeps_effects_complete`,
`get_ref_store_through_second_parameter`,
`get_ref_result_through_callee_keeps_array_borrowed`,
`remove_result_stored_into_other_parameter`,
`remove_result_set_into_other_parameter`.

Fixed a hole (pre-existing, plan C20ct) found by the full run: a method
consuming its receiver (`f(&h).unwrap()` with `f` returning
`Option[&String]`) dropped the receiver's references, so the unwrapped
reference left `h` unborrowed. A consumed receiver's references are now
collected like an argument's, also through nested method calls
(`Some(f(&h)).unwrap().unwrap()`, `x.m(&h).unwrap()`, found by the
review). Regressions: `unwrap_of_call_result_keeps_reference_borrow`,
`nested_unwrap_chain_keeps_reference_borrow`.
