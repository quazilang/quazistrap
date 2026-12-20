# 2026-12-20: Fewer false borrow errors: by-value fields, `&str` and `fn`-value arguments, nested generics

- An element read from a field of a by-value local or parameter
  (`fn first(g: G) str { ret g.a[0]; }` with `a: Array[str]`) borrows what
  the value holds, not the value itself: it was rejected as borrowing `g`.
- A `str` result of a call that receives `&v` with `v: str`
  (`ret id(&v)`, also through a `fn` value) borrows the bytes `v` views, not
  `v`'s slot: no safe `str` addresses a `str` value. A local view
  (`const v = s.as_str()`) still ties the result to `s`.

- Generalized: a `str` result through `&x`, where `x`'s type owns no text
  (it holds only views and references: `Array[str]`, a struct of `str`
  fields; numbers are bytes an `unsafe` view may address), borrows what
  `x` views: `first(&arr)` returning `a[0]` of an `Array[str]` no longer
  keeps `arr` borrowed (plan C20bk). `&Array[String]` and `&Array[u8]`
  still lend their owner.
- Fixed a hole: the element binding of a consuming `for w : ws` loop over
  owned elements held nothing, so `for w : ws { ret take(w); }` with
  `W { t: str }` returned a view of a local `String` (plan C20cj).
- A reference parameter of a `fn` value's type reborrows its argument, as
  for a direct call: `f(s)` twice with `f: fn(&String!) usize` and
  `s: &String!` moved `s` on the first call. Aliasing (`f(s, s)`) and a
  held exclusive result are still errors.
- A nested generic instance (`W[W[str]]`) is no longer taken for an owner:
  reading `w.v.v` copies the view and does not borrow `w`. `W[W[String]]`
  still lends `w`.

Regressions: `scripts/check_borrow_audit.py` (`by_value_field_element_and_str_reference`,
`fn_value_reference_parameters_reborrow`, `nested_generic_view_read`, and six
rejected cases). `str_result_through_view_referent`.
Plan C20cf, C20ca, C20cc (part), C20bk.
