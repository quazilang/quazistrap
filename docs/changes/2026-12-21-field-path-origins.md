# 2026-12-21: Field-path view attribution

A struct local's per-field origin attribution (D-038 item 6) was keyed by
first-level field name and existed only for a local bound from a struct
literal, so several safe programs were rejected (plan C20cc, C20cd):

- `o.i.s = t.as_str(); ...; o.i.s = "static"; t.push_str(..)` (nested
  field overwrite);
- `var p = mk(); p.s = t.as_str(); ...; p.s = "static"; t.push_str(..)`
  (a local bound from a call);
- `const o = q.a; ...; t.push_str(..); use(o)` where only `q.b` views `t`;
- `if c { h.r = &c; } h.r = &b; c = 5;` (attribution dropped at a join).

Now:

- the attribution is keyed by dotted field path, and nested struct
  literals are split into their leaf paths;
- a local holding nothing borrowed is attributed trivially;
- `h.<path> = v` replaces what the path held (a weak update when an
  enclosing path is attributed whole);
- branch and `break` joins merge attributions over the same paths, and any
  other join drops the attribution;
- a field read `q.a` holds only what its path holds, and a `str` binding
  copied from it joins only those loans. A reference or aggregate copy
  keeps the conservative rule, because it may carry an exclusive
  capability whose freeze is a loan of the holder (`const a = w.r; const
  b = w.r;` with `r: &i32!` stays an error).

`check_aggregate_views.py`: `err_holder_overwrite_branch` (a documented
conservative limit) became `ok_holder_overwrite_branch`, and
`err_holder_overwrite_branch_other_field` was added. `check_borrow_audit.py`
gained six unsafe shapes and two safe ones.

Review fixes:
- An exclusive borrow of the local (`mv(&h!)`, `h.i.mv()`, `const r =
  &h!`) drops its attribution: the callee may move views between fields
  without a new origin. Before this, a field overwrite after such a call
  released a view that another field still held. That hole predates this
  change for one-level fields; it is plan C20cu.
- No attribution survives into a loop (`MoveEnv::forget_field_origins`):
  the body is checked in one or two passes, and views may move between
  fields over later iterations (`h.g = h.f; h.f = h.e;`). This also closes
  the older one-level release after such a loop.
- A path stops at a non-struct object (`q.r.s` with `r: &I` writes the
  referent).
- The `str` field-copy holder rule is set by the analyzer from typed
  paths.

Regressions: seven reviewer programs in `check_borrow_audit.py`.

The third review found no new hole. It confirmed that the per-path join
closes another older one (plan C20cw): `if c { h.g = h.f; } h.f =
"static";` kept the other branch's attribution. Regressions:
`if_moves_view_between_fields_then_overwrite` and
`match_moves_view_between_fields_then_overwrite`.

Follow-up (plan C20cv): reading a `str` field of a local whose type owns
no storage (no `free` hook, no owned fields) no longer borrows the local
itself. A view of the local is never stored in it, so `h.g = h.f` is no
longer "a view of `h` inside `h` itself". A type owning storage keeps the
old rule, because a value built by a call may view its own buffer.
Regressions: `str_field_copied_between_fields`,
`loop_field_copy_of_rotated_view` and `self_view_store_still_rejected`.

Also fixed (pre-existing hole, plan C20cz, found by the C20cv review):
a holder of an exclusive reference (`H { r: &String! }`) moved into a
by-value argument (`grow(h)`) or a consuming receiver (`h.grow()`) let the
callee write through it while a view taken through it was alive. It is now
checked like `&h!` (`bc_reject_moved_holder_capability`). Regressions:
four `holder_*` programs (also a holder moved inside a struct literal argument) in `check_borrow_audit.py`.
