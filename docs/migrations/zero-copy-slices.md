# Migrating to zero-copy slices (D-034)

Audience: Quazi users upgrading source code.

`text[a:b]` now returns a `str` view instead of a new `String`
([D-034](../decisions/zero-copy-slices.md)). Analysis reports `S01`/`S08`
where a `String` was expected:

- `const part: String = text[1:4];` becomes `text[1:4].to_string()`, or
  `const part = text[1:4];` when a view is enough (no allocation).
- Storing a slice in a struct, enum or array that outlives its source, or
  changing a `String` while a slice of it is used, is an `S10` error: copy
  it with `.to_string()`.
- Slices with a step (`text[::2]`, `text[a:b:1]`) still return `String`.
