# Change records

- [2026-11-20: Trait objects own their values; `core.str_byte_at` is unsafe](2026-11-20-trait-objects-and-unsafe-bytes.md)
- [2026-11-20: Destructors track the fields they move out](2026-11-20-destructor-field-moves.md)
- [2026-11-19: Isolated thread panics, joining on drop, cooperative cancellation](2026-11-19-isolated-thread-panics.md)
- [2026-11-19: Destructors follow live types; methods on unit variants](2026-11-19-destructor-reachability.md)
- [2026-11-17: Derived codecs cover numbers, nested structs, `Option` and `Array`](2026-11-17-derived-codec-matrix.md)

- [2026-11-15: Module constants; no implicit numeric conversions](2026-11-15-module-constants-and-numeric-conversions.md)

- [2026-11-15: QZI](2026-11-15-qzi.md)

- [2026-11-15: `String.push_str` appends in place](2026-11-15-push-str-in-place.md)

- [2026-11-10: Numeric casts between integers and floats](2026-11-10-numeric-casts.md)

- [2026-11-10: f64 square-root and bit-pattern intrinsics](2026-11-10-f64-intrinsics.md)

- [2026-11-10: Real-client Unicode and formatting protocol check](2026-11-10-lsp-real-client-unicode.md)

- [2026-11-10: LSP features keep working while a document does not parse](2026-11-10-lsp-incomplete-source.md)

- [2026-11-10: `...values: str` without a template is an ordinary variadic](2026-11-10-plain-str-variadics.md)

- [2026-11-10: LSP navigation snapshots are cached](2026-11-10-lsp-snapshot-cache.md)

- [2026-11-10: Numbers in format arguments get private digit buffers](2026-11-10-thread-safe-number-formatting.md)

- [2026-11-09: Size-class heap in the embedded Linux runtime](2026-11-09-size-class-heap.md)

- [2026-11-09: Every string literal interpolates (D-020)](2026-11-09-string-interpolation.md)

- [2026-11-09: Struct storage shells are released](2026-11-09-struct-shells.md)

- [2026-11-09: Static archives in the built-in ELF linker](2026-11-09-static-archives.md)

- [2026-11-09: Struct destructuring in match patterns](2026-11-09-struct-patterns.md)

- [2026-11-09: Strength reduction for powers of two](2026-11-09-strength-reduction.md)

- [2026-11-09: qo returns owned results](2026-11-09-qo-owned-results.md)

- [2026-11-09: Module-qualified generic calls infer their type arguments](2026-11-09-module-call-inference.md)

- [2026-11-09: Timer preemption for qoroutines (Linux)](2026-11-09-qo-preemption.md)

- [2026-11-09: A panic in a qoroutine is reported by join](2026-11-09-qo-panics.md)

- [2026-11-09: A panic in a qoroutine is reported by join](2026-11-09-qo-panics.md)

- [2026-11-09: Never-returning calls end a path; carets stay on one line](2026-11-09-never-calls-and-carets.md)

- [2026-11-09: Built-in Channel[T]](2026-11-09-channels.md)

- [2026-11-09: `qo` moves owned arguments](2026-11-09-qo-owned-arguments.md)

- [2026-11-09: Waiting qoroutines yield their worker](2026-11-09-qo-yielding-join.md)

- [2026-11-09: `qo` starts qoroutines](2026-11-09-qo-keyword.md)

- [2026-11-09: Generic free-function calls infer their type arguments](2026-11-09-generic-call-inference.md)

- [2026-11-09: Loop binder diagnostics point at the binder](2026-11-09-loop-binder-spans.md)

- [2026-11-09: Linux threads without libc](2026-11-09-libc-free-threads.md)

- [2026-11-09: Experimental qz run --jit](2026-11-09-run-jit.md)

- [2026-11-08: Statement-scoped register reuse and the Jz r0 fix](2026-11-08-register-reuse.md)

- [2026-11-08: Numeric literals, float printing and IEEE edge cases](2026-11-08-numeric-edge-cases.md)

- [2026-11-08: qz doc](2026-11-08-qz-doc.md)

- [2026-11-08: == on struct and enum values is rejected](2026-11-08-handle-equality.md)

- [2026-11-08: std.time wall-clock time, UTC calendar and RFC 3339](2026-11-08-std-time-wall-clock.md)

- [2026-11-08: Integer literals above i64::MAX fold as unsigned](2026-11-08-unsigned-literal-folding.md)

- [2026-11-08: qz check analyzes every artifact](2026-11-08-check-all-artifacts.md)

