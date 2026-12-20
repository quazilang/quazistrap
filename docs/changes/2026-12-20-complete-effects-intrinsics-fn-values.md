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
