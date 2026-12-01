# Match arms use `:` (D-039)

Date: 2026-12-01

Audience: Quazi users ([decision](../decisions/match-arm-colon.md)).

- Write `Some(v): v + 1` instead of `Some(v) => v + 1`; `=>` is no longer
  accepted (`expected :`).
- `while` is no longer a keyword and can name a variable.
- A struct literal at the top of a `match` scrutinee needs parentheses:
  `match (P { x: 1 }) { P { x }: x }`.

Migrate old code by replacing ` => ` in match arms with `: `.
