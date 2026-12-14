# Returning an owned field directly

Date: 2026-12-14 (plan item C34). Kind: false-positive fix (D-038 item 9).

`fn name(h: Holder) String { ret h.name; }` was rejected with S10 ("cannot
return a borrowed value ... it borrows `h`"), while the equivalent
`const s = h.name; ret s;` was accepted. A returned field whose type cannot
hold a borrowed view (an owned `String`, scalars, aggregates of them) moves
or copies out with what it owns, so the view-escape check no longer applies
to it. Fields that are views (`str`) or hold references are still rejected,
and the reference-escape check still runs. The remaining fields are
destroyed as for any partial move.

Regression: `scripts/check_partial_moves.py` (`PARAMETER_FIELD`,
`FIELD_VIEW_INVALID`).
