# Compiler status and history

Audience: maintainers and contributors. The [README](../README.md) keeps the
current task counts and readiness measures; this page keeps the detailed
status notes, the borrow-checker audit log and the port reports.

## Current status (2026-12-14)

Readiness is three separate measures (see the [README](../README.md#status)),
never one percentage.

- **Implementation:** the original compiler checklist is complete except
  the borrow-checker plan item
  ([D-038](decisions/borrow-checker-completion.md)): 52/54 items closed.
  Open: item 11 (full audit) and item 53 (remaining "not yet"
  diagnostics).
- **Verification:** every closed item has positive and negative
  regressions and passes the full suite (`cargo test --release` 1245,
  88 `scripts/check_*.py`, std `qz test` 111, std under valgrind 111).
  Native Windows (tiny11 VM): the linker and codec matrices, the whole std
  suite and every std target matrix. NetBSD VM: std 108/108.
- **Production-readiness blocker:** the borrow checker is not fully
  audited (D-038 item 11).

Borrow-checker audit, round 1 (2026-12-14): three independent reviewers ran
about 515 programs against moves and destruction, loans through calls,
closures, generics and threads, and aggregates and views. They found five
accepted unsafe programs; fixing false positives exposed two more older
holes. All seven are fixed with regressions
([change record](changes/2026-12-14-borrow-audit-round-1.md)). Several false
positives were fixed too; the remaining ones need new analyses (escape
analysis per parameter, dereference levels in borrow summaries,
per-element origins, partial moves out of captures and temporaries) and
are tracked as plan items.

Round 2 (2026-12-15): three reviewers probed generics, traits and `dyn`
values; `match`, patterns and closures; and the rules changed in round 1
(about 450 programs). Sixteen accepted unsafe or leaking programs are
fixed with regressions, among them moves in match guards, consuming
matches of structs and `String`s, struct patterns through references,
closures capturing match bindings, trait calls with unknown
implementations, views of by-value loop elements and hooked enums
([change record](changes/2026-12-15-borrow-audit-round-2.md)). Two
reviewers then probed these fixes (about 130 programs) and found nine
more, four of them regressions of the round (`?` on a place, parts of
hooked values, reference pattern parts, fresh scrutinee values, generic
struct patterns, generic trait bounds); all are fixed with regressions. Five false positives are
fixed (one partly); the open ones are plan items.

Round 3 (2026-12-15): three reviewers probed threads, `qo` and closures;
control flow, `?` and loops; and std containers and views (about 340
programs). They found five accepted unsafe or leaking program families and
five false positives
([change record](changes/2026-12-15-borrow-audit-round-3.md)). Fixed so
far: operands of interpolations and struct and fixed-array literals keep
what they read borrowed until the value is built; user iterator loops
destroy their items; a `?` in a match guard destroys the consumed
scrutinee; a closure's parameters may not cross a thread in its body nor
receive views of its own values. All five families are fixed with
regressions. The independent review of these fixes found one older
unsound store (a capability carried by `Option[&T!]` into a call result),
a leak of generic temporaries, and a false positive of the closure
store rule; all are fixed, as are a leak of interpolated temporaries and
the compile-time length of an interpolated literal. The false positives C20bh and C20bj are fixed;
C20bg, C20bi, C20bk, C20bn, C20bq and C20br are open plan
items.

String slices (D-043, D-046, 2026-12-16): `text[a:b]` returns an owned
`String`; the zero-copy view is `text.view(a, b)`
([change record](changes/2026-12-16-string-slices-copy.md)). `a.view(i, j)` of
local fixed arrays and slices is the zero-copy `[T]`
([change record](changes/2026-12-16-array-views.md)); slices are read-only
(writing through `[T]` changed an array lent as `&a`, older) and own
nothing. Its independent review found no unsafe program; two rejections of
safe programs it found are fixed. `Array[T].view` waits for the
maintainer (В53).

Focused audit of D-038 item 8 (C18, 2026-12-16): two reviewers probed
nested aggregates and generics, and closures, `dyn` and indirect calls
(about 330 programs). They found two accepted unsafe families, both fixed
with regressions in `scripts/check_borrow_audit.py`: a generic body could
return or store a value of its type parameter that borrowed its own local
once the parameter was instantiated with a view (`ret f(&s)` with
`U = str`); and a field or element moved out of a local lost what it held.
Two re-audits (2026-12-16, 2026-12-20; about 60 more probes) showed that
heuristics on the template were unsound or over-strict, so generic bodies
are now also borrow-checked for each concrete specialization whose type
arguments may hold views (prelude containers excepted). False positives
are open plan items (C20ca-C20cf).

Fixed-array element moves (D-048, 2026-12-16): an element of a local
array moves out by an integer literal index like a field
([change record](changes/2026-12-16-element-moves.md)). The independent
review found that `match a[0]` and `a[0]?` freed the element twice, and
that an arm ending in `place?` leaked the place of the arm not taken
(also for fields, older); both are fixed with regressions
(`scripts/check_element_moves.py`).

## Borrow-checker audit log

The verification notes the README carried until 2026-12-23, kept whole
(newest items at the end):

- Every closed item has positive and negative regressions and passed the full suite (`cargo test`, `scripts/check_*.py`, std tests and valgrind)
- The independent borrow-checker audit (item 11) is in progress: round 1 done (seven unsafe programs found and fixed), round 2 done (twenty-five unsafe or leaking programs found and fixed, nine of them by the review of the round's fixes; some false positives open), round 3 done (five unsafe or leaking program families found and fixed; its independent review found three more, fixed; false positives open)
- `ref` pattern bindings (D-047) reviewed independently, three unsafe forms found and fixed
- Fixed-array element moves (D-048) reviewed independently, two unsafe forms found and fixed
- Focused audit of item 8 (nested aggregates, generics, closures, `dyn`, indirect calls) found two unsafe families, fixed, re-audit pending
- The review of per-specialization result retention found two older unsafe forms (overloaded `Index` results, generic parameters named like types), fixed
- Full verification of the inert-call precision change (C20f) exposed one older unsafe form (a `ref` binding of a reference parameter stored into another parameter), fixed
- User `@intrinsic` declarations must be `unsafe fn` and an `unsafe fn` is no longer a safe `fn` value (two ways to free live memory from safe code, reviewed)
- False-positive fixes of 2026-12-22 (reference-slot precision, `*pp` writes, generic wrappers, format calls) were each reviewed independently, and the reviews found three unsafe forms in them (slices of `&&T`, slot writes in loops, slot writes through a merged pointer), fixed before commit
- The C18 re-audit of item 8 (seven rounds) found two unsafe families (stores through `&r!` into a reference variable's own slot; values rebound later in a loop body, pre-existing), fixed, last round clean
- A fresh independent re-audit found one more pre-existing unsafe family (loans ended before a `break`/`continue` edge), fixed, its follow-up round clean
- A second fresh re-audit (~100 programs) found no hole, closing item 8
- Evaluating `qo` arguments in the spawning context (C20h) was reviewed in four rounds, which found and got fixed a writable hidden argument name (a D-036 bypass), borrows lost through a bound closure (use after free) and a leak
- Testing it exposed an older unsafe form (closures sharing a captured `Copy` match binding), fixed separately
- `void` assignment match arms (C20bi) were reviewed in two rounds, which found no unsafe program it accepts and exposed an older unsafe form (`void` call arguments, C20ea)
- C20ea (`void` arguments and zero-sized elements, QZI format 21) was reviewed in two rounds, which found and got fixed four more zero-sized storage paths and exposed an older double free through `dyn` calls (C20eb, fixed and reviewed by a three-lens workflow that found no unsafe program)
- Evaluating call arguments in written order, named ones included (C20dz), was reviewed in two rounds: round 1 found the variadic, named-tail and format-method paths still in declared order (use after free), fixed
- Round 2 found no defect in it and exposed two older unsafe format forms (C20ed open)
- C20ec (format values run in written order, and values no `{}` takes are evaluated) was reviewed by a cloud review that found two regressions, fixed: `void` arguments of format methods and forwarded tails without a `{}`
- Testing C20ec exposed two older unsafe format forms (C20ef: a closure placeholder changing a copy of a capture; a `Display` value shown after a later argument changed or freed it), fixed and reviewed in fourteen rounds (the last found nothing caused by the fix), which found false rejections, a register-budget regression, a leak on an isolated panic and older copy-changing closure forms, all fixed, and older defects (C20eg, C20eh, C20ei, C20ej, C20ek, C20el, C20em, C20eo, C20ep, C20eq, C20er, C20es, C20et, C20eu, C20ew, C20ex open; C20ev fixed: a function value keeps every reference of its signature and references do not cast, reviewed in seven rounds, which found reference and aggregate casts that added `!`, reinterpreted values or hid loans, `str`-view and type-parameter layouts and alias-typed C function pointer casts, all fixed, and older holes C20ez, C20fa, C20fb, C20fc and the for-each defect C20fd, open; C20en fixed: a trait implementation must keep every `&T`/`&T!` of the trait exactly, reviewed in three rounds, which found function-typed parameters, both-way type arguments and `&str!` results, all fixed, and the older `&str!` to `&str` conversion C20ey, open)
- C20fa (2026-12-23): a C function pointer inside a type argument no longer converts to a Quazi `fn` value (`Option[CB]` for `Option[fn(i64) i64]` made a safe call jump to an invalid address); fixed and reviewed (135 probes, nothing caused by the fix), which found the older holes C20fe and C20ff
- C20ff (2026-12-23): integers no longer convert implicitly to a `@repr(C)` callback (`take(n)` with `n: u64 = 99` jumped to 0x63 in an `unsafe` call); only the literal `0` is the null callback, also in arms, elements and `[0, 0]` tables, and a callback compares only with a callback or `0`; reviewed in four rounds (720+ probes), which found null-arm, comparison-oracle and reference forms caused by the fix, all fixed, and older defects (C20fg, C20fh, C20fi, C20fj, C20fk, open)
- C20ey (2026-12-23): an exclusive `&str!` lent as a shared `&str` (arguments, returns, bindings, fields, elements, payloads, generic `T = str`) now loads the two-slot view instead of passing the variable's address (uninitialised reads, SIGILL); a diverging element or payload of a shared reference into an exclusive slot is S01/S08, and a generic qualified constructor checks its reference payloads; reviewed in seven rounds (900+ probes), whose caused findings were fixed or reverted (review 7: typing a constructor by its payloads let unsafe programs through and was removed), and which found older defects (C20fl-C20fx, C20ga, open)
- C20fk (2026-12-23): the operands of a user `[]` (`impl Index[I, E]`) are checked against `index`'s parameters (an integer became a callback, a `u64` was read as a `String` handle) and their count; `[]` assignment is S07 for an `Index` type and a `str`, and a user `[]` through two references is S04; reviewed in three rounds, whose caused findings were fixed, and which found older defects (C20fq, C20fr, C20gb, C20gc, open)
- C20fc (2026-12-23): fixed arrays of trait objects convert each concrete element of an array literal per element (lengths match; non-literal concrete arrays are S01), `types_compatible` is one-way (`Named` -> `Dyn`), array elements and `if`/`match` arms after a trait object convert per value, and closures returning `[dyn T; N]` convert their body; reviewed, exposing older defects C20gg and C20gh
- C20ei (2026-12-23, reopened the same day): copying a bare `match` binding of a `Copy` aggregate place into a shell the arm frees left a yielded part (`(match w { e: e.a }).later()`) or a reference out of the binding dangling (batch 1 review), and keeping the place borrowed for the arm rejected safe programs (`match arr.get_ref(0) { e: arr.push(e), }`) while missing a local reference scrutinee; only the hoisted `qo` argument is copied now, and the hole stays open. The reviews exposed older defects C20gi, C20gj, C20gk and C20gl
- Batch 1 review fixes (2026-12-23): an `if` or `match` of integer literal values in parentheses beside a float (`(if c { 1 } else { 4 }) * 0.25`) is a float again (it did integer arithmetic on float bits after C20fq), and a type parameter specialized with a reference (`T = &K`) that would become an owned `dyn` is a compile error (it crashed after C20fc and C20fe)
- Batch 3 (2026-12-24): C20gd (a `free` hook declared for some type arguments, also through an alias, is S14: it ran for every instance), C20ge (`for` takes `has_next`/`next` only from an impl covering the iterator's type arguments, and types the item by the impl's binders), C20fg (`...xs: CB` is a slice: `xs[i]`, `xs.len()`, `xs[0] == 0`), C20gf and C20gm (an integer literal as or beside a bare type parameter, and `==`, arithmetic or ordering mixing integer and float operands, are checked per specialization: an integer `T` it fits, the null `0` for a pointer or callback `T`, an error otherwise; a method of a partly concrete impl checks its own binder); reviewed once (297 probes), the two false rejections and older routes it found fixed, older defects C20gp-C20gu recorded
- C20fl (2026-12-23): generic calls whose type parameters are not inferred are rejected with S08 instead of calling unspecialized templates; inference works through fixed-array elements and raw pointers, static and module-qualified calls validate explicit type argument counts and bind remaining parameters from the declared result type, and codegen uses the analyzer's recorded type arguments; reviewed in three rounds, exposing older defects C20fs, C20ft, C20fu and C20fv
- C20fe (2026-12-23): `dyn Trait` conversions and trait/generic-trait bounds match against each impl's recorded target and binders rather than the bare type name (`W[String]` no longer converts to `dyn Run` through `impl Run for W[i64]`); bound arguments behind references check the referenced type and request bound method specializations; reviewed in three rounds, exposing older defects C20gd and C20ge
- C20fq (2026-12-23): integer literals in float slots (bindings, returns, arguments, assignments, fields, groups, negated/constant-folded expressions, `if`/`match` arms, literal arrays including nested float arrays, and binary operands beside floats or `&f64`) take the float type and emit float constants; non-literal integer values and integer arrays (`[i32; N]` for `[f64; N]`) are S01/S08 and literal arrays check lengths at every level; reviewed in two rounds (90 Valgrind probes in round 2, 0 caused findings), exposing older defect C20gf
- C20fb (2026-12-23): `match`, `if` and array literals whose first arm or element diverges (`!`) now take their type from the first non-diverging arm or element instead of staying `!` (which converted to any type), preserving null-beside-callback, float-after-literal and exclusive-`&str!` lending; reviewed (34 Valgrind probes, 0 caused findings)
- C20ew (2026-12-23): named arguments of type-qualified calls (`Type.f(name=value)` and explicit-receiver `Type.m(&w, name=value)`) are validated (unknown/duplicate/positional conflicts with `receiver_offset`), contextually typed with `receiver_offset`, and type-checked against their parameter slots; reviewed (44 Valgrind probes, `receiver_offset` contextual-typing finding fixed and re-verified)
- C20er (2026-12-24): a bare `match` binding through a reference now requires a `Copy` referent (or an exclusive `&T!` reborrow through an exclusive `&(&T!)!`), rejecting copies of non-`Copy` values and loading `&T!` out of shared `&&T!` with S10 (non-`Copy` referents use `ref p`); reviewed (43 Valgrind probes, 0 caused findings)
- Batch 1 review fixes (2026-12-23): parenthesized float literal values, a `T = &K` argument becoming an owned `dyn`, and the C20ei copy use-after-frees fixed; C20ei reopened for the `qo` argument copy
- Batch 3 (2026-12-24): C20gd (a consuming `free` of an impl for other type arguments), C20ge (`for` through such an impl), C20fg (`...xs: CB` as a slice), C20gf and C20gm (integer literals beside a type parameter checked per specialization); reviewed once (297 probes), older defects C20gp-C20gu recorded
- Batch 4 (2026-12-24): C20et (a consumed `Copy` assignment value or place is a copy owned once), C20eq (fields through references to references), C20eu (exclusive access through a shared level of a reference chain, also held in a field), C20es (a reference type argument stands in for its referent only through borrowing methods that name `Self` nowhere else; further levels are loaded and methods resolved below them; raw pointers satisfy no bound; a trait impl for a reference is S14); reviewed in three rounds (~950 probes), the caused defects fixed, older defects C20gw-C20hb recorded
- Batch 5 (2026-12-24): C20ej/C20ek (`Display` variadics with fixed parameters after the template and generic `Display` variadic functions/methods format through one call path, including out-of-order named arguments with `?`), C20fo (forwarding non-text spreads into `...: Display` is S08), C20fn (`&&str!`/`&str!`/`&&str` display values load the full view chain), C20ed (`Display` tail texts borrow the call's frame buffer without rejecting local `join` containers), C20fp (owned user-index operands move into `index`), C20gk (`match` arms cannot lend their own by-value bindings through calls or aggregate references), C20gj (guards keep the matched place shared-borrowed), C20hb (raw pointers behind references satisfy no trait bound); reviewed in three rounds (including 153-probe independent verification review, 0 caused findings), `cargo test` 1262, scripts 88/88, std 111 + valgrind 111, audit 511/173 valgrind
- Batch 6 (2026-12-24): C20gz (writes through `&[T]!` are S07 except through a non-rebindable `#variadic_buffer_reference` bound from `&items!`; direct variadic overwrite and `*p = ...` on `&[T]!` are S07), C20fs/C20fy (qualified generic enum constructors infer from payloads or expected context including `ArrayLit` or report S14; `Option.None`/`Result.Ok`/`Result.Err` without context carry `<error>` like unqualified forms), C20fw (generic qualified constructors check every payload against its field), C20ft (generic functions as `fn`/`CFn` values are S06), C20gx (`?` on `Copy` operands reads in place and copies `Copy`-aggregate payloads on both success and `Err` paths); reviewed in three rounds (83 Valgrind probes, 0 caused findings, exposing pre-existing generic-smuggling hole C20hl), `cargo test` 1263, scripts 88/88, std 111 + valgrind 111, audit 530/176 valgrind
- Batches 7-9 (2026-12-27): value conversions and casts in generic bodies are checked per specialization (C20gp, C20ez, `value_sites.rs`); shared `str` chains and `&T!` reads load the view (C20gw, C20fx); a match scrutinee is typed without the enclosing expected type (C20ga); forwarded `Display` tails lend their buffer (C20hc); guards freeze every place a scrutinee reaches (C20hd); `&items!` cannot be stored (C20hl); `match` bindings of `Copy` aggregates own a copy for the full expression (C20ei, C20gi); references and closures out of a `Copy` receiver borrow it (C20ho, C20ht); `if`/`match` receivers lend the places they yield (C20hp); user `[]` results and parts of temporaries have one owner (C20go, C20he, C20hq, C20hu); literal arms and elements are range-checked (C20gb). Batch 7 reviewed once (374 probes), batches 8-9 in two rounds (541 probes, caused defects fixed, all probes rerun); `cargo test` 1263, scripts 88/88, std 111 + valgrind 111, audit 565/204 valgrind. New items C20hm, C20hn, C20hr, C20hs
- Batches 10-11 (2026-12-27): methods and static calls of impls for concrete, partly concrete or reordered targets resolve their callees, instances and bounds (C20gq, C20gr, C20gs, C20hh, C20hw); variadic trait implementations, unknown slice methods and named arguments through a bound are errors (C20fr, C20gt, C20ex); a temporary trait object lives to the end of the full expression, `match` receivers lend or own per arm (C20gg, C20hv, C20hx); an assignment has its target's type (C20hy); loops over `&[T]` run (C20fd); `{expr}` is checked like `{}` (C20fh, C20eh); integers and `bool` do not unify (C20fi); closures change loop variables and, in loop headers, outer ones (C20eo, C20ep, C20em); a changed loop variable of a `Copy` aggregate owns a copy (C20hz). C20eg, C20fj and C20fz were already fixed and got regressions. Four review rounds; `cargo test` 1263, scripts 88/88 (the LSP time limit alone), std 111 + valgrind 111, audit 579/245 valgrind. Open leaks and new items: C20ia-C20ih
- Batches 12-13 (2026-12-28): method receivers that are a `match` or `if` own what an arm takes out of a pattern or builds, and lend named locals (C20ia, C20ib); unit variants read in place are freed (C20el); user `Display` works through type parameters, `T: Display` bounds and generic impls (C20ic); impls for aliases (C20ie), loops over slices of `Copy` elements (C20if), S14 for impls of arrays and slices (C20id). The reviews found and closed memory errors: a generic body called a method whose impl does not cover the instance (C20ik, partly a batch 10 regression), and an arm yielded a part of a value with a `free` hook (C20il). C20ee, C20fv and C20gu no longer reproduced and got regressions; C20ig is by design. Five review rounds; `cargo test` 1263, scripts 88/88 (the LSP time limit alone, the linker matrix after a failed git fetch), std 111 + valgrind 111, audit 593/271 valgrind. New open items: C20ii, C20ij, C20im
- Batch 14 (2026-12-28): fields, elements, format values, scrutinees and `?` operands that are a `match` or `if` own what an arm takes out of a pattern or builds, and unit variants and raw storage read by a `match` are freed (C20ii, C20gl); `a[i]` resolves impls for concrete instances in generic bodies (C20im); any integer indexes through a `C: Index[usize, ..]` bound (C20gc); `String` satisfies `T: Display` (C20ij); an assignment behind a call or `match` that yields `&T!` destroys the replaced value (C20ip). The reviews found a double free caused by the batch, fixed before the commit, and older holes, closed: arms yielding a `Copy` part of a value destroyed with the arm (C20in) and assignments changing a `const` through a `match`, an array element or a cast (C20io, S07 now). Two review rounds; `cargo test` 1263, scripts 88/88 (the LSP time limit alone), std 111 + valgrind 111, audit 605/324 valgrind. New open items: C20iq-C20iv
- Batches 15-17 (2026-12-28): false rejections closed. A user alias may share its name with a type parameter of std (C20hm); integer literals are the value of a closure declared `f64` (C20gn); `...: Display` methods and functions of a type accept what the free functions do (C20hf); `"{d}"` shows a `dyn Display` (C20it); `(*r).field` reaches into the referent (C20iq); a type parameter indexes through a bound (C20ir); arguments are typed from the type expected of the call's result, and each part of an expression sees only its own expected type (C20hn); methods are reached through several references (C20ha); mixed concrete elements and arms become the expected `dyn` one by one (C20gh); `x as T` of an owned `x: T` and parts of a local move with what they hold (C20iv, C20iy); a user `index` returning a value borrows nothing of the container (C20is); inference sees through aliases and takes the declared type in module-qualified calls (C20fu); generic functions over `&T!` store only `T` values (C20fm). Nested scrutinees and branching recursive specializations compile in under a second instead of minutes (C20ih), and a `match` of 120 arms or an array literal of 60 owned elements fits the register limit (C20hs). Older holes and leaks, closed: a write to a field or element that the type does not have (C20iw, S04 now; also C20iu), integer literals in array literals for a type parameter (C20ix), named arguments through a `fn` value (C20jb, S09 now), a `free` hook that panics during an assignment or `?` (C20jc), a view stored from one variable into another by a call (C20jh, use after free), a value converted to `dyn` before an early return (C20iz) and a returned `Copy` field (C20ja). Three independent reviews; the last one found no defect in the batches themselves but three older holes, still open (C20jk, C20jl, C20jm), two leaks and three false rejections (C20jn to C20jr). `cargo test` 1263, scripts 88/88 (the LSP time limit alone), std 111 + valgrind 111, audit 690/492 valgrind.
- Batch 18 (2026-12-28): the three holes of the previous review closed. A call result that refers to an element of a fixed array borrows the array (C20jk); a reference argument that is grouped, cast or read out of a temporary keeps its loan, shared or exclusive, also while later operands run (C20jl); an integer literal beside `&`, `|` or `^` takes the type of the other operand and must fit it, and two widths give the wider type (C20jm: `u8 | u32` is a `u32` now and needs `as u8`). Also closed: the leak of `const x = w.t?` (C20jn), named arguments in string placeholders (C20jd), generic swaps through `&str` (C20je), messages about casts in closures and trait methods behind `&&T` (C20jf), reads through an alias of a reference (C20ji). Three independent reviewers (loans, integers, code generation; about 5,700 programs) found eight regressions in the first version, all fixed or, for sibling elements of a field array, documented, and 24 older defects: 13 holes, 2 leaks, 9 false rejections or wrong diagnostics (C20js-C20kp, open). `cargo test` 1263, scripts 88/88 (the LSP time limit is met or missed with the load of the machine, by the previous build too), std 111 + valgrind 111, audit 759/536 valgrind.
- Batches 19-20 (2026-12-29): the thirteen holes of the batch 18 review closed, seven in memory (method calls on elements of fixed arrays, references stored through a parameter, returned from an argument, given by an assignment or a user `Index`, `?` on a part of a temporary; C20js-C20jy) and six in integers (C20kb-C20kg: arms, array elements, literals beside another type, literal shifts, range loops, constants through an alias), two leaks (C20jz, C20ka) and eight false rejections or diagnostics (C20jp, C20ki-C20ko). Integers: a literal takes the type of the value beside it and must fit it; a shift of literals takes the type of its use. Three review rounds found eight more older defects, now closed (C20kq-C20kw, C20ln): methods with type parameters of their own escaped the borrow checker, a shared binding of an exclusive result borrowed nothing, an assigned array element did not keep its owner, `for` over views of a temporary, a moved owner of a chosen receiver, C struct copies and constants beyond 64 bits, dropped arithmetic that must panic, inexact literals. Open findings: C20kx-C20lo, three of them holes (C20lg, C20lk, C20ll). `cargo test` 1267, scripts 89/89 (the two time limits, LSP and analysis scaling, only when run alone), std 111 + valgrind 111, audit 939/773 valgrind.
- Batch 21 (2026-12-29): the maintainer answers of 2026-12-29 (struct literal
  fields run as written, the template is the `str` parameter directly before
  `...args: Display`, `+ - * / %` give the wider type: D-049 to D-051); the
  place of an assignment and the receiver of an exclusive method are found
  after the value and the arguments (D-052); generic struct literals take their
  type arguments in any order of the fields; aliases of structs in literals are
  checked; destructors of mutually recursive types; references rebound beside
  their readers and in loops are S10. Verified: `cargo test` 1268, scripts
  89/89, std 111 and valgrind 111, borrow audit 1062 rejected / 917 exact.
- Batch 22 (2026-12-30): fewer false rejections (generic drop hooks, `str`
  fields read through references, stores under an `if`, builder methods,
  containers of the own type, choices of literals in closure bodies and trait
  object payloads); a view stored beside its owner through a reference is S10;
  the borrow checker's questions about types share one walk that also sees the
  payloads of `Result`, in linear time. Verified: `cargo test` 1268, scripts
  89/89, std 111 and valgrind 111, borrow audit 1165 rejected / 999 exact.
- Batch 23 (2026-12-30): the empty literal `[]` is a `[T; 0]` and no longer
  passes for a value of any type; an expression without a type is S14; an arm
  cannot yield a closure over its own binding; arms may return another
  argument of a call on their binding; fields can be assigned beside moved
  ones; built-in methods of other types are S04. Verified: `cargo test` 1268,
  scripts 89/89, std 111 and valgrind 111, borrow audit 1236 rejected /
  1045 exact.
- Batch 24 (2026-12-30): arms and list elements complete each other's open
  `Option` and `Result` types in any order; types named in placeholders must
  be visible; no second message follows an untyped receiver. The review found
  six older holes, open in the plan (C20mz to C20nd, C20ng). Verified: `cargo test`
  1268, scripts 89/89, std 111 and valgrind 111, borrow audit 1304
  rejected / 1083 exact.
- Batch 25 (2026-12-30): the six holes of batch 24 and those that its two
  reviews found (C20nk, C20nr, C20ns) are closed. A callee that stores what a
  holder holds through a reference of the same holder tells its callers (also
  from a compiled package, and for the implicit calls of `to_string` and
  `index`); a value cannot end up with a view of itself through a call, a
  temporary, a variable or an arm; `&line!` of a text variable refers to the
  variable. Functions that only print or measure a text no longer keep its
  owner borrowed. Verified: `cargo test` 1268, scripts 89/89, std 111 and
  valgrind 111, borrow audit 1486 rejected / 1178 exact. Open: C20nv (hole),
  C20nw (a false rejection that this batch introduced).

## History (checkpoint notes, oldest last)

D-038 item 9 (moves, partial moves, reinitialization, reborrows, branches,
loops, drops) is complete since 2026-12-07: moves inside loops are checked
along paths (`scripts/check_loop_moves.py`), loans end inside a statement
after their holders' last use, and references inside aggregate arguments
keep their owners borrowed through a reference result (that closed an
accepted unsafe program). Two read-only reviews: about 70 loop programs
found no hole; one hole in the in-statement release (a pending operand's
borrow of the same root) was fixed with regressions. With the borrow
checker at 8/11 the plan is 99.2% complete.

Revalidated on 2026-10-25 for the
[declaration-type context prerequisite](changes/2026-10-24-declaration-type-context.md) and
[runtime String checkpoint](changes/2026-10-23-runtime-string-abi.md), using the
[requirement checklist](audits/2026-10-20-readme-plan-checklist.md).
All 1012 tests pass, including the 60 contained-LSP tests. Owned-string operations
now require the selected runtime declaration and checked data offset. Full import
paths, aliases and concrete formatting arguments are checked; 25 invalid programs
are rejected by check/native/QZI/COFF. Real String comparisons, references,
formatting, parse and custom runtime layouts pass native/source-removed QZI/COFF.
Runtime-root/cache switches execute the selected code. Earlier operator, power,
ELF stack, ownership/control and artifact runners pass. The installed release
passes the String/cache runner. Quazifetch builds/runs without S10 and reports
Linux used RAM from `MemAvailable`; six isolated STD memory tests pass.
Stored signatures, fields, payloads and trait methods now preserve defining-source
types; imported copies inherit those records. Alias formals have private identities
that prevent collisions with imported nominal names, while symbols retain readable
parameters. The declaration runner rejects invalid trait implementations in all
four modes and executes qualified/generic/alias signatures natively and from QZI
with all fixture source files removed. Windows COFF emission also passes.
Type names now resolve per source file: unknown types, unimported types and
another file's private namespace aliases fail with S04 in every source position
([change record](changes/2026-11-08-source-type-visibility.md)).
Every `std` module now passes ownership analysis: examples 26 (HTTP) and 31 (UDP)
build and run end to end after retention, diverging-branch move and module-local
call fixes ([change record](changes/2026-11-08-std-net-ownership.md)).
Functions may end with a tail value and `if` with `else` is an expression
([D-017](decisions/expression-oriented-blocks.md)); both are parsed into
the existing `ret`/`match` forms and pass native, source-removed QZI and COFF runs.
QZC34 rebuilds older source caches; QZI14 remains Unverified. Numeric coercion/normalization, effects,
recursive destruction and artifact certification remain open. Ownership stays
9/16; LSP stays 16/20. The plan rubric has 32 items and 75 requirements.
Statuses and percentages are refreshed before committing.
A read-only method receiver no longer keeps a temporary argument borrow alive
after the call statement. A live reference result still keeps its source
borrowed. This corrects loan tracking within the existing ownership milestone.
[D-031](decisions/effect-driven-loans.md) extends the temporary-loan rule to
statically dispatched methods, module-path calls and certified QZI functions,
and checks views stored through exclusive reference arguments. With a
safety rule now driven by them, the remaining Ownership requirements
"Transitive fixed-point call-effect solver" and "Verified QZI-only ownership
certificates" are credited (Ownership 16/16; plan 98.9%, remaining 0.3%:
the built-in linker's native Windows matrix). The same day the maintainer
required D-014 to be completed
([D-037](decisions/d014-completion.md)): five requirements were added
(borrowed values in structs and enums, field-level provenance, aggregate
moves and returns, borrows through indirect calls, certificates for them),
so Ownership is 16/21 and the plan 98.9% (remaining 1.1%).
D-037 progress: stage 1 (`str` views in aggregates), stage 2a (shared `&T`
fields and payloads) and stage 2b (exclusive `&T!` fields and payloads, with
interprocedural exclusive-capture summaries) are done, so the first D-037
requirement is credited: Ownership 17/21, plan 99.1% (remaining 0.9%).
D-037 item 2 (field-level provenance) followed: references inside
`Option`/`Array`/generic holders, field-level loans and origins (references,
`str` views and method receivers on a field borrow only that field):
Ownership 18/21, plan 99.2% (remaining 0.8%).
D-037 item 3 (aggregates holding borrows moved, assigned, stored and
returned) is credited after a 74-transfer audit matrix and review fixes
(`if`/`match` arms, temporary scrutinees and consumed receivers carry
exclusive capabilities): Ownership 19/21, plan 99.4% (remaining 0.6%).
D-037 item 4 (borrows through `dyn`, closures and `fn` values) is credited:
closed `fn`-value and `dyn` calls compose their targets' retention, store
and exclusive-capture summaries; trait objects are owners and view holders;
closures cannot carry borrows (rejected). Programs using std are now
recognized as closed. Ownership 20/21, plan 99.5% (remaining 0.5%).
D-037 item 5 (QZI certificates covering items 1-4) is credited: ownership
schema 3 adds direct store/return subsets, the bytecode verifier models
frame registers reached through `Lea`, and QZI callees get borrow summaries
(retention, stores into `&T!` holders, exclusive captures) derived from
their verified records. D-037 is complete: Ownership 21/21, plan 99.7%
(remaining 0.3%: the built-in linker's native Windows matrix).
The [source ownership graph](internals/source-control-flow.md) records
ordinary direct invocation after evaluating arguments in declaration order.
Propagation can skip later arguments and the invocation.
Functions and closures keep their call identity when an enum variant has the
same name. QZC36 rebuilds older cached calls.
Layout intrinsics use their resolved declaration. QZC37 rebuilds calls to
ordinary functions named `size_of` or `align_of`.
Only the prelude-selected `panic` receives hidden file and line arguments.
QZC38 rebuilds calls to other functions named `panic`.
`@serde` names wire keys for fields and enum variants (В27Б): `"*:key"` for
every format, `"json:key"` for one, also under `@derive(Serialize,
Deserialize)`; it replaces `@tag`. QZC39 rebuilds derived codecs.
A program without `main` compiles only concrete callables, so a missing
entry point is reported instead of a generic-template layout error.
QZI format 18 gives trait objects a destroy word, so a `dyn Trait` destroys
its value; format 17 asks for a rebuild and QZC41 invalidates caches.
A `&Concrete` call argument converts to `&dyn Trait` (a borrowed trait
object released after the call) and a value of a bounded type parameter
`T: Trait` converts to `dyn Trait` (В34А); each generic-type instantiation
has its own vtable, and QZC42 invalidates caches.
Raw pointers distinguish access like references (D-027): `*T` reads, `*T!`
reads and writes; only the literal `0` converts to a pointer.
QZI format 17 introduced the D-014 ownership certificate: one record of bytecode
parameter effects per function body (reads, writes through references,
returned and stored slots, unknown uses), closed over direct calls. Readers
recompute and compare it; format 16 asks for a rebuild. QZC40 invalidates
older caches. Verified records of QZI dependencies give their callables
source parameter effects that compose into callers (global writes are
assumed); safety decisions do not consume these effects yet.
QZI builds compile once for every supported target: one load, one analysis
and one bytecode pass produce the format-17 artifact directly, without
per-target builds or a merge ([contract](internals/qzi.md)).
The success summary identifies the artifact as `QZI`, and a failed build names
what is missing on which target and preserves any previous output.
`--qzi` is the long form of `-i`. The older `--bytecode` flag is accepted as
an alias.
Bytecode lowering carries symbolic calls until function-table binding.
Incremental rebuilds regenerate recursive destructor helpers with their callers.
QZI aliases preserve conditional bodies and interfaces. A dependency whose
interface differs per target is read as one interface with `@cfg`
declarations.
Specialized method calls keep their concrete dependencies live, including helpers
that need the concrete element layout to lower `size_of[T]()`.
An argument such as `Some(42)` can infer the generic parameter of a declared
`Option[T]` function or method parameter. Explicit type arguments still
determine the payload's expected type.
The prelude provides a shared `Hash` and `Eq` contract for generic keys.
`Array.empty` and `Array.try_reserve` support fallible storage growth and
preserve live elements when a reservation fails.
Owned variadic temporaries transfer to consuming callees after argument
evaluation. `Array.from` preserves the elements from owned expressions.
Fixed-array references now index both stack arrays and heap-backed elements
correctly. QZC35 rebuilds older cache entries that compiled the previous
reference representation.
On 2026-11-10 LSP reached 17/20: loader-backed navigation snapshots are
cached while their inputs are unchanged and `scripts/check_lsp_performance.py`
enforces measured latency targets (cold 150 ms, warm 0.6 ms in release).
LSP 18/20: a document that does not parse keeps hover, completion, signature
help and definition through a recovered analysis of its unbroken regions.
LSP 19/20: a real Neovim client checks incremental UTF-16 edits beside
non-BMP text, diagnostic/hover positions and formatting against `qz fmt`.
LSP 20/20 (2026-11-25): Zed runs the extension without a GPU (Xvfb and
software Vulkan) and its hover, definition and completion requests are
answered (`../zed-quazi/tests/runtime-smoke.py`), as Helix's already were.
Numeric `as` now converts between integers and floats with Rust's rounding
and saturation rules, and narrowing integer casts truncate at run time
([change record](changes/2026-11-10-numeric-casts.md)); this strengthens
correctness without completing another checklist requirement. Integer
arithmetic is now checked ([D-022](decisions/checked-integer-arithmetic.md)):
overflow panics, constant overflow and out-of-range literals are compile
errors, and `wrapping_*` methods wrap explicitly. On 2026-11-15 unbounded
recursion also reports a stack overflow instead of a bare SIGSEGV.
The declaration-context prerequisite completes no additional checklist requirement,
so completion was 75.4% after that removal; native atomics and `qz doc` then raised it to 81.7%.
Each item has equal weight; its percentage is implemented requirements
divided by listed requirements. The overall percentage averages those
fractions before rounding. Pending or failing requirements receive no
credit. These figures measure checklist coverage, not remaining effort
or production readiness.

## NetBSD 11.0 port (experimental)

Native x86-64 NetBSD 11.0 builds are supported via the built-in ELF linker
(`libc.so.12`) or an external linker when native dependencies require one.
On an actual NetBSD 11.0/amd64 host, the 2026-11-03 example audit reported
**33/39 QZI compilations**, **31/39 native executable builds**, and
**32/32 attempted runtime checks passing** (including the INI library test
suite). This is an experimental port, **not** a claim that every example or
standard-library API works on all three operating systems.

See [NetBSD 11.0 port status, known bugs, and next steps](changes/2026-11-03-netbsd11-port.md).