- [2026-11-08: Tail values and if expressions](2026-11-08-tail-and-if-expressions.md)

- [2026-11-08: Usable std.net HTTP and UDP under ownership checking](2026-11-08-std-net-ownership.md)

- [2026-11-08: Plain diagnostics outside terminals](2026-11-08-plain-diagnostics-off-terminal.md)

- [2026-11-08: Per-file type name visibility](2026-11-08-source-type-visibility.md)

- [2026-11-03: NetBSD 11.0/amd64 port status, blockers, and validation](2026-11-03-netbsd11-port.md)

- [2026-10-24: Defining context for stored declaration types](2026-10-24-declaration-type-context.md)

- [2026-10-22: Bitwise, shift and concrete ordering checks](2026-10-22-operator-requirements.md)

- [2026-10-22: Arithmetic requirements and floating remainder](2026-10-22-arithmetic.md)

- [2026-10-22: Numeric mutation checks and borrowed indexing](2026-10-22-numeric-mutations.md)

- [2026-10-22: Raw f32 memory and floating updates](2026-10-22-scalar-memory.md)

- [2026-10-22: Stable operands and pending storage](2026-10-22-operand-snapshots.md)

- [2026-10-22: Source initialization and checked match execution](2026-10-22-source-initialization.md)

- [2026-10-21: Runtime cleanup for conditional owners](2026-10-21-conditional-cleanup.md)
- [2026-10-20: Lexical cleanup across loop exits](2026-10-20-loop-cleanup.md)
- [2026-10-20: Typed failure propagation and wrapper aliases](2026-10-20-typed-try-propagation.md)
- [2026-10-20: Shared expression control and logical bools](2026-10-20-expression-control.md)
- [2026-10-20: Source statement control flow](2026-10-20-source-statement-flow.md)
- [2026-10-20: Named calls follow declaration slots](2026-10-20-named-call-slots.md)
- [2026-10-18: Retention through raw storage and byte copies](2026-10-18-raw-storage-retention.md)
- [2026-10-18: Declaration-backed call arguments](2026-10-18-ownership-call-arguments.md)
- [2026-10-15: Retained borrowed aggregate roots](2026-10-15-result-retention.md)
- [2026-10-15: Portable dynamic vtables](2026-10-15-portable-vtables.md)
- [2026-10-14: Canonical safe-reference receiver ABI](2026-10-14-reference-receiver-abi.md)

- [2026-10-13: HTTP receiver ownership and dense-element read guards](2026-10-13-http-receiver-ownership.md)

- [2026-10-10: Owned formatting and temporary cleanup](2026-10-10-owned-formatting.md)

- [2026-10-09: Generic binding context](2026-10-09-generic-binding-context.md)

