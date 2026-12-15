# D-047: `ref` bindings in patterns

Decided 2026-12-15 (question В51, answer Б); the maintainer delegated the
choice to the agent.

A pattern binding may be prefixed with `ref` to bind a reference to the
matched part instead of a copy:

```quazi
match &o { Some(ref v): v.len(), None: 0 }     // o: Option[String], v: &String
match &o! { Some(ref v): *v += 1, None: {} }   // o: Option[i32], v: &i32!
```

- `ref` is allowed only when the scrutinee is a reference: through `&E` the
  binding is `&T`, through `&E!` it is `&T!`. On a by-value scrutinee it is
  an S14 error with the hint to match `&o`.
- The binding borrows the scrutinee's referent for as long as it (or a
  value derived from it) lives, like any reference.
- Without `ref` nothing changes: matching through a reference binds `Copy`
  parts by copy, and binding an owning part through a reference stays an
  error (its hint now names `ref`).
- `ref` is a contextual word, recognized only before a binding name inside
  a pattern; it is not reserved and stays usable as an identifier.

Rust-style default binding modes (answer А) were not chosen: they would
silently change the type of existing bindings (`v: i32` becoming `&i32`)
and require migrating std and the examples.

Status: implemented (plan C5). A `ref` binding points where the borrowed
scrutinee points (into `o` for `match &o`, into the caller's value for a
reference parameter), so storing, returning or capturing it follows the
reference rules. A nested pattern inside a borrowed enum payload is still
not allowed; bind the payload with `ref` and read its fields. Regressions:
`scripts/check_ref_bindings.py`.
