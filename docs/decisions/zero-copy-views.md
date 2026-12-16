# D-046: zero-copy views under an explicit method

Decided 2026-12-15 (question В50, answer А); the maintainer delegated the
choice to the agent.

[D-043](array-slicing.md) makes range slicing copy: `text[a:b]` is an owned
`String` and `a[i:j]` an owned `Array[T]`. The zero-copy view of
[D-034](zero-copy-slices.md) stays available under an explicit method:

- `text.view(a, b) str` on `str` and `String`: the bytes `a..b`, with the
  same bounds and UTF-8 boundary checks as `text[a:b]`; no allocation.
- `a.view(i, j) [T]` on a local fixed array `[T; N]`, an `Array[T]` and a
  slice `[T]`: the elements `i..j`, bounds-checked; no copy.

A view borrows its container like the other views of D-034 and
[D-037](d014-completion.md): the container cannot be changed, moved or
freed while the view lives, and a view of a local cannot be returned. The
borrow checker tracks it exactly like a `str` or `[T]` view today.

Hot standard-library loops that slice one character at a time
(`text[i:i + 1] == "/"` in path, json and url code) use `view`, so the
copying default costs nothing there.

Status: `text.view(a, b)` implemented 2026-12-16 (plan C26 stage A; indices
are the rune indices of `text[a:b]`, as `usize`). `a.view(i, j)` implemented
2026-12-16 for local fixed arrays and `[T]` slices (stage B); writes through
a slice are S07, so a view is read-only. `Array[T].view` is not implemented:
a `[T]` addresses elements downward from its base (register blocks), while
an `Array[T]` stores them upward on the heap, so a zero-copy view needs a
slice representation change (question to the maintainer, asks.txt).

Measured 2026-12-16 (640k one-rune slices of a 3200-rune text,
`text[i:i + 1].as_str() == "/"` against `text.view(i, i + 1) == "/"`): the
copy costs no measurable time; both are dominated by walking the runes to
resolve the indices (O(length) per call, as before). The `text[a:b]` indices
are runes, so `view` takes the same rune indices: the standard library's
scanning loops index runes and stay correct for non-ASCII text. An O(1)
byte-offset view is a separate API (backlog C26c).