- [2026-10-09: Checked transparent aliases](2026-10-09-type-alias-resolution.md)
- [2026-10-09: Ownership specialization evidence and generic-call diagnostics](2026-10-09-ownership-specialization-graph.md)
- [2026-09-17: QZI v10 ownership-artifact envelope](2026-09-17-qzi-v10-ownership-envelope.md)
- [2026-09-17: Source-call ownership-effect closure](2026-09-17-source-call-effect-closure.md)
- [2026-09-17: Canonical dense-container contracts](2026-09-17-canonical-dense-container-contracts.md)
- [2026-09-17: Checked dense-element address foundation](2026-09-17-checked-dense-element-address.md)
- [2026-09-16: Stateful child-process polling](2026-09-16-http-process-receivers.md)
- [2026-09-16: Nested contiguous-container destruction roots](2026-09-16-nested-container-destruction-roots.md)
- [2026-09-16: Constrained receiver-field returns](2026-09-16-constrained-receiver-field-returns.md)
- [2026-09-16: Reject unsafe owned Array reads](2026-09-16-reject-unsafe-owned-array-reads.md)
- [2026-09-16: Source-call reference capabilities](2026-09-16-source-call-reference-capabilities.md)
- [2026-09-15: Constrained structural field cleanup](2026-09-15-structural-field-cleanup.md)
- [2026-09-15: In-place collection cleanup](2026-09-15-collection-clear.md)
- [2026-09-15: Socket receiver capabilities](2026-09-15-socket-receiver-capabilities.md)
- [2026-09-15: In-place CString cleanup](2026-09-15-cstring-clear.md)
- [2026-09-15: In-place String cleanup](2026-09-15-string-clear.md)
- [2026-09-15: Partial-move safety guard](2026-09-15-partial-move-safety.md)
- [2026-09-15: Direct consuming receiver effects](2026-09-15-direct-consuming-receiver-effects.md)
- [2026-09-14: Borrowed enum discriminant matching](2026-09-14-borrowed-enum-discriminant-matching.md)
- [2026-09-14: PanicInfo receiver capabilities](2026-09-14-panic-info-receiver-capabilities.md)
- [2026-09-14: String receiver capabilities](2026-09-14-string-receiver-capabilities.md)
- [2026-09-14: Array receiver capabilities](2026-09-14-array-receiver-capabilities.md)
- [2026-09-14: Collection receiver capabilities](2026-09-14-collection-receiver-capabilities.md)
- [2026-09-14: File receiver capabilities](2026-09-14-file-receiver-capabilities.md)
- [2026-09-14: INI document receiver capabilities](2026-09-14-ini-document-receiver-capabilities.md)
- [2026-09-14: Dynamic-library receiver capabilities](2026-09-14-dynamic-library-receiver-capabilities.md)
- [2026-09-14: C-string receiver capabilities](2026-09-14-c-string-receiver-capabilities.md)
- [2026-09-14: Duration receiver capabilities](2026-09-14-duration-receiver-capabilities.md)
- [2026-09-14: Child receiver capabilities](2026-09-14-child-receiver-capabilities.md)
- [2026-09-14: Network value receiver capabilities](2026-09-14-network-value-receiver-capabilities.md)
- [2026-09-12: Full-width decimal integer literals](2026-09-12-full-u64-literals.md)
- [2026-09-12: Exact JSON container-depth limits](2026-09-12-json-depth-limits.md)
- [2026-09-12: Linux runtime-backed process support](2026-09-12-linux-process-runtime.md)
- [2026-09-12: Exclusive-reference foundation](2026-09-12-exclusive-reference-foundation.md)
- [2026-09-12: Whole-program ownership and QZI escape-analysis decision](2026-09-12-whole-program-ownership-decision.md)
- [2026-09-11: Loader-backed LSP cancellation](2026-09-11-lsp-loader-cancellation.md)
- [2026-09-11: Array backing-pointer accessor](2026-09-11-array-backing-pointer.md)
- [2026-09-11: Process contract status correction](2026-09-11-process-contract-status.md)
- [2026-09-11: LSP statement-boundary semantic cancellation](2026-09-11-lsp-statement-cancellation.md)
- [2026-09-11: Complete guarded match-arm diagnostic spans](2026-09-11-guarded-match-arm-spans.md)
- [2026-09-11: LSP text synchronization negotiation](2026-09-11-lsp-sync-negotiation.md)
- [2026-09-11: LSP semantic-loop cancellation](2026-09-11-lsp-semantic-loop-cancellation.md)
- [2026-09-11: LSP semantic-analysis cancellation](2026-09-11-lsp-semantic-cancellation.md)
- [2026-09-09: Numeric cast boundary](2026-09-09-numeric-cast-boundary.md)
- [2026-09-09: Tutorial API alignment](2026-09-09-tutorial-api-alignment.md)
- [2026-09-09: Compiler-checked tutorial fixtures](2026-09-09-tutorial-fixtures.md)
- [2026-09-09: Documentation verification](2026-09-09-documentation-verification.md)
- [2026-09-09: Loader-backed cross-file LSP references](2026-09-09-lsp-cross-file-references.md)
- [2026-09-09: Compiler-backed LSP type inlay hints](2026-09-09-lsp-inlay-hints.md)
- [2026-09-09: LSP unused-import quick fix](2026-09-09-lsp-unused-import-quickfix.md)
- [2026-09-09: Tutorial fence verification](2026-09-09-tutorial-fence-verification.md)
- [2026-09-09: Markdown fence verification](2026-09-09-markdown-fence-verification.md)
- [2026-09-09: LSP background compiler snapshots](2026-09-09-lsp-background-analysis.md)
- [2026-09-09: LSP workspace background indexing](2026-09-09-lsp-workspace-background-indexing.md)
- [2026-09-09: API reference surface alignment](2026-09-09-api-reference-surface-alignment.md)
- [2026-09-09: VS Code LSP lifecycle compatibility](2026-09-09-vscode-lsp-lifecycle.md)
- [2026-09-09: Editor grammar alignment](2026-09-09-editor-grammar-alignment.md)
- [2026-09-09: Thread join handle invalidation](2026-09-09-thread-join-handle-invalidation.md)
- [2026-09-09: Idempotent network socket close](2026-09-09-network-close-idempotence.md)
- [2026-09-10: Imported inherent-method dispatch](2026-09-10-imported-inherent-method-dispatch.md)
- [2026-09-10: Exact Windows file-handle sentinel](2026-09-10-file-handle-sentinel.md)
- [2026-09-10: Repeat-safe C-string release](2026-09-10-cstring-release.md)
- [2026-09-10: Repeat-safe owned string release](2026-09-10-string-release.md)
- [2026-09-10: Repeat-safe collection release](2026-09-10-collection-release.md)
- [2026-09-10: Generic owner release and dependency closure](2026-09-10-generic-owner-release.md)
- [2026-09-10: Repeat-safe Windows process-snapshot release](2026-09-10-process-snapshot-release.md)

