# 2026-12-21: Fixed-array view elements

- Code generation: assigning an element of a register-held fixed array
  whose element has several slots and nothing to destroy (`a[1] =
  t.as_str()` and `a[i] = "x"` of a `[str; 3]`, `n[1][0] = ..` of a
  `[[str; 2]; 2]`) stops with "assigning a whole nested fixed-array row is
  not supported yet". `LvalueAddr::IndexFixed` now carries the element's
  slot count, and stores and loads move every slot. A whole nested row
  (`a[1] = [6, 7]`) and elements with a destructor keep their previous
  handling.
- Borrow checking (plan C20m): the field-path attribution
  (2026-12-21-field-path-origins.md) has a segment `[k]` for an element of
  a local fixed array at an integer literal index. A fixed-array literal is
  split into its elements, `a[0] = "static"` releases what `a[0]` held,
  and `const o = b[0]` holds only what `b[0]` holds. A dynamic index has no
  attribution.

Regressions: `view_elements` in `check_fixed_arrays.py`, and four unsafe
shapes in `check_borrow_audit.py`.

Review fix (a pre-existing miscompile, plan C20cx): an element write to a
fixed array that is not held in a local's registers went into a copy, and
the write was lost. Examples: a struct field's nested array (`w.m[1][0] =
9`), an `Array` element (`v[0][1] = 7`), and `a[0].m[0][0]`. Removing the
multi-slot error exposed it for `str`, and with the new element
attribution it became a use-after-free. Such writes are now a codegen
error ("not a local variable"), because `fixed_array_place` addresses only
register-held locals. Regressions: `NON_LOCAL_ELEMENT_WRITES` in
`check_fixed_arrays.py`.
