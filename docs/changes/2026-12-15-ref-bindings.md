# 2026-12-15: `ref` bindings in patterns (D-047)

A pattern binding written `ref name` binds a reference to the matched part
instead of a copy ([D-047](../decisions/reference-bindings.md), plan C5):

```quazi
fn label(o: &Option[String]) usize {
    ret match o {
        Some(ref text): text.len(),   // text: &String
        None: 0,
    };
}
```

- Through a shared scrutinee (`match &o`, a `&E` parameter) the binding is
  `&T`; through `&o!` or a `&E!` parameter it is `&T!` and may change the
  part. On a by-value scrutinee `ref` is S14 with the hint to match `&o`.
- Struct patterns take `P { ref a }` and `P { a: ref b }`.
- The binding points where the scrutinee points: into `o` for `match &o`,
  into the caller's value for a reference parameter. Storing, returning or
  capturing it follows the reference rules, and the owner stays borrowed
  (shared or exclusive) while the binding is used.
- A `match` over `&place` whose arms yield `ref` bindings or other
  references initializes a reference local
  (`const r = match &o { Some(ref v): v, None: &d };`), the form plan C5
  asked for.
- `ref` is a contextual word: elsewhere it is an ordinary identifier, and a
  field named `ref` still matches (`P { ref: x }`).

An independent review of the feature found that `*v` (copying the inner
reference or view out of a `ref` binding) lost the inner value's owner,
and so did the older `*q` with `q = &w.s` for a view field: the copy now
keeps what the referent holds. A whole-scrutinee `ref y` on a borrowed enum
is accepted as a read.

A nested pattern inside a borrowed enum payload stays rejected; bind the
payload with `ref` and read its fields.

Regressions: `scripts/check_ref_bindings.py` (programs exact under
valgrind; escapes, conflicting uses and by-value scrutinees rejected) and
the parser unit test `parses_ref_bindings_and_keeps_ref_an_identifier`.
