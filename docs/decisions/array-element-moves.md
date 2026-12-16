# D-048: moving fixed-array elements by constant index

Decided 2026-12-15 (question В52, answer А); the maintainer delegated the
choice to the agent.

An element of a local fixed array of owning elements may be moved out by a
literal index, like a field:

```quazi
const arr: [String; 2] = [String.from("a"), String.from("b")];
const a = arr[0];      // moves element 0
arr[0] = String.from("c");   // only on a `var` array: element 0 is live again
```

- Only a local (or by-value parameter) `[T; N]` and an integer literal or
  constant index; `arr[i]` with a runtime index stays an error (use a
  loop over the array or `Array.remove`).
- The moved element gets a "moved" bit in the array's cleanup mask, as a
  moved field does; cleanup destroys only the live elements. Arrays with
  more elements than the mask holds keep the error.
- After the move, reading the element, reading, moving, borrowing or
  copying the whole array is an error until the element is assigned again;
  other elements stay usable.
- Moving out through a reference (`r[0]` with `r: &[T; N]`) stays an error.

Destructuring (`const [a, b] = arr;`, answer Б) may be added later as a
separate feature.

Status: implemented for integer literal indexes (plan C9,
`scripts/check_element_moves.py`). A named constant index (`arr[K]`) is
not yet a place: it keeps the error.
