# D-034: `text[a:b]` is a zero-copy `str` view

Decided 2026-11-30 (asks В40, option А; the maintainer left the choice open
and leaned to А, chosen by Claude).

- `text[a:b]` on `str` or `String`, with step 1 (indices in runes, as today,
  either bound may be omitted), returns a `str` view `{ptr + start, end - start}`
  of the same bytes: no allocation, no copy. This is the slicing surface
  D-030 stage 7 needed.
- `text[a:b:step]` with a step other than 1 still builds a new `String`.
- A view taken from a `String` borrows it: the `String` cannot be changed or
  dropped while the view is live (the rule `as_str()` already follows).
- Breaking change: code that used the `String` from `[a:b]` (`push_str` on it,
  storing it as an owner) calls `.to_string()`; a migration note lists it.

Why А: it makes the common case free, keeps one slicing syntax, and matches
D-030's purpose (views into other strings). Methods-only (Б/В) would leave the
obvious syntax as the slow path.

With D-034 the transitional "every str ends with NUL" invariant ends: C and OS
boundaries already copy unterminated views (D-030 stage 7 preparation).

Implemented 2026-11-30 (`str.__view`, `quazi.str.from_parts`; std and examples migrated).