Audience: language users and maintainers.

Every user-visible language, compiler, runtime, tooling, or standard-library
change must record motivation, compatibility impact, migration steps, and the
tests or examples establishing behavior.

- [Runtime `any` safety boundary](2026-08-29-runtime-any-safety.md)
- [Lexical shared-reference safety](2026-08-29-reference-safety.md)
- [Checked indexing](2026-08-29-checked-indexing.md)
- [Unsigned integer lowering](2026-08-29-unsigned-integer-lowering.md)
- [Affine closure environments](2026-08-29-closure-ownership.md)
- [Generic value-shape validation](2026-08-29-generic-value-shapes.md)
- [QZI historical golden fixtures and the v2 chunk-header fix](2026-08-30-qzi-golden-fixtures.md)
- [Value-layout recording and the remaining one-slot gates](2026-08-30-value-layout-recording.md)
- [Multi-slot internal ABI](2026-08-30-multi-slot-internal-abi.md)
- [Layout intrinsics and QZI v8](2026-08-30-layout-intrinsics.md)
- [LSP same-document navigation](2026-08-30-lsp-navigation.md)
- [Generic specialization closure](2026-08-30-generic-specialization-closure.md)
- [Native object metadata omission](2026-08-30-native-linker-metadata.md)
- [Reliable full-document LSP lifecycle](2026-08-31-lsp-document-lifecycle.md)
- [UTF-8 validation at file and socket text boundaries](2026-09-01-utf8-text-boundaries.md)
- [Serialization derive metadata](2026-09-01-serialization-derive-metadata.md)
- [Typed JSON codec foundation](2026-09-01-typed-json-codec.md)
- [Unicode-safe JSON string decoding](2026-09-01-json-string-decoding.md)
- [Bounded JSON object field lookup](2026-09-01-json-object-lookup.md)
- [Deterministic JSON object composition](2026-09-02-json-object-composition.md)
- [Portable current-process yield and process ID](2026-09-02-os-portability.md)
- [Linux TCP SIGPIPE handling (2026-09-02)](2026-09-02-net-sigpipe.md)
- [Custom panic-handler ABI validation](2026-09-02-panic-handler-abi.md)
- [Collections single-owner update semantics](2026-09-02-collections-single-owner.md)
- [Rejecting the unavailable `Deserialize` derive](2026-09-07-deserialize-derive-gate.md)
- [Incremental LSP text synchronization](2026-09-07-lsp-incremental-sync.md)
- [URL-targeted HTTP requests and numeric IPv4 routing](2026-09-07-http-url-routing.md)
- [Accurate cross-target native build labels](2026-09-07-target-progress-label.md)
- [Persistent local workspace symbols and relative definitions](2026-09-08-lsp-workspace-index.md)
- [Target-aware test discovery](2026-09-08-target-aware-test-discovery.md)
- [Loader-backed LSP definitions](2026-09-08-lsp-loader-definitions.md)
- [2026-09-10: Canonical documentation navigation](2026-09-10-canonical-documentation-navigation.md)
- [2026-09-10: Tutorial runtime-boundary guidance](2026-09-10-tutorial-runtime-boundaries.md)
- [2026-09-10: Build `-r` flag documentation correction](2026-09-10-build-run-flag.md)
- [2026-09-10: Process contract approval](2026-09-10-process-contract.md)
- [2026-11-26: A `free` hook no longer leaks the fields it leaves](2026-11-26-drop-hook-fields.md)
- [2026-11-27: Trait objects of types whose methods are never called directly](2026-11-27-uncalled-vtable-methods.md)
- [2026-11-27: Fixed arrays: nested indexing, owned elements, destruction](2026-11-27-fixed-array-fixes.md)
- [2026-11-27: Fixed arrays can be struct fields and variadic elements](2026-11-27-inline-array-fields.md)
- [2026-11-28: Multi-slot enum payloads, function values and raw pointers](2026-11-28-multi-slot-payloads-and-calls.md)
- [2026-11-28: `str` is `{ptr, len}`](2026-11-28-fat-str.md)
- [2026-11-29: Compile-time evaluation of `const`](2026-11-29-const-evaluation.md)
- [2026-11-29: `qz fmt` formats Quazi source](2026-11-29-formatter.md)
- [2026-11-29: Crash-hunt fixes](2026-11-29-crash-hunt-fixes.md)
- [2026-11-30: Constants in fixed-array lengths](2026-11-30-array-length-constants.md)
- [2026-11-30: Constant patterns, borrowed enum payloads and `Copy` enums](2026-11-30-patterns-and-copy-enums.md)
- [2026-11-30: `str` views without a terminating NUL](2026-11-30-str-views-without-nul.md)
- [2026-11-30: temporary loans end after more calls (D-031)](2026-11-30-effect-driven-loans.md)
- [2026-11-30: fixes from the bug hunt](2026-11-30-crash-hunt-fixes.md)
- [2026-11-30: owned text concatenation and operator traits (D-035)](2026-11-30-text-concatenation-and-operators.md)
- [2026-11-30: zero-copy string slices (D-034)](2026-11-30-zero-copy-slices.md)
- [2026-11-30: `str` views inside structs and enums (D-037 stage 1)](2026-11-30-aggregate-views.md)
- [2026-11-30: references in struct fields and enum payloads (D-037 stages 2a and 2b)](2026-11-30-reference-fields.md)
- [2026-12-01: reference results borrow only what they may hold; closure fixes](2026-12-01-unretained-arguments.md)
- [2026-12-06: `!` across the C boundary; `std = true` on x86_64-none; `&T!` reborrows; `qz fmt` options; no `any`](2026-12-06-ffi-never-and-freestanding-std.md)
- [2026-12-07: Moves inside loops along paths; loans end inside a statement; references in aggregate arguments; rebinding and returning local references; closures in fields; analysis scaling](2026-12-07-loop-moves-and-statement-loans.md)
- [2026-12-08: Closures with borrowed parameters and results; `if` expressions yielding references; QZI certificate fix](2026-12-08-closure-borrowed-signatures.md)
- [2026-12-09: Closure captures (`&T!`, holders, closures, fixed arrays), `fn` value moves and `match` results, `*r` of `Copy` values, `&a[i]`, type parameter and borrow soundness fixes](2026-12-09-borrow-holder-captures.md)
- [2026-12-13: Struct fields may hold fixed arrays of owning elements; disjoint element loans](2026-12-13-inline-owning-array-fields.md)
- [2026-12-13: Isolated panics: no double free on threads, no leaks in qoroutines](2026-12-13-isolated-panic-memory.md)
- [2026-12-13: A formatting tail is not a type context for its values](2026-12-13-format-tail-argument-context.md)
- [2026-12-13: Explicit receiver borrows; bounded `&Self!` receivers check live borrows](2026-12-13-explicit-receiver-borrows.md)
- [2026-12-13: Exclusive methods through references; move diagnostics](2026-12-13-receivers-through-references.md)
- [2026-12-13: Serialize on generic structs](2026-12-13-generic-serialize.md)
- [2026-12-13: Borrow precision: element views and copies through references](2026-12-13-borrow-precision.md)
- [2026-12-13: Unimported QZI dependencies link again](2026-12-13-unimported-qzi-dependency.md)
- [2026-12-13: Methods without `pub` are file-private](2026-12-13-method-visibility.md)
- [2026-12-13: `Array[T]` range slicing copies](2026-12-13-array-slicing.md)
- [2026-12-01: match arms use `:` (D-039)](2026-12-01-match-arm-colon.md)
- [2026-12-01: environment variables use the `QZ_` prefix](2026-12-01-environment-variables.md)
- [2026-12-01: modules of a QZI library can be imported](2026-12-01-qzi-module-imports.md)
- [2026-12-01: isolated panics destroy abandoned owners (D-041)](2026-12-01-isolated-panic-cleanup.md)
- [2026-11-30: references inside other types; nested braces in placeholders](2026-11-30-nested-references-and-placeholders.md)
- [2026-11-30: field-level loans (D-037 item 2)](2026-11-30-field-loans.md)
- [2026-11-30: moving and returning values that hold borrows (D-037 item 3)](2026-11-30-aggregate-transfers.md)
- [2026-11-30: borrows through `fn` values and `dyn` calls (D-037 item 4)](2026-11-30-indirect-borrows.md)
- [2026-11-30: borrows through QZI dependencies (D-037 item 5)](2026-11-30-qzi-borrows.md)
- [2026-11-30: values that cross threads (D-036)](2026-11-30-thread-transfer.md)
- [2026-12-13: Copy aggregates read out of containers get their own storage](2026-12-13-copy-element-reads.md)
- [2026-12-14: Fixed arrays of `Box[String]` release their elements fully](2026-12-14-array-element-destructors.md)
- [2026-12-14: Loops over arrays of `Copy` aggregates and over array references](2026-12-14-array-loops.md)
- [2026-12-14: Borrow-checker audit, round 1: soundness fixes](2026-12-14-borrow-audit-round-1.md)
- [2026-12-14: Fixed arrays of `Copy` elements are `Copy` (D-045)](2026-12-14-copy-arrays.md)
- [2026-12-14: A closure owns a copy of a captured `Copy` aggregate](2026-12-14-copy-captures.md)
- [2026-12-14: Generic inference over `[T]` parameters](2026-12-14-generic-slice-inference.md)
- [2026-12-14: Closures change captured `var`s (D-044)](2026-12-14-mutable-captures.md)
- [2026-12-14: Cleanup-pad inputs stay live at every call they cover](2026-12-14-pad-input-liveness.md)
- [2026-12-14: Pending array and produced `fn` arguments are destroyed on a panic](2026-12-14-pending-array-operands.md)
- [2026-12-14: Panics destroy values produced for a pending call in `qo` and closures](2026-12-14-pending-operand-cleanup.md)
- [2026-12-14: Unjoined qoroutines are released; `Copy` values through `qo` no longer leak](2026-12-14-qoroutine-detach.md)
- [2026-12-14: Elements of a fixed array reached through a reference](2026-12-14-referenced-array-elements.md)
- [2026-12-14: Returning an owned field directly](2026-12-14-returned-owned-fields.md)
- [2026-12-14: Zero-length fixed arrays](2026-12-14-zero-length-arrays.md)
- [2026-12-15: Borrow-checker audit, round 2: soundness fixes](2026-12-15-borrow-audit-round-2.md)
- [2026-12-15: Generic implementations reached through a trait bound: parameter layout](2026-12-15-bound-specialization-layout.md)
- [2026-12-15: Borrow-checker audit, round 3: soundness fixes](2026-12-15-borrow-audit-round-3.md)
- [2026-12-15: `ref` bindings in patterns (D-047)](2026-12-15-ref-bindings.md)
- [2026-12-15: Pending array and closure operands destroyed on a panic](2026-12-15-pending-operands-on-panic.md)
- [2026-12-16: Moving fixed-array elements by literal index (D-048)](2026-12-16-element-moves.md)
- [2026-12-16: `text[a:b]` copies; `text.view(a, b)` is the view (D-043, D-046)](2026-12-16-string-slices-copy.md)
- [2026-12-16: `a.view(i, j)` for fixed arrays and slices; slices are read-only](2026-12-16-array-views.md)
- [2026-12-20: Generic bodies are borrow-checked per specialization](2026-12-20-generic-borrow-specializations.md)
- [2026-12-20: Calls through bounds check arguments; `c[i]` uses `Index`](2026-12-20-bound-index-and-arguments.md)
- [2026-12-20: Fewer false borrow errors: by-value fields, `&str` and `fn`-value arguments, nested generics](2026-12-20-by-value-element-and-str-reference.md)
- [2026-12-20: Pure intrinsics and closed `fn`-value calls keep effects complete](2026-12-20-complete-effects-intrinsics-fn-values.md)
- [2026-12-20: Iterator loops: generic iterators, owned items, references](2026-12-20-iterator-loops.md)
- [2026-12-21: Returning a `ref` binding of `match &param.field`](2026-12-21-match-ref-return.md)
- [2026-12-21: Field-path view attribution](2026-12-21-field-path-origins.md)
- [2026-12-21: Fixed-array view elements](2026-12-21-fixed-array-view-elements.md)
- [2026-12-21: `[]` on a type without `Index`](2026-12-21-index-without-impl.md)
- [2026-12-21: Closures carry what a captured `&T!` reborrows](2026-12-21-closure-reborrow-capture.md)
- [2026-12-21: C18 re-audit round 3 fixes](2026-12-21-reaudit-round3.md)
