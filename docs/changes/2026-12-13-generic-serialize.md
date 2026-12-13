# Serialize on generic structs

Date: 2026-12-13

`@derive(Serialize)` now accepts a generic struct (plan item C11, stage 1).
Each field whose type is a parameter (`T`, `Option[T]`, `Array[T]`) needs
that parameter bounded with `Serialize` (`struct Page[T: Serialize]`); an
unbounded one is one `S14` naming the bound to add. The generated
`impl Serialize for Page[T]` spells the struct with its parameters, and each
instantiation checks the bound at the use site (`NoSer` without `Serialize`
is S04 at `Page { ... }`).

`@derive(Deserialize)` on a generic struct is one `S14` ("not available for
generic structs yet"): decoding needs generic per-field helpers. Public
generic structs still cannot be exported through QZI v7 (pre-existing).

Regressions: unit test
`generic_structs_derive_serialize_with_bounded_parameters`;
`scripts/check_deserialize.py` (`GENERIC`, run under `qz run`).
