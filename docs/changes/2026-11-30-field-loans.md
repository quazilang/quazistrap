# Field-level loans

Date: 2026-11-30

Audience: Quazi users ([D-037](../decisions/d014-completion.md) item 2).

A reference to a field borrows that field, not the whole local:

```quazi
var p = P { a: 1, b: 2 };
const r = &p.a;
p.b = 5;          // accepted: `p.b` is not borrowed
p.a = 5;          // S10 while `r` is used
```

The same holds for exclusive references (`&p.a!` allows reading `p.b`) and
for two exclusive references to different fields. Writing or moving the
whole value, calling a method on it, or borrowing it whole still conflicts.
A reference to a field kept in an aggregate (`H { r: &p.a }`), a `str` view
of a field (`p.name.as_str()`) and a method call on a field also borrow only
that field. Since 2026-12-01 (D-038) loans of several fields of one local
stay independent instead of covering the whole local.

Regressions: `scripts/check_aggregate_views.py` (`*_field_*` programs).
