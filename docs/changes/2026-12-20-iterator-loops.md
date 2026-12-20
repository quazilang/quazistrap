# 2026-12-20: Iterator loops: generic iterators, owned items, references

`for x : it` over a type with `has_next`/`next` (statements.md):

- A generic iterator `It[T]` that only a `for` loop calls failed code
  generation (`It.has_next` missing from the function table): the loop now
  requests the `has_next` and `next` specializations (plan C20bm).
- Iterating a reference to an iterator (`for d : g` with `g: &Gen!`) ran no
  iterations: code generation dispatched on the reference type. It now
  calls the referent's methods and preserves projected field/element slots
  (`&h.it!`) for in-place replacement (plan C20cr).
- Iterating through a shared reference (`r: &C`, `&c` on `const` or `var`)
  now checks that `has_next` and `next` accept a shared receiver (`S07`),
  and rejects consuming `self` receivers on iterator methods.
- An item moves out of the `Option` that `next` returned. An item type that
  can hold no views (`String`, numbers) no longer borrows the iterator, so
  `for x : it { io.println("{x}"); }` and `for d : g { ret Some(d); }` are
  accepted (plan C20bn).
- An iterator the loop consumes that owns text (`struct Chars { s: String,
  .. }` yielding `Some(self.s.as_str())`) or yields non-text references yields
  views of the loop's own copy, which dies with the loop. Such an item used
  to escape it (`keep = x`, use-after-free, plan C20cq). It is now a
  temporary: iterate `&c!` to keep the iterator and use its items in the body.
  Iterators that only view text (`struct Words { src: str, at: usize }`)
  yield views of what they view.
- An iterator advanced through a reference (`&c!`, `r: &C!`, `get(&h!)`,
  `match k { 0: &a!, _: &b! }`) whose item may view the iterator itself (a
  reference item, or a `str` of an iterator owning text) yields an item that
  lives one iteration: it views a hidden owner of the iteration's scope, so
  it cannot be saved outside the body (also not on `break`/`ret`). Checking
  the loop's back edge instead missed `match` iterables, calls on reference
  variables and saves on `break` from an `if` iterable (use-after-free,
  review of C20cs). A pre-existing view of the iterator still conflicts with
  advancing it. `str` items of a view-only iterator reached through a
  parameter, a call or a reference variable view what the iterator views.
  An iterator reaching an exclusive reference at any depth
  (`W { inner: Inner { r: &String! } }`) counts as owning text: `next` may
  reallocate it (third review).

Regressions: `scripts/check_array_loops.py` (a generic `Step[T]`, also from
a generic function; `drain(&down!)`; `&holder.it!` slot replacement),
`scripts/check_borrow_audit.py` (`owned_and_viewing_iterator_items`,
`consumed_iterator_self_view_escapes`, `mutating_iterator_through_shared_ref_param`,
`mutating_iterator_through_const_shared_ref`, `iterator_consuming_next_receiver`,
`iterator_mutref_saves_borrowed_item_across_iterations`,
`iterator_mutref_saves_str_on_continue`, `iterator_param_mutref_preloop_view`,
`iterator_call_mutref_saves_borrowed_item`, `iterator_match_iterable_saves_item`,
`iterator_call_on_reference_variable_saves_item`,
`iterator_item_saved_on_break_then_reassigned`,
`iterator_nested_exclusive_reference_field`).
