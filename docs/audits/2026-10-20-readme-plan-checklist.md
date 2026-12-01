# Compiler roadmap checklist — 2026-10-20

Revalidated on 2026-10-25 against the
[declaration-type context checkpoint](../changes/2026-10-24-declaration-type-context.md).
Previous committed source: `5f0d284`.
README statuses are updated before committing this checkpoint, as requested.

**Complete: 99.3%. Remaining: 0.7%.**

On 2026-11-27 closed-target indirect/callback/trait effects were credited
(Ownership 14/16, 99.3%): in a closed program calls through `dyn`, function
values and callbacks compose the effects of every possible target, closure
literals included (per-closure parameter writes, generic creators through
all their instances); unknown facts fail closed.

On 2026-11-25 reproducible Zed runtime validation was credited (LSP 20/20,
99.1%): `../zed-quazi/tests/runtime-smoke.py` runs Zed 1.28 on Xvfb with Mesa's
software Vulkan driver, installs the extension through the command palette
(Zed compiles the extension and grammar to WebAssembly), and requires hover,
go-to-definition and completion requests from the editor to be answered by
`qz lsp` (fails with a broken server). Helix was already covered.

On 2026-11-19 safe provenance-tracked dense-element borrowing (D-015) was
credited (Ownership 13/16, 98.9%): `Array.get_ref` lowers to the checked
element address for owned, plain, multi-slot and nested elements; a live
element borrow freezes its root against mutation, replacement and moves;
returned, temporary-rooted, stored and captured element references are
rejected, and a container without `@contiguous_elements` cannot obtain the
operation (`scripts/check_reference_results.py`, native and source-removed
QZI). The same day QZI dependency certificates started composing into source
parameter effects; that requirement stays open.

On 2026-11-19 QZI format 17 started carrying a D-014 ownership certificate
(per-body bytecode parameter effects, recomputed and compared on every read;
[design](../internals/ownership-certificates.md)). The requirement "Verified
QZI-only ownership certificates" stays open: records do not yet cover every
D-014 item and no consumer composes them, so no credit changes.

