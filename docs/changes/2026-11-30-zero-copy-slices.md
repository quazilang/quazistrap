# Zero-copy string slices (D-034)

Date: 2026-11-30

Audience: Quazi users ([decision](../decisions/zero-copy-slices.md),
[migration](../migrations/zero-copy-slices.md)).

- `text[a:b]` on `str` or `String` returns a `str` view of the same bytes:
  no allocation and no copy. A view of a `String` borrows it.
- `text[a:b:step]` still builds a new `String`.
- `str` values are no longer guaranteed to end with a NUL byte; strings
  passed to C or the OS are terminated by a temporary copy when needed.

std and the examples were migrated (`.to_string()` where an owned `String`
is stored). Regressions: `scripts/check_str_views.py`.
