# 2026-12-21: Returning a `ref` binding of `match &param.field`

`fn pick(b: &B, d: &String) &String { ret match &b.o { Some(ref v): v, None: d }; }`
was rejected: the returned-reference shape rule accepted a `match` only
when its scrutinee was a parameter place, not `&param.field`. The
scrutinee may now be such a reference; every arm must still be a binding
of the pattern or a parameter-derived reference (a local's reference in
another arm stays an error), and the caller keeps `b` borrowed (plan
C20bv, partly). Regressions in `scripts/check_borrow_audit.py`.
