# `str` views inside structs and enums (D-037 stage 1)

Date: 2026-11-30

Audience: Quazi users ([decision](../decisions/d014-completion.md)).

Structs, enums (`Some(owner.as_str())`), generic structs and arrays may now
hold `str` views of local owners:

```quazi
struct Name { first: str, last: str }
const owner = String.from("Ada Lovelace");
const n = Name { first: owner[0:3], last: owner[4:] };   // no copies
```

The owner stays borrowed while the aggregate is used; returning the
aggregate past its owner, storing it through a parameter, or keeping it in
an outer scope is an S10 error. A type with a user `free` hook cannot hold a
local's view. Before, every view stored in an aggregate was rejected.

Regressions: `scripts/check_aggregate_views.py`.
