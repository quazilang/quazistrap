# Borrows through QZI dependencies (D-037 item 5)

Date: 2026-11-30

Audience: Quazi users and library authors
([D-037](../decisions/d014-completion.md),
[certificates](../internals/ownership-certificates.md#borrow-summaries-schema-3)).

A function from a QZI dependency (built without its source) may now return
values holding borrows, and its stores of borrowed values through `&T!`
parameters are tracked, using its verified ownership certificate:

```quazi
import refs;
const r = refs.make(&x);   // a struct holding `&x`, from a QZI library
x = 5;                     // S10 while `r` is used
```

Before, such a result was rejected ("without source result-retention
facts; rebuild the dependency from source").

The certificate (ownership schema 3) now separates a parameter stored
itself from a value read through it, so `pair.left = *value` does not keep
`value`'s owner borrowed. The bytecode verifier also models values a callee
writes into the caller's registers (multi-slot results such as `str`) —
before, a view returned that way and stored was missed. Libraries built by
older compilers (schema 2) still load, with conservative summaries.

Regressions: `scripts/check_qzi_borrows.py`.
