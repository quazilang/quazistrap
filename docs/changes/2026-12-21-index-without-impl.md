# 2026-12-21: `[]` on a type without `Index`

Indexing a struct or enum that does not implement `Index` (`p[0]` with
`struct P { x: i64 }`, `b[0]` of a `Box[[str; 2]]`) was typed as unknown
and accepted. Code generation then read garbage: `{b[0]}` printed
`83513504`. It is now S04: "`P` cannot be indexed: it does not implement
`Index`". `Array` is exempt because code generation indexes it itself
(`Array.index`, `Array.set`). Plan C20cy; unit test
`structs_without_index_cannot_be_indexed`.
