# D-031: the first safety rule driven by effect summaries

Decided 2026-11-27 (asks В37, recommended option А, chosen by the user).

The rule "a temporary loan of an argument `&x`/`&x!` ends after the call"
uses the D-014 effect summaries: it applies to every call whose summary is
fully described (no unmodeled effects, transitively) and whose argument is
neither returned nor captured — methods, calls through a module path, and
QZI dependencies with a verified ownership certificate (a dependency
without one is an error asking for a rebuild). Before, it applied only to
simple calls of source functions. More programs are accepted; nothing that
was rejected before changes.

Soundness rests on the summaries plus a language fact pinned by a test
(`safe_code_cannot_store_references_beyond_a_call`): safe code cannot store
a reference in a struct field, enum payload, generic argument or owned
aggregate, so `ret` and closure captures are the only escape channels.

Rejected alternative (Б): complete the summaries and certificates first.

## Implementation (2026-11-30)

- Method calls are recorded as opaque while bodies are checked and become
  direct effects when the type checker resolved them statically
  (`resolve_method_call_effects`); dynamic dispatch stays opaque. The
  greatest fixed point in `refresh_source_ownership_effects` then decides
  eligibility as for plain calls.
- A QZI function is eligible when its certificate record is complete
  (`unknown == 0`). (Until 2026-12-01 also `returned == 0`; since then the
  arguments in the certificate's retained slots stay borrowed separately,
  D-038.) The record's `stored` set is not
  used: it also counts values loaded through an argument (`*v = *v + 1`
  stores a value derived from `v`), and the pinned language fact already
  rules out storing a reference.
- An artifact without a certificate is not an outright error: such a call
  keeps its loans as before, and a borrow error caused by one names the
  dependency and asks for a rebuild (`loan_label`). This keeps every program
  accepted before accepted.

Tests: `effect_driven_loans_cover_methods`,
`qzi_certificate_decides_temporary_loans`, `scripts/check_effect_loans.py`.
- Views stored through arguments: the borrow pass records, per function,
  `(target, source)` parameter slots whose views the body stores through
  `target` (`param_view_stores`); call sites apply them to the matching
  arguments (`bc_apply_param_view_stores`). The pass repeats until the
  summaries stop growing, keeping only the last round's errors.

