# Loops over arrays of `Copy` aggregates and over array references

Date: 2026-12-14 (plan item C31).

- `for x : a` over a fixed array of `@derive(Copy)` structs or enums (`[P;
  2]`, `[Option[i32]; 2]`) was rejected ("its elements own resources").
  It is accepted now (D-045): the loop walks a copy of the array, and each
  loop variable is a `Copy` value.
- Bug fix: `for x : r` where `r` has type `&[T; N]` (a local reference or a
  parameter `fn f(a: &[T; N])`) walked the reference as if it were the
  array: it crashed or ran no iterations. The loop now reads the referent.
  `for x : *r` and `for x : &a` were already correct.

- Review fix: a closure capturing the loop variable of a fixed-array or
  slice loop (`for x : a { c = || x.a; }`, also an owning variadic
  `...ps: P`) shared the element's storage with the array and read it
  after the loop freed it. The closure now captures its own copy.

Regressions: `scripts/check_copy_arrays.py` (`aggregate_loops`),
`scripts/check_fixed_arrays.py` (`referenced`), both under valgrind.
