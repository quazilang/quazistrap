# Isolated panics destroy abandoned owners (D-041)

Date: 2026-12-01

Audience: Quazi users ([decision](../decisions/isolated-panic-cleanup.md)).

- A panic that ends only a qoroutine or a `thread.spawn` thread now runs the
  destructors (`free` hooks, `String`/`Array` storage, ...) of the values
  live in the frames it abandons, innermost first, exactly once. Before,
  they leaked.
- Fatal panics (outside qoroutines and isolated threads) still end the
  process without destructors.
- QZI artifacts use format 20; rebuild dependencies.

Regressions: `scripts/check_isolated_cleanup.py`.
