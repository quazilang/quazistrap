# Fat `str` migration (D-030)

Audience: Quazi users, FFI authors and custom runtime maintainers.

`str` is now a view of two machine words, a pointer and a byte length
([D-030](../decisions/fat-str.md)). A shared `&str` has the same two-word
representation; an exclusive `&str!` is a pointer to a `str` variable.

What changes for source code:

- `bytes_len()`, `core.strlen` and bounds checks read the stored length
  instead of scanning for a NUL byte, so they are O(1). Code that cached
  lengths or read bytes through `core.str_as_ptr` to avoid O(n) scans
  (for example a `raw_byte` helper) can use `bytes_len()` and `byte_at`
  directly.
- An embedded NUL is ordinary text. `"a\0b"` has three bytes; equality,
  ordering and `match` string patterns compare all of them. Before, text was
  cut at the first NUL.
- `str` is not guaranteed to end with a NUL byte. The implementation still
  terminates every `str` it creates, but code that hands `core.str_as_ptr(s)`
  to C as a `char*` should use `std.ffi.CString` instead; see
  [FFI](../FFI.md).
- `@api` and `@export` functions keep their one-word C ABI: a `str`
  argument passes its pointer, a C string result or parameter is measured
  once.
- Raw memory that stores `str` values (`*T` with `T = str`, `Channel[str]`,
  struct fields, `Array[str]` elements) uses 16 bytes per value;
  `layout.size_of[str]()` is 16.

Compiled artifacts: QZI format 19 records register blocks used by multi-slot
values. QZI 18 libraries pass `str` as one word and are rejected with a
message asking to rebuild them from source. Source caches (QZC 43) rebuild
automatically.
