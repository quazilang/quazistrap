# 2026-12-16: `text[a:b]` copies; `text.view(a, b)` is the view (D-043, D-046)

Breaking change (plan C26 stage A).

- `text[a:b]` on `str` and `String` now returns a new owned `String`
  ([D-043](../decisions/array-slicing.md)), like `a[i:j]` of arrays. It no
  longer borrows `text`: the text may change or be dropped afterwards, and
  the slice may be returned or stored.
- The zero-copy view of [D-034](../decisions/zero-copy-slices.md) is spelled
  `text.view(a, b)` ([D-046](../decisions/zero-copy-views.md)): `usize` rune
  indices, clamped like the slice; it borrows `text`.

Migration:

| Before | After |
| --- | --- |
| `const s: str = text[a:b];` | `const s: String = text[a:b];`, or `text.view(a, b)` for a view |
| `text[a:b].to_string()` | `text[a:b]` (the slice is already a `String`) |
| `text[i:i + 1] == "/"`, `text[i:i + 1].as_str() == "/"` | `text.view(i, i + 1) == "/"` (no allocation) |
| `out.push_str(text[a:b])` | `out.push_str(text.view(a, b))` |

`String == str` is not a comparison: compare a view, or call `.as_str()` on
the slice. The standard library, the prelude (`fmt`) and examples are
migrated; one-character comparisons in `std.path` and `std.process` use
`view`.