On 2026-11-18 flow-sensitive loan regions were completed (Ownership 12/16,
98.7%): field addresses, parameter-derived reference results and last-use
loan ends ([safety](../language/safety.md#safe-references)).

On 2026-11-17 general place-level partial moves were completed (Ownership
11/16, 98.5%): conditional and nested field moves use a runtime drop-guard
mask ([safety](../language/safety.md)).

On 2026-11-17 structural destruction was completed (Ownership 10/16, 98.3%):
recursive enums and structs drop through generated functions, and a struct
local's field can move out in its own straight-line region (place-level move;
the general partial-move requirement stays open).

On 2026-11-09 format string literals (1/1) were completed under D-020
([change record](../changes/2026-11-09-string-interpolation.md)).

On 2026-11-09 the maintainers removed async/await from the plan
([D-020](../decisions/string-interpolation.md), В8А). The rubric now has 31
items; no other credit changed.

On 2026-11-09 the built-in linker gained ELF `.a` archive member extraction
(8/9; [change record](../changes/2026-11-09-static-archives.md)).

On 2026-11-09 nested struct patterns (1/1) were completed
([change record](../changes/2026-11-09-struct-patterns.md)).

On 2026-11-09 strength reduction (1/1) was completed
([change record](../changes/2026-11-09-strength-reduction.md)).

On 2026-11-09 `qz run --jit` executes Linux programs from memory
([change record](../changes/2026-11-09-run-jit.md)), completing the experimental
JIT item (1/1); no other credit changed.

On 2026-11-08 the maintainer removed one unstarted backend item (0/3) from the
plan. The rubric now has 32 items and 75 requirements; no other credit changed.
Earlier dated entries below keep their historical 73.2% figures.

The declaration-context checkpoint passes 981 Rust tests, including the 60
contained-LSP tests. Stored declaration/import signatures retain defining types;
private alias formal identities prevent nominal capture. The CLI regression
rejects a previously accepted invalid trait in check/native/QZI/COFF and executes
valid qualified/generic/alias signatures natively and from source-removed QZI.
String, arithmetic, power, named-argument, retention and dynamic-vtable runners
pass; six STD memory tests pass. QZC31 / QZI14 (Unverified). Full namespace
isolation, raw source/codegen migration and ownership/effect proofs remain open.
No additional requirement completes: **73.2% complete / 26.8% remaining**,
Ownership9/16, LSP16/20, all33items/78requirements unchanged. README statuses
and percentages are refreshed BEFORE this commit.

The 2026-10-24 alias-definition context prerequisite passes 975 Rust tests,
the strengthened wildcard/reexport regression, String native/QZI/COFF and
cache controls, and six STD memory tests. Stored aliases now preserve their
defining imports and public implicit prelude exports. The raw source namespace
leak remains confirmed; this does not complete module isolation or another
roadmap requirement. QZC30 / QZI14 (Unverified). README refreshed before commit;
all 33 items and 78 requirements retain the same credit.

Instruction refresh on 2026-10-24: source versions QZC29/QZI14 and all 12
focused `multi_slot` tests confirm the register-block ABI guidance. The
private namespace alias fixture remains incorrectly accepted. No additional
requirement is completed; the 33-item, 78-requirement rubric and percentages
remain unchanged. README statuses were refreshed before this documentation
commit.

Scope: all 33 P0–P5 roadmap items in `AGENTS.md`. The 22 implemented
items retain their existing scope; partial items are expanded below.
The outdated formatting/FFI labels are reconciled against current
implementation checkpoints. D-014 supersedes the old suggestion of
explicit source lifetime syntax. This does not score the separate
workspace-wide editor/documentation production-readiness milestones.

Percentages are calculated from the explicit requirements below, not assigned
from labels such as "partial". A checked requirement has a concrete implementation
or a documented regression fixture. Unimplemented, incomplete, unproven final
validation, and currently failing requirements remain unchecked. Checked source
features do not claim that every runtime/platform combination passes.

Each plan item has equal weight. Within an item, each listed requirement has equal
weight. Item completion is `checked requirements / listed requirements`; overall
completion is the arithmetic mean of item completion fractions, using unrounded
fractions. Remaining is `100% - completion`. Display rounds to one decimal place.
The checklist breakdown is explicit review judgment; the arithmetic is exact for
this checklist. It measures implementation coverage, not remaining effort or a
release-readiness probability. New requirements change the denominator.


This refresh preserves the [2026-10-13 checklist](2026-10-13-readme-plan-checklist.md)
and its 33-item weighting. Four LSP gates previously blocked by failing
current-checkout regressions now pass. No requirement was removed or narrowed;
no credit is added for unfinished ownership-control/effect foundations. Historical
failures in the earlier snapshot remain historical evidence, not current failures.
The initial refresh used `d72a1c5`; after the typed-propagation fix in `7e151aa`,
all 861 tests passed with the same checklist credit. The seven added regressions
strengthened existing correctness requirements without completing a new roadmap
item. The subsequent loop-cleanup/CFG checkpoint passes 872 tests, including
11 new regressions, with the same 33 items and 78 requirement texts. Its fixes
strengthen existing lexical-cleanup and loop-move coverage; they do not complete
a new Ownership requirement. See the [typed-propagation change record](../changes/2026-10-20-typed-try-propagation.md)
and [loop-cleanup verification](../changes/2026-10-20-loop-cleanup.md).

The 2026-10-21 conditional-cleanup checkpoint passes 873 tests and 31 additional
native/QZI cases. Runtime flags fix skipped initialization, untaken movement
and selected match transfer; pending argument failures retain their owners.
These strengthen the existing lexical-cleanup requirement. Ordinary-read
definite initialization, complete structural destruction and interprocedural
ownership proof remain open, so all 33 item weights and 78 requirements retain
the same credit: **73.2% complete, 26.8% remaining; Ownership 9/16, LSP 16/20**.

The 2026-10-22 source-initialization checkpoint passes **897 tests**, rejects
39 invalid sources through check/native/QZI/COFF, and passes 57 native/QZI/COFF
checks plus unmatched-value traps and old-cache rejection/rebuild/exact-hit
execution. Declaration-based initialization joins structured normal paths;
checked operand schedules, stable match snapshots and address-taken constant
facts align analysis and execution. This strengthens existing correctness
coverage, without completing interprocedural loans/effects, partial-place state,
recursive destruction or verified artifacts. All 33 item weights and 78
requirements retain the same credit: **73.2% complete, 26.8% remaining**.

The subsequent stable-operand checkpoint passes **904 tests**, 27 native/QZI/COFF
checks, 6 invalid lifetime cases, and old-cache rebuild/exact-hit execution.
Captured value blocks, stable computed places, scoped allocation pins and pending
receiver/field transfers strengthen existing correctness coverage. General
projection/effect proof and recursive destruction remain incomplete; no new
requirement receives credit. Completion remains **73.2%**, remaining **26.8%**.
README statuses and this audit are refreshed before the commit.

The scalar-memory checkpoint passes **906 tests** and **13 native/QZI/COFF**
checks, with safe previous-compiler wrong-result/cache coverage. Raw f32 access
width/conversion and floating increment/decrement now agree with the scalar
storage model. Generic/alias and VM-reference controls pass. This adds no new
roadmap requirement credit: general numeric result normalization, ownership
place/effect proof and recursive destruction remain incomplete. The unchanged
rubric stays **73.2% complete, 26.8% remaining**. README statuses are refreshed
before this commit too.

The numeric-mutation checkpoint passes **923 tests**, rejecting 24 invalid
programs across check/native/QZI/COFF and passing 7 native/source-removed-QZI/COFF
checks plus 3 borrowed descriptor bounds traps. Concrete generic mutation
obligations, numeric reference loads and referenced builtin element types
strengthen existing correctness coverage. General arithmetic/coercion and
ownership/effect proof remain incomplete. No requirement changes credit:
**73.2% complete, 26.8% remaining; Ownership9/16, LSP16/20**. README statuses
are refreshed before this commit; installed-release and STD memory6 pass.

The arithmetic checkpoint passes **934 tests**, rejects 34 invalid sources
through check/native/QZI/COFF and passes 7 native/source-removed-QZI/COFF groups.
A dynamic C-export remainder passes 1,019 host bit comparisons per native/QZI
path. Declaration-slot arithmetic constraints, reference representation and
floating remainder strengthen correctness. Bitwise/Pow constraints, coercion,
normalization and complete ownership/effect proof remain open. Credit remains
**73.2% complete / 26.8% remaining**, Ownership9/16,LSP16/20. Installed release,
STD memory6 and ordinary quazifetch build/run/cache/COFF pass. README statuses
are updated before this commit.

The operator-requirement checkpoint passes **939 tests**, rejects 37 invalid
programs through check/native/QZI/COFF, and passes 5 value groups plus 2 real
String comparisons through native/source-removed QZI/COFF. Known Boolean
reference loads and declaration-slot category checks strengthen correctness.
Power, String runtime identity and complete effects remain open. No requirement
credit changes: **73.2% complete / 26.8% remaining**, Ownership9/16,LSP16/20.
Installed release, STD memory6 and quazifetch build/run/cache/COFF pass. README
statuses are updated before this commit.

The typed-power checkpoint passes **953 tests**, rejects 12 invalid programs
through check/native/QZI/COFF, and passes 8 value groups plus 13 native/QZI
language panic scenarios. Dynamic signed/unsigned integer exports remain exact;
floating results use the documented approximation. Old source caches rebuild
under QZC28; QZI14 validates floating operand metadata. This strengthens existing
operator correctness without completing another roadmap requirement. String
runtime identity, general coercion/normalization and full ownership/effect proof
remain open. Credit remains **73.2% complete / 26.8% remaining**, Ownership9/16,
LSP16/20. Installed release, STD memory6 and quazifetch build/run/cache/COFF pass.
README statuses are updated before this commit.

The ELF stack checkpoint passes **954 tests**. Empty nonallocated PROGBITS
markers now declare generated ELF objects' non-executable stack requirements.
Source/QZI/shared/static/native output and explicit user overrides pass; ordinary
shared-library host loading needs no fixture workaround. Installed release
passes the same regression and reuses an old exact cache while emitting the
correct metadata. This strengthens an existing linker output requirement, with
no new checklist credit: **73.2% complete / 26.8% remaining**, Ownership9/16,
LSP16/20. README statuses are refreshed before committing.

The runtime String checkpoint passes **969 tests**, rejects 25 invalid programs
through check/native/QZI/COFF, and verifies real String operations and selected
custom layouts through native/source-removed QZI/COFF. Exact defining-file and
layout evidence replaces unsafe spelling assumptions. QZC29 rebuilds older
source caches and includes selected builtin roots in cache identity. Installed
release/String cache controls, STD memory6 and quazifetch build/run/hit/COFF pass.
Private cross-file namespace alias leakage remains open, alongside full effects
and recursive destruction. No requirement credit changes: **73.2% complete /
26.8% remaining**, Ownership9/16, LSP16/20. README is refreshed before committing.

## Summary

| Plan item | Implemented requirements | Complete | Remaining |
| --- | --- | --- | --- |
| Enhanced Crash/Panic handler | 1/1 | 100.0% | 0.0% |
| Fix encoder silent fallback | 1/1 | 100.0% | 0.0% |
| Fix non-slice iterator codegen | 1/1 | 100.0% | 0.0% |
| For-loop move semantics | 1/1 | 100.0% | 0.0% |
| Index assignment | 1/1 | 100.0% | 0.0% |
| Human-readable move errors | 1/1 | 100.0% | 0.0% |
| Module function namespacing/mangling | 1/1 | 100.0% | 0.0% |
| Mandatory safe indexing checks | 1/1 | 100.0% | 0.0% |
| Bitwise operators | 1/1 | 100.0% | 0.0% |
| Loop control | 1/1 | 100.0% | 0.0% |
| else-if chains | 1/1 | 100.0% | 0.0% |
| unsafe block sugar | 1/1 | 100.0% | 0.0% |
| AOT cfg stripping | 1/1 | 100.0% | 0.0% |
| Built-in linker | 8/9 | 88.9% | 11.1% |
| qz test runner | 1/1 | 100.0% | 0.0% |
| pub on types | 1/1 | 100.0% | 0.0% |
| Unified formatting | 1/1 | 100.0% | 0.0% |
| Raw backtick string literals | 1/1 | 100.0% | 0.0% |
| C/Rust-style string escapes | 1/1 | 100.0% | 0.0% |
| C ABI FFI phase 1 | 1/1 | 100.0% | 0.0% |
| C ABI FFI phase 2 | 1/1 | 100.0% | 0.0% |
| Threshold-based auto-inline | 1/1 | 100.0% | 0.0% |
| Cross-basic-block const folding | 1/1 | 100.0% | 0.0% |
| Strength reduction | 1/1 | 100.0% | 0.0% |
| Ownership / RAII bytecode | 13/16 | 81.3% | 18.8% |
| Atomic opcodes | 2/2 | 100.0% | 0.0% |
| Format string literals | 1/1 | 100.0% | 0.0% |
| Nested struct patterns | 1/1 | 100.0% | 0.0% |
| LSP improvements | 20/20 | 100.0% | 0.0% |
| qz doc | 1/1 | 100.0% | 0.0% |
| Experimental JIT (`qz run --jit`) | 1/1 | 100.0% | 0.0% |

## Requirements

### Enhanced Crash/Panic handler

Evidence: [src/backend/x86_64/start.rs](../../src/backend/x86_64/start.rs).

- [x] Generated crash reporting and panic handler path.

### Fix encoder silent fallback

Evidence: [src/backend/x86_64/encoder.rs](../../src/backend/x86_64/encoder.rs).

- [x] Unsupported native opcodes return a backend error.

### Fix non-slice iterator codegen

Evidence: [src/bytecode/codegen.rs](../../src/bytecode/codegen.rs).

- [x] Collection iteration lowers through iterator methods.

### For-loop move semantics

Evidence: [src/semantic/borrow.rs](../../src/semantic/borrow.rs).

- [x] Loop ownership checks reject invalid reuse.

### Index assignment

Evidence: [src/bytecode/codegen.rs](../../src/bytecode/codegen.rs).

- [x] Indexed assignment lowering.

### Human-readable move errors

Evidence: [src/semantic/borrow.rs](../../src/semantic/borrow.rs).

- [x] Ownership violations carry source diagnostics.

### Module function namespacing/mangling

Evidence: [src/loader.rs](../../src/loader.rs).

- [x] Loaded module functions have qualified identities.

### Mandatory safe indexing checks

Evidence: [src/backend/x86_64/encoder.rs](../../src/backend/x86_64/encoder.rs).

- [x] Bounds checks for supported safe fixed-array, slice, and byte indexing.

### Bitwise operators

Evidence: [src/bytecode/codegen.rs](../../src/bytecode/codegen.rs).

- [x] Bitwise and shift operations.

### Loop control

Evidence: [src/bytecode/codegen.rs](../../src/bytecode/codegen.rs).

- [x] Break and continue lowering.

### else-if chains

Evidence: [src/parser/mod.rs](../../src/parser/mod.rs).

- [x] Chained conditional parsing.

### unsafe block sugar

Evidence: [src/parser/mod.rs](../../src/parser/mod.rs).

- [x] Unsafe blocks and semantic unsafe context.

### AOT cfg stripping

Evidence: [src/semantic/mod.rs](../../src/semantic/mod.rs).

- [x] Target configuration strips inactive declarations.

### Built-in linker

Evidence: [docs/LINKER.md](../LINKER.md).

- [x] Static x86-64 ELF executable output.
- [x] PE32+ executable output from COFF.
- [x] Cross-object symbol resolution.
- [x] Checked supported relocations.
- [x] Generated Windows import tables.
- [x] No implicit libc/CRT dependency.
- [x] Unsupported-input diagnostics and focused linker regressions.
- [x] Archive member extraction in the built-in path ([scripts/check_static_archives.py](../../scripts/check_static_archives.py)).
- [x] Final target-native Linux/Windows linker validation matrix (Linux native,
  Windows-under-Wine and, since 2026-11-26, NetBSD 11.1 columns pass:
  `scripts/check_linker_matrix.py --wine ... --netbsd-run ...`; Wine is the
  Windows column, [D-040](../decisions/linker-wine-matrix.md)).

### qz test runner

Evidence: [src/test_runner.rs](../../src/test_runner.rs).

- [x] Discovery, filtering, isolated runners, and infrastructure diagnostics.

### pub on types

Evidence: [src/semantic/declare.rs](../../src/semantic/declare.rs).

- [x] Cross-module type visibility enforcement.

### Unified formatting

Evidence: [docs/changes/2026-10-10-owned-formatting.md](../changes/2026-10-10-owned-formatting.md).

- [x] Shared placeholder/spec/escape behavior and owned output across formatting wrappers.

### Raw backtick string literals

Evidence: [src/lexer/mod.rs](../../src/lexer/mod.rs).

- [x] Raw literals preserve source contents.

### C/Rust-style string escapes

Evidence: [src/lexer/mod.rs](../../src/lexer/mod.rs).

- [x] Control, octal, hex, and Unicode escapes with invalid-escape diagnostics.

### C ABI FFI phase 1

Evidence: [docs/FFI.md](../FFI.md).

- [x] Scalar/pointer imports/exports, C layouts, opaque handles, native inputs, and library output.

### C ABI FFI phase 2

Evidence: [docs/FFI.md](../FFI.md).

- [x] C variadics, floats, aggregates, callbacks, globals, unions/packing/bitfields, bytes/C strings, and headers.

### Threshold-based auto-inline

Evidence: [src/bytecode/mod.rs](../../src/bytecode/mod.rs).

- [x] Threshold-based whole-program inlining.

### Cross-basic-block const folding

Evidence: [src/bytecode/constprop.rs](../../src/bytecode/constprop.rs).

- [x] Constant propagation and folding across basic blocks.

### Strength reduction

Evidence: [src/bytecode/constprop.rs](../../src/bytecode/constprop.rs),
[scripts/check_strength_reduction.py](../../scripts/check_strength_reduction.py).

- [x] Replace expensive operations with equivalent cheaper instructions.

### Ownership / RAII bytecode

Evidence: [docs/decisions/whole-program-ownership.md](../decisions/whole-program-ownership.md).

- [x] Affine moves and local use-after-move diagnostics.
- [x] Local shared loans.
- [x] Local exclusive loans.
- [x] Resolved inherent consuming-receiver effects.
- [x] Lexical cleanup on normal exit and early return.
- [x] Concrete generic ownership call graph.
- [x] Dense owned-element replacement/removal lowering.
- [x] Checked dense-element-address bytecode/backend foundation.
- [x] Recursive owned dense-container element destruction.
- [x] Flow-sensitive interprocedural loan regions (2026-11-18: a loan ends after
  the last statement mentioning a binding derived from it, tracked by binding
  identity; parameter-derived `&T` results carry their arguments' loans into
  the caller; loops recheck loans carried by outer views over the back edge;
  calls through function values stay lexical; `scripts/check_reference_results.py`).
- [x] Transitive fixed-point call-effect solver (2026-11-30: the greatest
  fixed point in `refresh_source_ownership_effects`, now including statically
  dispatched methods, drives the D-031 temporary-loan rule;
  `effect_driven_loans_cover_methods`, `scripts/check_effect_loans.py`).
- [x] Closed-target indirect/callback/trait effects (2026-11-26: `dyn Trait`
  calls in closed programs compose every implementation's effects,
  `OwnershipCallTarget::Closed`; calls through function values and callbacks
  close over the functions named as values with the same signature;
  2026-11-27: closure literals of that signature close them too, over their
  creators' summaries plus per-closure parameter writes, including closures
  of generic creators (every concrete instance). Boundary: open programs
  (no `main`, QZI dependencies: the certificate item) and closures returning
  a raw pointer stay open, fail-closed. Tests in
  `src/semantic/control_flow_tests.rs`: closed_dyn_calls_compose_every_implementation,
  closed_function_value_calls_compose_named_functions,
  scalar_closures_close_function_value_calls_through_their_creator,
  closure_pointer_parameter_writes_are_summarized_per_closure,
  closures_of_generic_creators_compose_every_instance).
- [x] Verified QZI-only ownership certificates (2026-11-30: complete
  certificates make QZI calls eligible for the D-031 loan rule; calls into
  artifacts without one keep their loans and the error asks for a rebuild;
  `qzi_certificate_decides_temporary_loans`, `scripts/check_effect_loans.py`).
- [x] Inferred regions for references, `str` and borrowed views inside
  structs and enums, without lifetime syntax ([D-037](../decisions/d014-completion.md);
  2026-11-30: stages 1, 2a, 2b; `scripts/check_aggregate_views.py`, 104
  programs; references nested in other types or generic arguments belong
  to the field-level provenance item below).
- [x] Field-level borrow provenance, including nested aggregates and generics
  (2026-11-30: references inside `Option`/`Array`/generic holders; loans and
  origins carry the first field below the root for references, `str` views
  and receivers; `scripts/check_aggregate_views.py`, 164 programs. Precision
  limits: loans of two fields of one root join to the whole root; an
  overwritten holder field keeps its old loan).
- [x] Borrow analysis across moves, assignments, stores and returns of
  aggregates holding borrows (2026-11-30: `scripts/check_aggregate_transfers.py`,
  74 transfers of 5 holder kinds each rejected when the owner is touched
  and accepted otherwise, plus temporary scrutinee/receiver cases).
- [x] Effects and borrows through `dyn`, closures and function values
  (2026-11-30: `bc_indirect_targets` composes closed named targets' borrow
  summaries; `dyn` receivers are owners/view holders with receiver modes
  from the trait; closures cannot take or capture borrows, so nothing
  borrowed crosses them; `scripts/check_indirect_borrows.py`).
- [x] QZI certificates covering the four items above, composed transitively
  (2026-11-30: ownership schema 3 `stored_direct`/`returned_direct`, frame
  cell for `Lea`-reached registers, `Analyzer::certified_borrows`;
  `scripts/check_qzi_borrows.py`, 19 library/consumer pairs).
- [x] Complete structural destruction including generic/enum/scalar shells
  (2026-11-17: enum payload drop glue, recursive enums and structs through
  generated drop functions, concrete generic structs, struct shells, Option
  and Array fields; `scripts/check_consuming_match.py`,
  `scripts/check_recursive_enums.py`).
- [x] General place-level partial-move state (2026-11-17: fields, nested
  fields and fields of concrete generic structs move out of locals and
  consuming receivers, also on only some paths; a runtime drop-guard mask
  destroys exactly the rest; `scripts/check_partial_moves.py`. Since D-025
  generic parameters move unless `T: Copy`; moves repeated by a loop are errors).
- [x] Safe provenance-tracked dense-element source borrowing (2026-11-19:
  `Array.get_ref` via `ContiguousElementAddr`, root frozen while the element
  borrow lives, escapes rejected; `scripts/check_reference_results.py`).

### Atomic opcodes

Evidence: [src/backend/x86_64/AGENTS.md](../../src/backend/x86_64/AGENTS.md).

- [x] Native AtomicAdd lowering.
- [x] Native AtomicCas lowering.

### Format string literals

Evidence: [scripts/check_string_interpolation.py](../../scripts/check_string_interpolation.py), [D-020](../decisions/string-interpolation.md).

- [x] Compile-time literal interpolation.

### Nested struct patterns

Evidence: [scripts/check_struct_patterns.py](../../scripts/check_struct_patterns.py).

- [x] Struct destructuring in match patterns.

### LSP improvements

Evidence: [docs/tooling/lsp.md](../tooling/lsp.md).

- [x] Open/change/save/close UTF-16 synchronization.
- [x] Generation-gated diagnostics.
- [x] Semantic hover.
- [x] Identifier and std-path completion.
- [x] Whole-document formatting.
- [x] Document symbols.
- [x] Signature help.
- [x] Semantic tokens.
- [x] Type inlay hints.
- [x] Safe unused-import quick fix.
- [x] Cooperative cancellation.
- [x] Blocking-pool snapshots with stale-result rejection.
- [x] General semantic features under incomplete source, beyond std-path completion
  (`src/lsp/recovery.rs`, `scripts/check_lsp_incomplete_source.py`).
- [x] Caching and measured performance targets (`src/lsp/snapshot_cache.rs`,
  `scripts/check_lsp_performance.py`: release cold <= 1000 ms, warm median <= 20 ms).
- [x] Real-client Unicode/formatting protocol suite (Neovim client:
  `../vim-quazi/tests/lsp-unicode.lua`; stdio: `scripts/check_lsp_*.py`).
- [x] Reproducible Zed/Helix feature-request runtime validation
  (`../helix-quazi/tests/lsp-runtime.py`, Helix 25.07 in a pseudo-terminal;
  `../zed-quazi/tests/runtime-smoke.py`, Zed 1.28 on Xvfb with lavapipe,
  2026-11-25).
- [x] Loader-backed go-to-definition with passing current-checkout regressions.
- [x] Workspace symbols with passing current-checkout regressions.
- [x] Cross-file references with passing current-checkout regressions.
- [x] Workspace-scoped atomic rename with passing current-checkout regressions.

### qz doc

Evidence: [src/apidoc.rs](../../src/apidoc.rs).

- [x] Documentation generation command.

### Experimental JIT (`qz run --jit`)

Evidence: [src/jit.rs](../../src/jit.rs), [scripts/check_jit.py](../../scripts/check_jit.py).

- [x] Compile and execute a program in memory behind `qz run --jit` (D-019 round 2).

## Current-checkout checks

This README refresh accompanies the verified source checkpoint and is prepared
before its commit, following the latest instruction.
Checks use the existing stable toolchain through `/tmp/quazi-named-rust-bin`
ELF-loader wrappers, with `RUSTC=/tmp/quazi-named-rust-bin/rustc` and
`RUSTFLAGS='-C link-arg=-fuse-ld=bfd'`:

- `cargo test --offline -q`: **897 passed**, zero failed/ignored. This includes
  the current compiler, backend, semantic and contained-LSP regression suite.
- `cargo test --offline -q lsp::`: **60 passed**, zero failed at the initial
  `d72a1c5` refresh; all 60 also pass inside the latest full 897-test run.
  The three earlier
  failures — `indexes_only_parseable_local_quazi_sources`,
  `loaded_definition_uses_unsaved_importer_and_target_overlays`, and
  `loaded_references_and_rename_follow_an_imported_binding` — now pass.
- Direct inspection of those fixtures confirms valid-source workspace filtering,
  unsaved importer/target overlays, cross-file reference locations, a combined
  multi-file rename edit, and rejection when an affected file is outside the
  permitted workspace. Existing workspace-symbol tests cover deterministic
  aggregation and root exclusion. These are the original four regression gates.
- `cargo build --offline -q` and a direct installed Clippy-driver check pass
  with existing warnings. Source/QZI native, Windows COFF, old-cache upgrade
  and exact/partial-cache runners pass; see
  [the expression-control verification record](../changes/2026-10-20-expression-control.md).
  The latest source checkpoint additionally passes the typed-propagation native,
  source-removed QZI, Windows COFF and old-cache rejection runner documented
  in [its verification record](../changes/2026-10-20-typed-try-propagation.md).
  The loop-cleanup checkpoint adds 23 native/QZI destructor-trace cases,
  Windows COFF emission, and old-source-cache invalidation; all pass.
  Conditional cleanup adds 31 native/source-removed-QZI cases, Windows COFF
  emission, an old-cache leak reproducer and correct subsequent exact hit.
  Six isolated STD memory tests and ordinary quazifetch build/run also pass;
  its Linux RAM reporting uses `MemAvailable` and includes reclaimable cache.
  Source initialization adds 39 rejected programs and 57 native/QZI/COFF checks,
  deterministic unmatched-value traps, and old-cache rebuild/exact-hit execution.
  See [the full verification record](../changes/2026-10-22-source-initialization.md).

LSP implementation is inspected in
[`workspace.rs`](../../src/lsp/workspace.rs),
[`goto_def.rs`](../../src/lsp/goto_def.rs),
[`references.rs`](../../src/lsp/references.rs) and
[`server.rs`](../../src/lsp/server.rs). Source changes since the older snapshot
have removed the blocking analysis failures; this refresh does not claim that
four new LSP features were implemented in this documentation commit.

Four LSP requirements remain unchecked: broad incomplete-source behavior,
measured caching/performance targets, real-client Unicode/formatting coverage,
and reproducible Zed/Helix feature-request validation. Unit tests do not prove
those broader contracts.

Ownership remains **9/16**. Concrete call/argument facts, statement graphs,
selected expression controls and raw-storage retention are prerequisites of
D-014; they do not complete flow-sensitive interprocedural loans, recursive
call effects, structural destruction or verified artifacts. The existing
lexical-cleanup point now has native regression coverage for abrupt loop exits
as well as fallthrough and explicit return. Runtime flags now replace the
compile-time return snapshot and preserve executed-path initialization/movement;
the earlier terminal-CFG corrections remain covered. Structured source paths now
check local reads by declaration identity; general partial-place initialization,
interprocedural effects and structural destruction remain open. This is not a
general destruction guarantee.

The other checklist item counts retain their listed scope. This score excludes
workspace-wide documentation/editor production-readiness milestones, full STD
validation and Windows-host execution. STD CLI working-tree changes and unrelated
compiler artifacts were preserved. Graphify query/update and changed Markdown
link checks were used; no publication or external operation is performed.
