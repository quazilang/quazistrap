# Migrating to owned text concatenation (D-035)

Audience: Quazi users upgrading source code.

[D-035](../decisions/concatenation-and-operator-traits.md) makes `+` on text
return an owned `String` (before, `str + str` returned a `str` that was never
freed). Analysis reports `S01` where a `str` was expected:

- A function that returned `a + b` as `str` returns `String`:
  `fn tag(t: str) String { ret "<" + t + ">"; }`.
- A local typed `str` bound to a concatenation drops the annotation or uses
  `String`; pass `.as_str()` where a `str` parameter needs it.
- A module constant stays `str`: `const NAME: str = tag("lib");` and
  `const FULL: str = PREFIX + "x";` are computed at compile time.
- `t += x` needs a `String` target (`var t = String.from("")`); a `str`
  variable reports `S06`.
