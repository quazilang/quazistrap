# References in struct fields and enum payloads (D-037 stages 2a and 2b)

Date: 2026-11-30

Audience: Quazi users ([decision](../decisions/d014-completion.md)).

A struct field or enum payload may now be a shared reference `&T`; its
region is inferred, there is no lifetime syntax:

```quazi
struct Cursor { text: &String, at: usize }
enum Slot { Has(&i32), Empty }
```

The referent stays shared-borrowed while the value is used. Mutating,
moving or dropping it, returning the value past it, keeping the value in an
outer scope, or storing a local's reference through a parameter (also via
a reference variable or another holder's field) is an S10 error, and so is a
value holding a view of or reference to itself (`s.r = &s.a`); a
callee storing its reference parameter into a field keeps the caller's
argument borrowed. Assigning a field of a struct that holds `str` views or
references (`v.s = b.as_str()`) is no longer rejected as a write through
the view.

Exclusive references (`&T!`) work the same way (stage 2b), except that the
referent is *exclusively* borrowed while the holder is used: no other read,
write, borrow or move of it is accepted. Storing a `&T!` variable or field
in a holder reborrows it.

```quazi
struct Cursor { buf: &String!, n: i32 }
```

Still rejected at the time of this entry: references inside other types
(`Option[&T]`, `Array[&T]`, `Holder[&i32]`) — supported since
[references inside other types](2026-11-30-nested-references-and-placeholders.md).
Before, every reference field was rejected.

Regressions: `scripts/check_aggregate_views.py`.
