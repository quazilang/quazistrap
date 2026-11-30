# References inside other types; nested braces in placeholders

Date: 2026-11-30

Audience: Quazi users.

## References inside `Option`, `Array` and generic types (D-037 item 2)

`Option[&T]`, `Array[&T]` and generic holders such as `Holder[&i32]` (also
as struct fields) are accepted and checked like structs with reference
fields ([safety](../language/safety.md)):

```quazi
var items: Array[&i32] = Array.new();
items.push(&x);          // `x` stays borrowed while `items` is used
```

Before, any reference nested in another type was rejected. References to
references, slices and fixed arrays of references, and function types
returning references (`fn(&i32) &i32` values) are still rejected.

## Nested braces in string placeholders (bug fix)

A placeholder ended at its first `}`, so `"{if c { 1 } else { 2 }}"` printed
`2 else {}}` and `"{match o { ... }}"` printed nothing, silently. Braces now
nest inside a placeholder and its `:spec` is the first top-level `:`
([lexical structure](../language/lexical.md)). The LSP highlights the same
ranges.

The alternate form `#` was accepted but ignored: `{x:#x}` printed `ff`. It
now prints the radix prefix as in Rust: `0xff`, `0xFF` for `#X`, `0o377`,
`0b11111111`.

Regressions: `scripts/check_aggregate_views.py`,
`scripts/check_string_interpolation.py`.
