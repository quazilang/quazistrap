# `str` views without a terminating NUL

Date: 2026-11-30

Audience: Quazi users; D-030 stage 7 preparation
([internals](../internals/fat-str.md)).

- `str + str` copies exactly both views' bytes (an embedded NUL is kept;
  before, text after a NUL was dropped).
- `==`, `!=`, `<`, `>`, `<=` and `>=` on `str` compare all bytes and then
  the lengths: `"a\0b" == "a"` is now false.
- A `str` passed to the OS or C (system calls such as `open`/`access`,
  `getenv`, socket connect, process spawn, `@api` imports) is NUL-terminated
  for the callee: a view that is not followed by a NUL is copied for the
  call. Strings created by the implementation are terminated, so this costs
  nothing today.

Regressions: `scripts/check_str_views.py` (native, QZI, `--valgrind`).
