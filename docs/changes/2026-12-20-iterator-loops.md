# 2026-12-20: Iterator loops: generic iterators, owned items, references

`for x : it` over a type with `has_next`/`next` (statements.md):

- A generic iterator `It[T]` that only a `for` loop calls failed code
  generation (`It.has_next` missing from the function table): the loop now
  requests the `has_next` and `next` specializations (plan C20bm).
- Iterating a reference to an iterator (`for d : g` with `g: &Gen!`) ran no
  iterations: code generation dispatched on the reference type. It now
  calls the referent's methods (plan C20cr).
- An item moves out of the `Option` that `next` returned. An item type that
  can hold no views (`String`, numbers) no longer borrows the iterator, so
  `for x : it { io.println("{x}"); }` and `for d : g { ret Some(d); }` are
  accepted (plan C20bn).
- An iterator the loop consumes that owns text (`struct Chars { s: String,
  .. }` yielding `Some(self.s.as_str())`) yields views of the loop's own
  copy, which dies with the loop. Such an item used to escape it
  (`keep = x`, use-after-free, plan C20cq). It is now a temporary: iterate
  `&c!` to keep the iterator and use its items in the body. Iterators that
  only view text (`struct Words { src: str, at: usize }`) yield views of
  what they view.

Regressions: `scripts/check_array_loops.py` (a generic `Step[T]`, also from
a generic function; `drain(&down!)`), `scripts/check_borrow_audit.py`
(`owned_and_viewing_iterator_items`, `consumed_iterator_self_view_escapes`).
