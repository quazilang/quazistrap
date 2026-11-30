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

Implementation is pending; until then `spawn` closures capture and return
plain scalars only.
