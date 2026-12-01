# D-039: match arms use `:`; `=>` and `while` are not Quazi syntax

Decided 2026-12-01 by the maintainer.

A match arm is written `pattern: expression` (with an optional guard,
`pattern if guard: expression`). The `=>` token no longer exists: the lexer
reads `=` and `>` separately, so old code fails with `expected :`. The
reserved `while` keyword is removed as well (loops are `for`); `while` is an
ordinary identifier.

```quazi
fn describe(o: Option[i32]) i32 {
    ret match o {
        Some(v) if v > 0: v,
        Some(_): 0,
        None: -1,
    };
}
```

Because `Name { field: value }` and a match body now look alike, a struct
literal cannot be the top level of a `match` scrutinee; parenthesize it
(`match (P { x: 1 }) { ... }`), as in other condition heads.

All sources were migrated: prelude, std, examples, docs, scripts, compiler
tests, the formatter, LSP tokens, tree-sitter and editor syntaxes.
Regression: `match_arms_use_a_colon_and_arrows_are_gone` (parser tests).
