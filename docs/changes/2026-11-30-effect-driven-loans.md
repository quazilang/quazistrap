# Temporary loans end after more calls (D-031)

Date: 2026-11-30

Audience: Quazi users ([decision](../decisions/effect-driven-loans.md)).

A temporary `&x` / `&x!` argument now ends its loan after the call also when
the callee is a method (`acc.add(...)`), a module-path call
(`counters.bump(&x!)`), calls such functions itself, or comes from a QZI
dependency with a complete ownership certificate. Before, only plain calls
of source functions whose bodies made no such calls qualified, so code like

```quazi
helper(&x!, &acc!);   // helper calls acc.add(...)
x = x + 10;           // was S10 "cannot mutate `x` while it is exclusively borrowed"
```

is now accepted. A reference returned by the callee still keeps the loan.
When the loan is kept because a QZI artifact predates ownership
certificates, the error says to rebuild that dependency.

Regressions: `scripts/check_effect_loans.py`.

## Views stored through reference arguments

A call that receives an exclusive reference (`h: &Array[str]!` passed on as
`keep(h, view)`, not only `keep(&h!, view)`) may store the other arguments'
views through it. Storing a view of a local through a parameter this way is
now rejected like `h.push(view)` in place: "cannot store a view of `o`
through `h`: it would outlive this call". Before, such a call was accepted
and could leave a dangling view. A view the callee derives from another argument
(`fn keep(h: &Array[str]!, o: &String) { h.push(o.as_str()); }`) is tracked
too: each function records which parameter's views it stores through which
other parameter, transitively through calls, and callers apply that to their
arguments (`keep(h, &o)` is rejected when `o` is a local; with a local
container, `o` stays borrowed while the container is used).
