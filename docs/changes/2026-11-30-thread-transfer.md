# Values that cross threads (D-036)

Date: 2026-11-30

Audience: Quazi users ([D-036](../decisions/thread-transfer.md)).

What may move to another thread is now checked. A type is `Transfer` when
everything it holds is; nothing is declared by hand:

```quazi
const ch: Channel[String] = Channel.new(4);          // ok
const handle = thread.spawn(make_report).unwrap();   // ok: returns a String
const refs: Channel[&i32] = Channel.new(4);          // S10: a reference
```

- `Channel[T]`, `thread.spawn` (and `JoinHandle[T]`) and `qo` results require
  `T: Transfer`; `qo` arguments and values captured by any closure must be
  transferable.
- References, `str` views, trait objects, user types holding raw pointers
  and types marked with the new `@thread_local` attribute are not.
- `String`, `Array[T]`, `Box[T]`, `Channel[T]` and `Qoroutine[T]` are, when
  their type arguments are.

Before, `Channel[&i32]` or `Channel[str]` compiled and could hand a
reference to a thread that outlives its owner.

Regressions: `scripts/check_thread_transfer.py`.
