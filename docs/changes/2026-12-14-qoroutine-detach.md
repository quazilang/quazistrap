# Unjoined qoroutines are released; `Copy` values through `qo` no longer leak

Date: 2026-12-14 (plan item C25). Kind: leak fix.

- A `Qoroutine[T]` handle dropped without `join()` leaked its task record
  (about 520 bytes) and the result. `Qoroutine` now has a `free` hook:
  dropping the handle detaches the qoroutine, which keeps running. The task
  word at +0 counts owners out (the worker adds 2 when the task finishes,
  the handle adds 1 when it is dropped, also at the end of `join`); whoever
  completes the count releases the stack slot, the result nobody took
  (through a type-erased destructor stored in the record) and the record.
- `qo f(p)` with a `@derive(Copy)` struct `p` leaked the copy held by the
  `once` closure's environment: the closure body now owns it and destroys
  it, as it does its by-value parameters.
- A `Copy` aggregate result (`P`, `[P; 2]`) read out of the task record was
  copied and the record's storage leaked. In generic code, `*(p as *T)` of a
  type parameter `T` now takes the value out of raw storage (like
  `ptr::read`); a raw read of a concrete `Copy` type still copies.

Known limits (plan): a `Copy` aggregate argument still leaks when the
qoroutine panics (C23); `*(p as *U)` with a `U: Copy` bound also moves in a
generic body (C33).

Regression: `scripts/check_isolated_cleanup.py --valgrind`
(`qo_detached_and_copy`).
