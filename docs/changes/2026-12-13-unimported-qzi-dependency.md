# Unimported QZI dependencies link again

Date: 2026-12-13 (plan item C27)

A project whose `quazi.toml` lists a QZI dependency it does not import
failed to link as soon as it used the prelude's owning types:
"conflicting QZI definitions for symbol `qoroutine.__qo_drop_closure`".
Without an import, semantic analysis sees a closed program and codegen
stripped the cleanup pads (D-041) from every chunk, while the dependency's
copy of the same prelude body kept them, so the two bodies differed.

Codegen now strips pads before linking only when the build links no QZI
dependency (`qz build`/`qz run` and `qz test`); a linked program drops unused
pads after linking as before.

Regression: `scripts/check_qzi_borrows.py` (`ok_unimported_dependency`).
