# D-036: what crosses a thread boundary

Decided 2026-11-30 (asks В42, option А with the maintainer's refinements).
This completes the model of [D-007](README.md#d-007-concurrency-model-and-terminology).

- **Inferred, no markers.** Whether a type is *transferable* is derived by
  the compiler, structurally and transitively over fields, payloads and
  generic arguments. There is no `@derive(Transfer)` and no mandatory user
  marker.
- **What it allows.** A transferable value may be moved into a
  `thread.spawn` closure, returned from the thread through `join()`, and sent
  through `Channel[T]`.
- **Safe abstractions over raw pointers.** `String`, `Array[T]`, `Box[T]`,
  `Channel[T]` and similar std/prelude types hold raw pointers internally.
  They are not rejected by representation: each carries a *verified
  transfer contract* (the compiler checks that the abstraction owns what its
  pointers reach and that no other alias escapes), and is transferable when
  its type arguments are.
- **Ownership transfer is separate from shared access.** Moving a value to
  another thread (transfer) and letting several threads use one value at the
  same time (shared access) are different properties, inferred separately.
  Shared mutable state goes through std synchronization types (`Mutex[T]`,
  atomics); the core language has no `Arc`.
- **`@thread_local`.** A type marked `@thread_local` (an OS handle bound to
  its thread, a non-thread-safe runtime object) is never transferable, and
  neither is any type that contains it, transitively.
- **Destructors.** A value whose destructor (`free`) must run on the thread
  that created it is not transferable; the destructor's thread constraints
  are part of the inferred property.
- References, `str` and other borrowed views do not cross a thread boundary
  unless the D-014 completion ([D-037](d014-completion.md)) proves the
  borrowed owner outlives the thread (structured joining).

## Implementation (2026-11-30)

- `Transfer` is a compiler-known marker trait in the prelude (like `Copy`):
  `Analyzer::is_transferable_type` decides it structurally; `impl Transfer`
  is rejected (S04). `Channel[T: Transfer]`, `JoinHandle[T: Transfer]`,
  `thread.spawn[T: Transfer]` and `__qo_spawn[T: Transfer]` (the `qo`
  lowering) carry the bound.
- The verified transfer contract of a library type: a std/prelude type
  whose raw-pointer (or `String`'s own `str`) fields are released through a
  consuming method (`free`, `join`) owns what they reach.
- `qo` arguments must be transferable, and no closure may capture a
  non-transferable value (S10): a closure value can reach a thread through
  any function, return or assignment, so the check is at its creation
  (tracking closure values per binding was bypassable, review 2026-11-30).
  A bare raw pointer may be passed or captured: dereferencing it takes
  `unsafe` code. Borrows (`&T`, views, slices, also inside a captured
  aggregate) do not block a capture: the closure becomes a holder of them,
  and a holder of borrows is rejected where it crosses a thread (2026-12-09,
  D-038 item 8).
- `@thread_local` on a struct or enum. The destructor constraint is
  expressed through `@thread_local` on the type whose `free` is
  thread-bound.
- A generic function forwarding an unbounded `T` to these APIs is checked
  when it is instantiated.
- Regressions: `scripts/check_thread_transfer.py`.
