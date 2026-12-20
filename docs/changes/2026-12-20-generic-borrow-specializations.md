# 2026-12-20: Generic bodies are borrow-checked per specialization

A generic body is borrow-checked once with its type parameters, which it
treats as values that borrow nothing. The C18 audit (plan C20bx) showed
that such a body could return or store a value of its type parameter that
borrowed one of its own locals once the parameter was instantiated with a
view:

```quazi
fn mk[U](f: fn(&String) U) U {
    const s = String.from("...");
    ret f(&s);            // U = str: a view of `s`, freed on return
}
```

The same happened through locals, `if`/`match`, fields, `unwrap`, helper
calls, trait-bound receivers (`c[0]`, `c.get()`), user containers whose
methods lend their own storage, and struct parameters that point into
another value of the same type. Two rounds of rules on the template were
either unsound or rejected safe code, so:

- After the specialization closure, every generic function and method body
  outside the prelude is borrow-checked again for each concrete
  specialization whose type arguments may hold borrowed views, with the
  concrete types substituted. A failure is S10 prefixed with the
  specialization (`specialization \`mk<str>\`: cannot return a borrowed
  value ...`). Specializations with owned type arguments (`U = usize`) are
  not affected, so `with_temp(length)` is accepted again.
- The prelude's containers move elements in and out of raw storage through
  intrinsics without borrow facts; their templates stay trusted.
- Removing an element through a path container (`self.keys.remove(i)`,
  `w.items.remove(0)`), now also a `str` element, yields what the path's
  root holds instead of keeping the container borrowed
  (`HashMap[str, V].remove` would otherwise fail its recheck).
- A field or element moved out of a local keeps what it held in the local
  (plan C20by): `o = q.i` with `q.i.s` a view of `s` no longer outlives
  `s`.
- Built-in `len()` is no longer accepted on declared structs and enums
  (plan C20bo); `Box[String].len()` reached code generation.

Regressions: `scripts/check_borrow_audit.py` (generic and moved-field cases;
each unsafe program is accepted by the pre-change compiler).
