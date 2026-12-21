# 2026-12-21: C18 re-audit round 3 fixes

Three soundness holes found by the third adversarial re-audit of generic
borrow checking:

- **Pinned impl arguments (C20df).** A specialization of a method whose
  impl pins some of the struct's type arguments (`impl P[A, i32]`, or a
  generic method of `impl W[i32]`) was never borrow-checked again, because
  its type-argument count differs from the impl's free parameters.
  Parameters are now matched through the impl target type
  (`bc_specialization_substitution`); a specialization holding views that
  cannot be matched is an internal error instead of being skipped.
- **`&T!` behind a shared reference (C20dg).** A `&T!` reached through a
  shared reference is shared. `m.r` with `m: &M` (or `self: &M`) and
  `*p` with `p: &&T!` are typed `&T`, so writing through them is S07 and
  passing them for a `&T!` parameter is S08. Before, `x.grow()` with
  `self: &M` grew the referent under a live view (trait-bound, `fn`-value
  and direct shapes). The C20da rule that checked `&h` like `&h!` is no
  longer needed and was removed (this closes the false positive C20dc).
- **Element moves before `break` (C20dh).** A fixed-array element moved
  on a path leaving a loop through `break` was dropped from the moved
  state, because `a[0]` was split as a root name: `take(a[0]); break;`
  followed by `const b = a` freed the element twice.

Regressions: `check_borrow_audit.py` (seventeen unsafe programs, one safe).
