# Struct fields may hold fixed arrays of owning elements; disjoint element loans

Date: 2026-12-13

Audience: Quazi users ([D-038](../decisions/borrow-checker-completion.md)
item 53).

A struct field or enum payload may be a fixed array of owning elements,
stored inline:

```quazi
struct Names { id: i32, names: [String; 2] }
fn main() i32 {
    var n = Names { id: 1, names: ["a".to_string(), "b".to_string()] };
    n.names[0] = "x".to_string();
    ret n.names[0].len() as i32;
}
```

Before, such a field was S14 "cannot store a fixed array of owning elements
inline yet; use `Array[T]`". Destroying the struct (scope end, consuming
call, isolated-panic cleanup pads of D-041) destroys every element; element
and whole-field assignment destroy the replaced value; the whole field can be
moved out, a single element cannot (S10, as for local arrays).

Compatibility: programs that compiled before are unaffected.

Regressions: `scripts/check_fixed_arrays.py` (`owned_fields`,
`owned_fields_wide`, error cases; native, QZI and valgrind),
`scripts/check_isolated_cleanup.py` (`inline_array_field`).

## Disjoint loans of constant-index elements

With an integer-literal index on a local fixed array, `&a[0]!` and `&a[1]!`
may be live together, and other elements may be read, written or borrowed
while one element is borrowed (plan C2). Before, any element reference
borrowed the whole array (S10 "cannot exclusively borrow `a` while it is
already borrowed"). The same element, a computed index, the whole array and
a reference to the array still conflict; a field array (`s.arr[i]`) and a
row of a nested array (`m[0][j]`) are borrowed as a whole.

Regressions: `scripts/check_fixed_arrays.py` (`element_loans*`, error cases).
