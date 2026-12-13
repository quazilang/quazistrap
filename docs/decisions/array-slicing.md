# D-043: range slicing of arrays and slices

Decided 2026-12-13 by the maintainer (question В47, answer А).

`a[i:j]` (and the open forms `a[i:]`, `a[:j]`) on a fixed array `[T; N]`, an
`Array[T]` or a slice `[T]` yields a zero-copy slice `[T]` (pointer and
length) with bounds checks, consistent with `text[a:b]` for strings
([D-034](zero-copy-slices.md)). The slice borrows the container: the container
cannot be mutated, moved or freed while the slice is live, and the slice has
the container's origins, so a slice of a local array or of a variadic buffer
cannot be returned ([D-038](borrow-checker-completion.md) item 25). A step
(`a[i:j:k]`) is a compile error.

Status: decided; implementation pending (implementation_plan C15).
