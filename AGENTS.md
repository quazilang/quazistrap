# AGENTS.md — Quazilang Project Reference

The primary reference for the Quazilang compiler (`qz`) — covers architecture, coding rules, language syntax, standard library, roadmap, and build pipeline.

---

## Quick Commands

```bash
cargo build              # debug build
cargo build --release    # release build
cargo test               # run the inline Rust test suite
cargo clippy             # lint
cargo fmt --check        # inspect formatting; preserve unrelated formatting
```

CLI (dep: `clap 4.6`):
```bash
qz build [source.qz|program.qzi|native.o ...] [-i|-c] [-o out] [-r] [-s] [--linker builtin|path] [--silent|--no-progress] [--no-color] [--no-unicode]
qz run [source.qz|program.qzi|native.o ...] [--jit] [--linker builtin|path] [--silent|--no-progress] [--no-color] [--no-unicode] / qz check / qz fetch / qz deps / qz fmt / qz clean
qz test [filter] [--no-color] [--no-unicode] [--target T --no-run]
qz header [file ...] [-o quazi.h] [--target x86_64-linux|x86_64-windows]
qz new <name> [--lib] / qz init [--lib]
qz add <path-or-url> [--alias name] [--type git|archive|source|qzi] [--version tag|hash|latest] / qz remove <name>
qz debug [-i]
qz lsp
```

Output: `<stem>.qzi` (bytecode), `<stem>.o` (object), `<stem>`/`<stem>.exe` (binary).  
`.qzi` as input: skips frontend, goes straight to backend. Binary emission also reuses the current project's `[cc]` and `[link]` inputs, so the same target-neutral QZI can be linked against the host's native C objects and libraries.
Linker: plain Linux and Windows binaries use in-process ELF/PE linkers with no
implicit native libraries. `--linker builtin` forces them. Shared libraries, `.lib` archives,
`-l`, an explicit linker path, or `QUAZI_LINKER` opt into the external path
(`ld.lld`/`mold`/`ld` or `lld-link`/`link`); libc/CRT libraries are never added
implicitly. Target-compatible ELF/COFF objects passed to `qz build`/`qz run`
are linked by the built-in pipeline, as are needed members of ELF `.a` archives
(`backend/archive.rs`); shared libraries and `-l` remain explicit external-linker features.
Rust edition 2024.

---

## Coding Rules

Before each requested commit, update README statuses and progress percentages
using the documented acceptance criteria and completed verification. Include
that update in the same commit; correctness fixes alone do not earn progress
credit. Keep approved target contracts distinct from implemented behavior.

1. Write clean, maintainable, performant code.
2. Do not hardcode behavior that can be implemented directly in Quazilang.
3. Do not create useless attributes that contribute nothing — code that works without them is better.
4. Do not create excess intrinsics or attributes. Intrinsics are permitted when they are the cleanest or only viable choice; prefer stdlib code, but do not force awkward workarounds just to avoid an intrinsic.
5. Do not hardcode behavior.
6. Write all architectural changes to this file (AGENTS.md).
7. Aim not for the program just working, but for the program to be maintainable and clean.
8. No band-aid fixes. If a fix feels hacky, step back and redesign.
9. Keep the AST immutable after parsing; semantic analysis resolves meaning via annotations, not source mutation.
10. When fixing warnings, fix the root cause, not the symptom.

### Approved power operator contract (implemented 2026-10-23)

[D-016](docs/decisions/power-operator.md) records the maintainer's final decision
for `**`, superseding the earlier request to truncate fractional results:

- Integer power preserves the integer result type and uses exact exponentiation
  by squaring with overflow checks against that type, without C `pow` conversion.
- A compile-time known negative integer exponent is a compile error; a runtime
  negative integer exponent causes a language panic. A mutable local initialized
  to a negative value still follows the runtime rule.
- Integer overflow must not wrap silently; diagnose known invalid constant
  expressions before executable emission and panic for runtime overflow.
- `2 ** 0` yields integer `1`; `2.0 ** -2` yields floating `0.25`.
- Result type never depends on the runtime sign. A floating exponent may use an
  `f64` result overload.

Semantic checks, native execution, source-removed QZI and target-object
regressions verify this contract; see [the implementation](docs/internals/power.md). Preserve
runtime panic dependencies and validate artifact/cache compatibility when
changing lowering. Do not ask the maintainer to choose these rules again.

---

## Architecture

```
source → Loader → Lexer → Parser → Analyzer → Codegen → Backend (iced-x86) → .o → Linker → binary
```

QZI (`-i`, `--qzi`): Loader (all targets) → target views → Analyzer → Codegen →
v17 assembly, once for every target; no backend. See
[the QZI contract](docs/internals/qzi.md): copies of
target-specific declarations are `name@t<mask>` with `@__targets(mask)`, live in
replica images of their file (`SpanLayout`), and lose the marker at assembly.
Never reintroduce per-target QZI builds or a merge of compiled programs.

Object (`-c`): backend only, no linker.

### Component Guide

| Component | Path | Docs |
|-----------|------|------|
| Lexer | `src/lexer/` | [src/lexer/AGENTS.md](src/lexer/AGENTS.md) |
| Parser | `src/parser/` | [src/parser/AGENTS.md](src/parser/AGENTS.md) |
| Semantic | `src/semantic/` | [src/semantic/AGENTS.md](src/semantic/AGENTS.md) |
| Bytecode / Codegen | `src/bytecode/` | [src/bytecode/AGENTS.md](src/bytecode/AGENTS.md) |
| Backend (overview) | `src/backend/` | [src/backend/AGENTS.md](src/backend/AGENTS.md) |
| x86_64 Backend | `src/backend/x86_64/` | [src/backend/x86_64/AGENTS.md](src/backend/x86_64/AGENTS.md) |
| LSP | `src/lsp/` | [src/lsp/AGENTS.md](src/lsp/AGENTS.md) |
| Loader | `src/loader.rs` | (inline docs) |
| Project / manifest | `src/project.rs` | (inline docs) |
| Internal value layout | `src/runtime_layout.rs` | target-neutral Quazi VM slot shapes |

- The project is a single binary crate (`bin "qz"`) with inline `#[cfg(test)]` modules.
- No `tests/` integration directory yet — all tests are inline.

`runtime_layout.rs` is the source of truth for physical values crossing the
internal Quazi bytecode ABI. Resolve aliases and substitute generics before
querying it. Do not infer copyability from a one-slot layout: named aggregates,
enums, `String`, `fn`, and `dyn` are indirect handles with separate ownership
requirements (`MoveKind`). Concrete functions and generic specializations
record their parameter, variadic-element, and result layouts into
`SemanticReport::fn_value_layouts` (keyed by canonical resolved type
arguments) during analysis. Function parameters/results and concrete generic
specializations support register blocks; codegen preserves their complete
widths. Remaining single-slot storage positions — variadic elements, enum
payloads, struct fields outside `@repr(C)`, and fixed-array elements — reject
multi-register shapes with `S14`. Qualified enum constructor calls
(`Option.Some(x)`) are validated in analysis (variant, arity, payload
representation) even though their result remains untyped until semantic
constructor resolution exists.

Generic call dependencies are closed over every concrete caller
specialization after analysis. This records each transitive concrete callee and
its value layout before bytecode emission, rather than falling back to a raw
generic template at codegen time.

`semantic/ownership.rs` separately closes resolved source call sites under
concrete caller substitutions and publishes `SemanticReport::ownership_call_graph`.
Concrete identity provenance also propagates through emission dependency closure.
Deferred dense-element read checks use those proven identities and checked caller
substitutions; symbolic template chunks do not imply a concrete ownership proof.
Its identities use tagged structural, alias-resolved types rather than lossy
bytecode names or ordinary type display. Impl generic parameters come from
actual method declarations. This graph retains call-site spans and conservative
opaque/unavailable/unresolved boundaries; it does not replace lexical borrow
checking or certify QZI effects. Specializations have operational bounds of
64 type levels and 4,096 type nodes; emission and graph callable counts are
bounded by the 16-bit function-index space. Exceeding a bound or mapping distinct
identities to one emitted symbol is S14. Symbolic helper chunks still participate
in that emitted namespace, so they are covered by collision checks too. See
[the ownership graph contract](docs/internals/ownership-call-graph.md).

`semantic/places.rs` attaches declaration-backed argument snapshots to source
call sites and specializes their types under each concrete caller. Snapshots
retain lexical operand roles, declared parameter slots, storage roots and
field/dereference/builtin-index projections, with deferred closure attribution.
They are evidence only: no alias, sequencing, move, escape, effect or artifact
proof is inferred. See [the argument contract](docs/internals/ownership-call-arguments.md).
Codegen uses these declared slots to order named call operands, independent of
short method names and emitted specialization symbols. Missing or inconsistent
slot evidence is an emission error; this does not establish an evaluation-order
guarantee.

`semantic/control_flow.rs` records source statement graphs, shared by concrete
instances of each declaration. Structured branches, loops, abrupt transfers and
scope exits are explicit; closure bodies have separate deferred graphs.
`evaluation.rs` shares unary/eager-binary/short-circuit/try operand control with
codegen. Unclassified expression regions and implicit iteration effects remain
opaque. Result identities do not prove typed accesses or aliases. Do not use
these graphs as typed effects, loan permissions or artifact certificates. See
[the control-flow contract](docs/internals/source-control-flow.md). The type
checker independently validates `?` against the nearest callable return wrapper
and invariant Result error payload; aliases resolve before checking. QZC24
invalidates older exact/reusable chunks for native f32 accesses and floating
updates. QZC23 introduced stable operand/place values and pending owner storage. QZC22 introduced source initialization and corrected
match/operand execution. QZC21 introduced runtime local-owner flags and
selected-path transfers. Cleanup flags follow the complete parameter ABI prefix,
track executed initialization/moves and guard teardown; full-expression slots
retain pending arguments until call commitment. They do not prove ordinary reads
definitely initialized. QZC20 introduced abrupt-loop cleanup, initializer
move checks and terminal-aware constant propagation. QZC19 introduced typed
`?` checks; QZC18 introduced refined flow and canonical logical-bool emission.

`semantic/retention.rs` distinguishes lexical bindings, direct allocations and
unmodeled storage while deriving source result dependencies. Explicit/implicit
loads recover stored pointer identities; uncertain writes/reads share weak
memory facts. Declared allocation/copy/fill/string-pointer intrinsics distinguish
UTF-8 byte copies from copied view handles. Empty source slot summaries never
prove returned pointer storage empty. These are conservative source facts,
not complete memory effects or QZI certificates. See
[the retention contract](docs/internals/source-result-retention.md).

`type_resolution.rs` is the shared checked transparent-alias and substitution
engine. Normalize actual arguments before entering an alias frame; alias bodies
use their own lexical parameters and global declarations, never caller binders.
Protect declaration binders before signature validation. It rejects cycles,
wrong alias arity, and bounded expansion with S14 in analysis, including unused
and dependency aliases. Check budgets before copying resolved trees; do not
restore eager substitution or separate recursive alias walkers in lowering.
Header generation validates target-active definitions before rendering typedefs.
See [the alias-resolution contract](docs/internals/type-alias-resolution.md).
Concrete source graph identities and specialization registration context
disambiguate actual types that share a callee binder's spelling before emission
dependency closure. Normalize proven concrete
mono arguments before lowering substitutions, while retaining registered emitted
names and symbolic/injected helper support. Implicit impl target binders include
bare names that repeat target formal parameters, even with global aliases;
qualified names and other declared concrete names stay concrete.

### Compile-time constant rewrites (`src/semantic/array_lengths.rs`)

`analysis::analyze_resolving_constants` (every production analysis entry:
build, check, test, QZI, LSP) runs `semantic::resolve_compile_time_constants`.
The parser turns `[T; EXPR]` into a placeholder length (top 2^32 `u64`
values, `parser::unresolved_array_length_id`) plus a hidden module constant
`__array_len_<id>`; the analyzer records patterns naming module constants
(`SemanticReport::const_patterns`). A first analysis evaluates them (D-032),
then a *distinct derived* program with real lengths and literal patterns is
analyzed again and used by codegen (the parsed AST stays immutable, as with
`strip_cfg` and `expand_serialize_derives`). Programs with neither are
analyzed once. Never let a placeholder length reach layout code.

### Loader (`src/loader.rs`)

- `load_programs` — resolves imports recursively, merges dependency-first, parses as one `Program`.
- Std resolution: compiler `CARGO_MANIFEST_DIR/std` → `~/.quazi/std` / `%USERPROFILE%/.quazi/std`.
- `foo/mod.qz` = opaque module directory; `pub import` controls what's exported.
- Deduplicates via canonical-path `HashSet`. Circular imports safe.
- **Namespacing**: every non-entry file gets module-qualified function names (`bar.foo`). Entry files keep bare names.

### Project (`src/project.rs`)

- `quazi.toml`: `[package]` including `out_dir = "build"`, `[lib]`, `[[bin]]`, `[dependencies]`, `[cc]`, `[link]`, and target link overrides. Dependencies support local projects, singular `.qz`, compiled `.qzi`, and internet `git`/`archive`/`source`/`qzi` sources. `quazi.lock` records exact revisions/checksums and is validated on build.
- `pub import` is the only public-import/re-export syntax. Quazi module and symbol paths use `.`, never `::`.
- QZI v13 is a sectioned executable/library bytecode container with package metadata, a public source interface, named call relocations, a mandatory canonical ownership-artifact envelope, signedness-correct integer instruction flags, affine function-value ownership, layout-query and process-runtime intrinsic IDs, retained ordered vtable layouts, and legacy chunk payloads. The current envelope content-binds metadata, interface, relocations, and bytecode but is explicitly unverified: it is not a D-014 certificate and never permits a QZI-only borrowed safe call. Readers retain compatible QZI v2-v9 bytecode as `LegacyAbsent`; v1 omitted frame metadata, parameterized v6 trait interfaces lack receiver metadata, and pre-v7 public function-value contracts or synthetic closure/forwarder chunks require a source rebuild. Immutable golden fixtures from real historical writers (`src/bytecode/fixtures/qzi/`) lock the v2-v6 reading paths, including the v2 chunk-header layout without a flags byte and v3 string-based `@api` metadata. QZI libraries work without original source; generic template bodies remain source-only for now.
- Explicit `&T` / `&T!` method receivers use the ordinary safe-reference slot ABI. Calls borrow owned receiver storage, forward existing references, and field/dense metadata operations load the aggregate handle from the slot. Shared `str` / `&str` keeps its representation-identical view ABI. V12 rejects incompatible or unproved pre-v12 reference/aggregate artifacts and opaque outbound call boundaries with source-rebuild guidance, preserving proven closed scalar/raw-pointer/shared-string compatibility and original ABI generation. Dynamic source dispatch retains its trait target methods and uses the concrete value slot; source and QZI-only native emission share retained vtable descriptors. Layout-free historical dynamic artifacts require rebuilding; D-014 effect certification remains open.
- Projected method receivers borrow actual source-field slots, including nested replacement. Narrow C fields, bitfields, and inline C aggregates cannot back exclusive slot-reference receivers (S14); scalar qword C fields can. Fixed-array references index their pointee slots with a checked address fixed before assignment RHS evaluation.
- QZC v24 (`build/quazi/<target>/<artifact>/incremental.qzc` by default) stores exact-hit linked QZI plus source-hashed pre-WPO function chunks. Partial misses restore unchanged chunks, compile changed files, then rerun full-program WPO. V24 invalidates older exact hits and reusable chunks for raw f32 memory and floating updates; V23 introduced stable eager operand values, computed places and pending owner storage; V22 introduced source initialization and checked match/operand execution; V21 introduced runtime local-owner flags and selected-path transfers; earlier retention, call-slot, typed-propagation, loop-cleanup and terminal-CFG corrections remain required. Signature/type/import/config changes conservatively invalidate all chunks. Downloaded dependencies live in `<out_dir>/deps`.
- `bytecode/vtable.rs` owns target-neutral descriptor encoding, identity, conflict and target validation. Native tables resolve exact chunk symbols through actual backend names; WPO retains their method targets. Public QZI interfaces omit internal-only implementations of proven same-source private nominal targets/traits, whose bytecode remains internal. Explicit public methods of public targets survive as inherent declarations when the trait is private; public methods of private targets require an actionable export error. Unknown alias/binder identities never justify omission. See [the vtable contract](docs/internals/dynamic-vtable-layout.md).
- `type = "lib"` → lib project; default entry `src/lib.qz`; default output `.qzi`.

---

## Language Quick Reference

```quazi
import std.io.stdout;
import std.io as io;
pub fn name[T](param: Type, ...rest: str) ReturnType {
    const x: i32 = 1 + 2;
    var y: &str = "hello";
    var n: u64 = 42 as u64;
    x += 1; x -= 1; x++; x--;
    // Bitwise operators
    var b: u32 = x & 0xFF;              // & bitwise AND
    b = x | 0x01;                       // | bitwise OR
    b = x ^ 0x0F;                       // ^ bitwise XOR
    b = x << 2;                         // << left shift
    b = x >> 1;                         // >> right shift (sign-preserving)
    // Logical operators
    var ok: bool = true && false;       // && logical AND
    ok = true || false;                 // || logical OR
    ok = !ok;                           // !  logical NOT
    if (cond) { ... } else { ... }
    for (cond) { ... }                  // while-loop
    for i : 0..10 { ... }              // range loop
    for i : collection { ... }         // iterator loop
    for i, v : collection { ... }      // index+value
    // break; continue;
    var arr = [1, 2, 3]; arr[0];
    ret expr;
}
fn tail(x: i32) i32 {
    const y = if (x < 0) { -x } else { x };   // if expression: else required
    y + 1                                       // final expression = result (D-017)
}
unsafe fn ptr_fn(p: *u8) *u8 { ret p; }
unsafe { var x = ptr_fn(p); *x = 1; }

// Entry point may take no args or a single Array[str].
fn main(args: Array[str]) i32 { ret args.len() as i32; }

struct Foo[T] { field: T, const flag: bool, }
trait Bar[T] { fn method(x: T) T; }
impl Bar[i32] for Foo[i32] { fn method(x: i32) i32 { ret x; } }
enum Option[T] { Some(T), None, }
match value { Some(v) => v, Option.None => 0, _ => default, }
match value { Some(v) if v > 0 => v, _ => 0, }   // guards

const h: Qoroutine[i64] = qo square(7 as i64);  // qoroutine (D-019); h.join() == Ok(49)
var f: fn(i32, i32) i32 = |x, y| x + y;   // closure
var g: fn() i32 = my_func;                  // fn-name as value

@repr(C)
type CCallback = fn(i32, i32) i32;          // raw C function pointer
// Only @export functions coerce to CCallback; invoking one is unsafe.
```

**Named arguments**: `foo(x=1, y=2)` — `name=value` pairs at call site. All positional args must precede named args.

Primitives: `i8/i16/i32/i64`, `u8/u16/u32/u64`, `isize`, `usize`, `f16/f32/f64`, `bool`, `str`, `bytes`, `void`. `any` is reserved for the compiler-erased final variadic parameter of `@format`; it is not a runtime value type. `b"..."` decodes byte escapes, while `br"..."` preserves them; byte strings are immutable, length-carrying, and expose `.len()`, indexing, and `.as_ptr()`.

### Unsafe System

- `*T` in fn signature → must be `unsafe fn` (S12). Exception: `@syscall`/`@api` implicitly unsafe.
- Calling `unsafe fn` or dereferencing `*T` outside unsafe context → S11.
- `@intrinsic` = safe (unsafety handled internally).
- `*T` ↔ `*U`: all raw pointers mutually compatible. Integer `0` valid as any `*T` (null pointer constant).
- `&T` is a shared safe loan; `&T!` is an exclusive safe loan. The current
  compiler implements conservative local checking for both. D-014's
  whole-program call effects, flow-sensitive regions, structural destruction,
  and QZI-only ownership summaries remain required before broad resource or
  concurrency APIs rely on the model.

### String Model

- `Display.to_string()` and core allocation-backed text helpers return owned `String`. Borrowed `to_str()` remains a view; numeric conversions use static scratch storage. Named owners and full-expression temporaries clean up after borrowed uses. Index has a shared receiver; [] retains its Array/String owner. Entry stubs pass heap-owned Array[str] headers to main. Consuming source struct `free(self)` hooks must return `void`; the compiler releases their receiver storage after resource teardown. Local string-view provenance rejects temporary/local owner escapes, but does not implement D-014 cross-call retention proofs. QZI v11 preserves the original ownership ABI generation through namespace rewrites and serialization, rejects older owning/ambiguous contracts with source-rebuild guidance, and retains unverified envelopes.

- `str` and `String` use Unicode scalar indexes. `len()` counts scalars,
  `bytes_len()` reports encoded bytes, negative indexes count from the end, and
  `text[start:end:step]` follows Python slicing without splitting UTF-8.
  String comparison operators compare contents, not addresses. Case conversion
  is deliberately ASCII-only until Unicode tables are bundled.
- Checked `parse[T]()` supports signed, unsigned, pointer-sized, and floating
  primitives and returns `Result[T, ParseError]`. Search uses exact UTF-8 bytes
  and `find` returns a byte offset.
- `str` / `&str` — interchangeable. Immutable, valid UTF-8, `{ptr, len}` (two slots, [D-030](docs/decisions/fat-str.md)); `bytes_len()` is O(1); no NUL-terminator guarantee (embedded NUL is text; use `CString` for C). `&str!` is a pointer to a `str` variable. Multi-slot values occupy contiguous register blocks (`Chunk.reserved_blocks`, QZI 19); see [internals/fat-str.md](docs/internals/fat-str.md).
- `String` — owned heap string (`ptr+len+cap`). Local variables auto-clean via `String.free`.
- `Rune = u32` — Unicode codepoint.
- Quoted strings decode `\0`, `\a`, `\b`, `\e`, `\f`, `\n`, `\r`, `\t`, `\v`, punctuation escapes, `\xNN` ASCII escapes, one-to-three-digit octal escapes, C-style `\uNNNN`/`\UNNNNNNNN` and Rust-style `\u{H...}` Unicode scalar escapes, and escaped-newline continuations. Invalid escapes are lexer errors. Raw backtick strings decode nothing, may span lines, and must be terminated.

---

## Attribute System

| Attribute | Effect |
|-----------|--------|
| `@syscall("name"/num)` | Body → `Syscall+Ret`. Implicitly unsafe. |
| `@api("Symbol")` | Body → `CallExt+Ret`. Win64 on Windows, SysV elsewhere. Implicitly unsafe. |
| `@api` | Bodyless C ABI import using the Quazi function name as the native symbol. Every call requires `unsafe`; explicit `@api("Symbol")` is recommended. |
| `@api` on `var` | Imports a mutable C data symbol: `@api("symbol") var local: i32;`. Reads and writes require `unsafe`; only scalar, pointer, and C callback values are supported. |
| `@export("Symbol")` | Export an explicitly `pub` Quazi function under a stable C ABI symbol. Bare `@export` uses the function name. |
| `@repr(C)` | C-compatible struct/union layout and raw function-pointer aliases. Aggregates support by-value FFI, `packed`, and power-of-two `align=N`; empty and generic forms remain rejected. |
| `@opaque` | Declare an empty, non-generic foreign handle type which Quazi cannot construct. |
| `@cfg(key="val")` | Conditional compile. Keys: `target_os`, `target_arch`, `target_abi`. |
| `@inline` | Force inline eligibility (excluded if recursive). |
| `@ignore` / `@ignore(unused_vars)` / `@ignore(dead_code)` | Suppress W01/W02/W03/W07. |
| `@intrinsic("quazi.X")` | Safe stdlib wrapper; dispatched by encoder case number. |
| `@derive(Trait, ...)` | Register derived traits for struct. |
| `@contiguous_elements(element=T, pointer=ptr, length=len)` | Compiler-validated physical contract for a dense generic container. Semantic analysis records its element parameter and named pointer/length fields; codegen translates only that semantic contract through resolved layout offsets. Generated cleanup destroys owned `[0, len)` elements before the consuming source `free(self)` storage-release hook. It is not an element-borrow or replacement API. |
| `@panic_handler` | Validate signature; mark as panic handler. |
| `@test` | Mark a zero-argument `void` function for `qz test`. |
| `@thread_local` | A struct/enum whose values never cross threads; it and anything containing it is not `Transfer` (D-036). |
| Field attributes | Postfix metadata on a struct/union field, e.g. `name: str @ini("user_name")`. The parser preserves every name and literal/identifier argument but the compiler assigns no built-in meaning; libraries and tools may interpret them. |

---

## Project Config (`quazi.toml`)

Minimal example:

```toml
[package]
name = "hello"
version = "0.1.0"
std = true
crash_handler = true
mangling = true

[build]
entry = "src/main.qz"   # optional, defaults to src/main.qz
src = "src"               # optional, defaults to src

[dependencies]
utils = { path = "../utils", version = "0.1.0" }

[cc]
sources = ["native/helper.c"]
include-paths = ["native/include"]
defines = ["FEATURE=1"]
flags = ["-Wall"]

[link]
objects = ["native/prebuilt.o"]
libraries = ["sqlite3"]
library-paths = ["native/lib"]
```

If a `quazi.lock` file exists, it is used to pin dependency versions. When missing and dependencies are present, a lockfile is created on build/run.

---

## Standard Library Status (`std/src/`)

| Module | Status | Notes |
|--------|--------|-------|
| `core` | Done | write/read/exit, memory/string primitives, numeric formatting, hostname/memory/CPUID and Windows release intrinsics, and an explicit raw string-pointer escape hatch |
| `io` | Done | println, print, eprintln, eprint, read_line — str_variadic |
| `fmt` | Done | `format(template, ...args: str)` — `{}` placeholders, spec-aware coercion |
| `string` | Done | UTF-8 `str`/`String`: rune lengths, Python slicing, content comparison, ASCII case conversion, search, generic checked parsing, and automatic cleanup |
| `panic` | Done | PanicInfo, __quazi_panic_handler, panic. Codegen injects file/line at call sites. |
| `result` | Done | ok/is_ok/is_err/unwrap/unwrap_err/unwrap_or; `?` operator |
| `option` | Done | is_some/is_none/unwrap/unwrap_or; `?` operator |
| `box` | Done | `Box[T]`: new, get, set, free |
| `traits` | Done | Display, Debug, Clone, Copy, Drop, Iterator, Eq, Ord, Hash, Default, Into, From, Index, Write, arithmetic traits |
| `prelude/mod.qz` | Done | re-exports String, Box, Array, option, result, traits, fmt, panic, Qoroutine. Auto-injected always. |
| `prelude/qoroutine.qz` | Initial | `qo` target `__qo_spawn[T]`, `Qoroutine[T].join`, M:N scheduler (4 workers, arena stack slots, yielding joins), reference-counted `Channel[T]` (send/receive/close). Library `@export`s are compiled only when reachable. |
| `collections/array` | Done | `Array[T]`: push, get, set, len, free, from, Index impl. Index assignment supported. |
| `collections/map` | Done | fallible, non-panicking `usize -> usize` open-addressing map; lookup returns `Option` |
| `collections/set` | Done | fallible, non-panicking `usize` open-addressing set |
| `unix` | Done | raw syscall wrappers |
| `windows` | Done | Win32 API wrappers |
| `fs` | Done | Cross-platform owned OS handles, automatic close, whole-file reads, paths, immediate entry counts, metadata, and mutation; Linux syscalls and Win32 APIs |
| `net` | Done | TcpListener, TcpStream, UdpSocket |
| `os` | Done | Cross-platform owned environment/hostname values, release/edition, CPUID branding, shell/terminal ancestry, memory totals, process control, cwd, sleep, and scheduling |
| `thread` | Done | spawn/join. No-capture only. |
| `ffi` | Initial | Cross-platform C aliases, `nullptr[T]()`, `CStr`, and checked `CString.try_from(bytes)`. |
| `math` | Done | Dependency-free integer combinatorics/GCD/LCM and lightweight f64 arithmetic, roots, trig, hyperbolic functions, exp/log, interpolation, and powers |

---

## Roadmap

### Philosophy
Fast binaries, small output, zero runtime waste. No LLVM, no GCC, no libc. `@intrinsic` → raw syscalls (Linux) or Win32 (Windows). QZI = stable portable IR.

### P0 — Critical Bugs / Safety

| Item | Status |
|------|--------|
| Enhanced Crash/Panic handler | ✅ Done |
| Fix encoder silent fallback | ✅ Done |
| Fix non-slice iterator codegen | ✅ Done |
| For-loop move semantics | ✅ Done |
| Index assignment | ✅ Done |
| Human-readable move errors | ✅ Done |
| **Module function namespacing/mangling** | ✅ **Done** |
| Mandatory safe indexing checks | ✅ Done — fixed arrays, slices, and bytes; unsafe C flexible arrays remain unchecked |

### P1 — High Impact

| Item | Status |
|------|--------|
| **Bitwise operators** | ✅ Done |
| **Loop control (`break`, `continue`)** | ✅ Done |
| **`else if` chains** | ✅ Done |
| **`unsafe` block sugar** | ✅ Done |
| **AOT `@cfg` stripping** | ✅ Done |
| **Built-in linker** | Experimental x86-64 ELF and PE32+ linking, cross-object symbols, checked relocations, generated Windows imports, needed-member extraction from ELF `.a` archives, and no implicit libc |
| **`qz test` runner** | ✅ Done — discovers `@test` in `src/` and `tests/`, gives nested source files path-qualified module names and `tests/` a distinct `tests.*` root, compiles once, runs each test in an isolated process, reports infrastructure failures, and supports name filtering |
| **`pub` on types** | ✅ Done |
| **Unified formatting for `print`/`println`/`err`/`errln`/`format`** | In progress — support shared placeholder behavior, escaped braces, and format specifications; begin with `{:X}` and `{name:X}` uppercase hexadecimal |
| **Raw backtick string literals** | ✅ Done — contents are preserved exactly with no backslash escape decoding |
| **C/Rust-style escapes in non-raw strings** | ✅ Done — control, punctuation, ANSI `\e`, hexadecimal, octal, Unicode scalar, and line-continuation escapes with strict diagnostics |
| **C ABI FFI phase 1** | ✅ Initial — `@api`, `@export`, scalar/pointer signatures, `@repr(C)`, opaque handles, C compilation, object/library inputs, `.a`/`.so` output |
| **C ABI FFI phase 2** | ✅ Done — C variadics, scalar `f32`/`f64`, by-value `@repr(C)` aggregates, callbacks/function pointers, foreign globals, unions, packed/aligned structs, named integer bitfields, final flexible array members, portable byte strings, checked C-string construction, and target-aware C header generation for Linux SysV and Windows Win64 through portable QZI v5 metadata |

### P2 — Codegen Quality

| Item | Status |
|------|--------|
| Threshold-based auto-inline | ✅ Done |
| Cross-basic-block const folding | ✅ Done |
| Strength reduction | ✅ Done — constant propagation marks integer `Mul`/`Div`/`Mod` by a proven `2^k` (`ops[3] = k + 1`); x86-64 lowers them to `shl`/`shr`/mask and a sign-corrected `sar` |

### P3 — Platform / Runtime

| Item | Target |
|------|--------|
| Ownership / RAII bytecode | In progress — WPO discovers `free` destructors and codegen inserts reverse-order lexical cleanup on fallthrough/early return/break/continue. Explicit receivers distinguish shared/exclusive loans and consumption. D-014 uses inferred regions rather than source lifetime names. Complete flow-sensitive effects, place-level moves, structural destruction and verified artifact contracts remain pending; source call/place/control evidence is a prerequisite, not their proof. |
| Atomic opcodes in encoder | ✅ Done — `quazi.atomic.add`/`quazi.atomic.cas` intrinsics lower to `AtomicAdd`/`AtomicCas` (`lock xadd`/`lock cmpxchg`, sequentially consistent, 8-byte aligned targets). |

### P4 — Language Features

| Feature | Status |
|---------|--------|
| Format string literals | ✅ Done (D-020) — every quoted literal interpolates `{expr}`; `{{`/`}}` escape; raw strings never interpolate; format-call templates keep `{}` rules |
| Nested struct patterns | ✅ Done — `Point { x, y: 0, .. }` in match arms, nested and inside variant payloads (`PatternKind::Struct`; analysis annotates the pattern span with the struct type for lowering) |
| `async`/`await` | Removed from the plan (D-020, В8А): `qo` qoroutines and `Channel[T]` replace it |

### P5 — Tooling

| Component | Status |
|-----------|--------|
| LSP improvements | Partial — see [src/lsp/AGENTS.md](src/lsp/AGENTS.md) |
| `qz doc` | ✅ Done — `src/apidoc.rs`: one Markdown page per source with public signatures and their `//` comments, plus an index |
| JIT | Experimental — `src/jit.rs`: `qz run --jit` links into memory, maps the static ELF at its link address and enters `_start` in-process (Linux x86-64 static ELF; NetBSD x86-64 dynamic ELF linked at `jit::NETBSD_JIT_BASE` with the GOT filled by `dlsym`; Windows x86-64 PE linked at `jit::WINDOWS_JIT_BASE` with imports from `GetProcAddress` and the program's own command line; built-in linker; D-019 round 2). Dynamic import/load API is future work |

---

## Active Work Log

| Date | Change |
|------|--------|
| 2026-08-14 | Added `qz test [filter]` with `@test fn name() void`, project-wide source discovery, one shared compilation, isolated native runners, and readable summaries. Replaced source-level `@no_std`, `@no_crash`, and `@no_mangle`/`@no_mangling` controls with default-true `[package]` fields `std`, `crash_handler`, and `mangling`. |
| 2026-08-13 | Replaced exact-only QZC v1 with QZC v2: partial misses restore unchanged pre-WPO function chunks, compile changed-file functions, and rerun complete global WPO over the combined program; declaration/config fingerprints conservatively invalidate reusable units. |
| 2026-08-13 | Added first-class exclusive/inclusive `Range` expressions and OS-CSPRNG-backed `std.random` lowering with explicit availability failure and unbiased range selection. |
| 2026-08-13 | Added `[package].out_dir` with `build/` default, moved dependency materialization to `<out_dir>/deps`, added Git tag/hash/`latest` selectors, simplified `qz add` to one positional path/URL form, and made Git progress percentage-driven after the build header. |
| 2026-08-13 | Replaced filesystem-derived dependency-tree labels with stable logical import names and added diamond-based animated Git fetch/update progress. |
| 2026-08-13 | Made public declarations in a configured library entry point direct package exports under the manifest package name; child-file declarations still require explicit module imports or `pub import` re-exports. |
| 2026-08-13 | Replaced raw safe `std.net`/`std.fs` failures with portable `NetError`/`FsError` enums and readable messages; added minimal lowercase, timed CLI stages for cache lookup/write, frontend, parsing, analysis, bytecode, QZI linking, native emission, and linking; added `--silent`, `--no-progress`, `--no-color`, and `--no-unicode`; made `qz new`/`qz init` initialize Git and scaffold `.gitignore` files while keeping `quazi.lock` tracked; made `qz add <path-or-url>` infer package identity and support `--alias` without a redundant manifest identity field; added recursive factorial Git-dependency example 28; hid auto-prelude internals from the displayed file count; retained the former stdlib-DX topic as practical `27-text-and-math`. |
| 2026-08-13 | Split the HTTP example into launcher, server, and client artifacts so plain `qz run` prints safe instructions and `qz run --bin http-server` / `http-client` work on Windows/Linux without unsupported runtime-argument forwarding. |
| 2026-08-13 | Reorganized examples into a numbered, topic-named learning path; replaced regression-style output with practical programs; added full language, type/ownership, module/package, standard-library, and FFI documentation indexes. |
| 2026-08-13 | Corrected QZI v6 emission so executable projects store no source-library interface and library interfaces exclude dependency generics before validation. Added Winsock-backed `std.net`, automatic `ws2_32` linkage, Windows socket error preservation, package-command regression coverage, and a full Windows check/build/run example matrix. |
| 2026-08-13 | Added transactional `qz add`/`qz remove` manifest and lockfile updates, relative path dependency examples, and an HTTP client/local-server example. Expanded `std.net` with complete sends, bounded receives, HTTP requests, response encoding, and one-request serving. |
| 2026-08-11 | Fixed Windows interactive input so CRLF/CR Enter becomes `\n` instead of returning the cursor to column zero; changed `std.io.read` from numeric bytes to non-empty UTF-8 string delimiters, including multi-byte sequences. Documented `str`/`&str`/`String`, demonstrated multiline raw strings, and made unterminated raw literals a lexer error. |
| 2026-08-11 | Made custom-delimiter and single-key terminal reads immediate on Windows/Linux while preserving redirected and line-buffered input. Hardened Win64 `ReadFile`/`WriteFile` lowering so result counts live outside shadow space and API failures return `-1`; stopped RAII from destroying uninitialized owned locals before their first assignment. |
| 2026-08-10 | Expanded primitive DX with rune-based `len`, `bytes_len`, negative indexing, Python-style slices, content comparison operators, generic checked `parse[T]()`, numeric methods, broader dependency-free `std.math`, and `examples/22-stdlib-dx`; made Windows console output UTF-16-safe while preserving redirected UTF-8. Fixed initialized-binding aliasing, incomplete jump-aware inlining, float comparison/negation lowering, and function-table hole compaction found by the executable checks. |
| 2026-08-10 | Restored `21-quazifetch`'s Unicode frame by default with an executable `-a`/`--ascii` fallback and made Linux package counting linear instead of repeatedly rescanning the status buffer. Fixed semantic constant tracking so assignments to mutable variables invalidate compile-time values instead of incorrectly collapsing runtime branches, and made Windows `main(args: Array[str])` allocations use the process heap to match automatic `core.free` cleanup without importing the CRT. |
| 2026-08-10 | Corrected `21-quazifetch` system identity and package reporting: normalized hostnames, added CPUID CPU branding, unmanifested Windows build/edition detection, Toolhelp shell/terminal ancestry, Explorer labeling, and counted package metadata. Added automatically-owned cross-platform directory enumeration through `getdents64`/Win32 find handles and moved temporary stdlib buffers to destructor-backed ownership adapters. |
| 2026-08-10 | Made `21-quazifetch` shell-free and portable across Windows/Linux using cross-platform `std.fs`/`std.os`; added hostname and memory intrinsics, kernel-provided Linux environment access, pointer-correct Win32 filesystem bindings, and CRT-free Windows allocation/string paths used by the example. Extended WPO-driven RAII so owned by-value parameters clean up on fallthrough and early returns without suppressing sibling-path cleanup, while returns transfer ownership and method receivers remain borrowed. |
| 2026-08-10 | Documented the built-in linker as a public contract in `docs/LINKER.md` and the README: selection/fallback rules, source/QZI/object workflows, ELF symbol/relocation and segment guarantees, embedded runtime behavior, explicit libc opt-in, diagnostics, and experimental limitations. Enforced the documented relocatable-object and allocated-section checks. |
| 2026-08-10 | Started the experimental self-hosted linker: added an in-process static x86-64 ELF writer with checked relocations, W^X load segments and a non-executable stack; made native libraries and libc explicit; removed Linux startup's libc environment lookup; and embedded on-demand mmap-backed allocation/memory routines in compiler objects. |
| 2026-08-10 | Hardened QZI generation/loading with checked encoding limits, malformed-input and ABI validation, shared register accounting, and error-returning backend fallbacks. Widened field offsets to 16 bits, preserved `?` payload types for method dispatch, fixed directory-backed lazy re-exports and imported static constructors, corrected Win64 intrinsic stack/shadow-space handling and 64-bit formatting, and tightened standard-library I/O/string/collection ownership contracts. |
| 2026-08-10 | Completed the example compile matrix: made sibling gateway imports explicitly relative to avoid package-name shadowing, accepted CRLF string continuations, stopped target-neutral QZI builds from invoking native C tools, and normalized Windows extended paths before invoking external compilers/linkers. |
| 2026-08-06 | Made the C ABI phase-two example self-explanatory on stdout: it now introduces the test, reports each of its nine checks as PASS or FAIL, explains nonzero exit codes at the failure site, and prints a final success summary. |
| 2026-08-06 | Fixed native callback-address linkage by defining each export adapter under both its stable C symbol and its compilation-local synthetic symbol. This preserves existing portable QZI callback relocations on ELF and COFF. |
| 2026-08-06 | Added `qz header` for deterministic C/C++-compatible declarations of `@export` functions and their `@repr(C)` dependencies. It supports callbacks, unions, packed/aligned structs, bitfields, flexible array members, aliases, opaque handles, target `@cfg`, and Linux/Windows C data models without compiling or linking. |
| 2026-08-06 | Added mutable foreign globals with `@api("symbol") var name: Type;`. Scalar, pointer, and C callback reads/writes require unsafe context and lower through portable QZI v5 data-symbol metadata to ELF/COFF PC-relative relocations. Macro and TLS pseudo-globals such as `errno` remain accessor functions. |
| 2026-08-06 | Added raw C callbacks through `@repr(C) type Callback = fn(...) ...`; `@export` functions coerce to callback pointers, `@api` may accept or return them, and indirect calls lower through the target SysV/Win64 ABI. Callback invocation is unsafe and ordinary Quazi closures cannot cross the C boundary. |
| 2026-08-06 | Extended C aggregate layouts with `union`, `@repr(C, packed, align=N)`, named nonzero integer bitfields, and pointer-only final `[T; ..]` flexible array members. Union field access and flexible-array indexing are unsafe. |
| 2026-08-06 | Added immutable `bytes` with `b"..."`/`br"..."`, exact QZI v4 byte constants, `.len()`/indexing/`.as_ptr()`, and checked `std.ffi.CString.try_from(bytes)` with interior-NUL and allocation errors. |
| 2026-08-06 | Extended `qz run` to accept the same QZI, source, C, Unix/Windows object-library, library-path, and library inputs as `qz build -r`; invoking it without files retains current-project mode through `quazi.toml`. |
| 2026-08-06 | Added portable QZI v3 C ABI signatures and symmetric adapter chunks for `@api`/`@export`; implemented scalar float and by-value `@repr(C)` aggregate arguments/returns for Linux SysV and Windows Win64, including hidden sret, stack overflow arguments, C variadic promotions/SSE counts, `f32` field conversion, and Windows native-source/linker support. Added `examples/20-ffi-abi`. |
| 2026-08-03 | Added the first Linux x86-64 C ABI layer: unified `@api` imports, stable `@export` symbols, scalar/pointer signature validation, `@repr(C)` scalar/pointer layouts, opaque handles, `$CC` native sources, object/archive/shared-library linkage, static/shared outputs, `std.ffi`, and a C→Quazi→C round-trip example. Unsupported ABI cases fail explicitly instead of guessing. |
| 2026-08-02 | Expanded quoted-string escapes with C control/octal forms and Rust hexadecimal/Unicode forms. Invalid escapes now produce lexer diagnostics; raw strings preserve every escape spelling. |
| 2026-08-02 | Removed the nested `quazistrap/std` checkout. Std resolution now checks the compiler's Cargo manifest directory for `std/`, then the user installation at `~/.quazi/std`; prelude module headers no longer identify themselves as `std.*`. |
| 2026-06-07 | Module function namespacing/mangling implemented. Non-entry files prefix top-level functions with module name (`bar.foo`). Entry files keep bare names. `import bar.foo` errors on collision with local fn. `import bar.foo as b_foo` aliases cleanly. All 137 tests pass. |
| 2026-06-11 | Fixed canonical path mismatch in loader that could cause entry files to be namespaced. Added `@no_mangle` attribute: keeps function symbol name bare (no module prefix). All 146 tests pass. |
| 2026-06-11 | Implemented `fn main(args: Array[str])` support. Semantic analysis validates the parameter signature and sets `SemanticReport.main_takes_args`. Linux startup stubs build an `Array[str]` from `argc`/`argv` and pass it in `rdi`; Windows stubs use `__getmainargs` to obtain parsed argv and build the same array. Added `examples/13-args`. All 151 tests pass. |
| 2026-06-11 | Hardened slice support: `types_compatible` now rejects fixed-size array ↔ slice coercion, which previously generated invalid code and crashed at runtime. Added a clear `S08` diagnostic for this case. `for item : items` over variadic slices continues to work. Full array-to-slice coercion remains on the roadmap. All 152 tests pass. |
| 2026-07-26 | **Rebranding**: Binary renamed `void` → `qz`. Config files `quazilang.toml`/`quazilang.lock` → `quazi.toml`/`quazi.lock`. Internal ABI symbols `__void_*` → `__quazi_*`. Intrinsic namespace `void.X` → `quazi.X`. All docs merged from AGENTS.md + CLAUDE.md into AGENTS.md. |
| 2026-07-27 | Documented logical operators (`&&`, `\|\|`, `!`) — all were already fully implemented in the compiler (lexer/parser/semantic/codegen). Added `examples/15-logical` demonstrating all three operators with a truth-table program. Updated Language Quick Reference and Examples table. |
| 2026-07-27 | Implemented `pub` visibility enforcement on types (`struct`, `enum`, `trait`, `type`). Imported `AST` types now carry a `public` flag. Semantic analysis emits an `S04` error when attempting to import a non-public type across modules. Updated standard library (prelude) types like `Array` to be `pub`. |
| 2026-07-27 | Implemented cross-basic-block constant propagation (`const_prop_fold`) in the bytecode optimizer. Constant folding operates on integers and floats natively, folding mathematical sequences and eliminating dead branches at compile-time. Added `17-constfold` example. |
| 2026-07-29 | Fixed raw-pointer dereferences to honor integer pointee widths. QZI `Load`/`Store` flags now carry byte/word/dword/qword width metadata; signed sub-word loads sign-extend, unsigned loads zero-extend, and legacy zero flags remain qword-compatible. Explicit dereference reads, writes, and compound assignments are covered by codegen tests. |
| 2026-08-05 | Implemented C variadic FFI (Phase 2): bare `...` in `@api` parameter lists now compiles to a C-variadic call. Parser detects `...` immediately before `)` as a C-variadic marker (`c_variadic: bool` on `ItemKind::Fn`). Semantic analysis lifts the S14 error for bare `...` while still rejecting Quazi-style `...name: T` variadics in FFI. Call-site ABI metadata now records every promoted actual argument; SysV sets `AL` to the used SSE-register count and Win64 duplicates variadic floats in positional integer registers. Added `std.ffi.va_list` opaque type and `examples/19-cvariadics`. |

---

## Examples

The authoritative 28-project user curriculum is
[examples/README.md](examples/README.md). Historical work-log references above
record old names at the time of each change; they are not current paths.

Native FFI artifacts support target-specific Windows `.dll`, Linux `.so`, and
`qz header` `.h` output. Shared libraries omit process startup and expose only
explicit `@export` symbols through an external linker. `std.dylib` provides
runtime DLL/SO loading; raw symbol casts remain unsafe.

## graphify

This project has a knowledge graph at graphify-out/ with god nodes, community structure, and cross-file relationships.

Use `bash scripts/graphify.sh` in place of the bare `graphify` command below.
The wrapper runs from the project root and sets `PYTHONHASHSEED=0` before
Python starts: Graphify 0.9.66's automatic re-exec otherwise treats the Nix
shell launcher as Python source and fails. It defaults AST extraction to four
workers; `GRAPHIFY_MAX_WORKERS` can override this.
Rebuild the local code index with
`bash scripts/graphify.sh extract . --code-only --cargo`, then generate the
interactive view with `bash scripts/graphify.sh cluster-only . --no-label`.
`.graphifyignore` excludes build outputs and tool configuration; generated
`graphify-out/` artifacts are local and ignored by Git. The local AST index
covers supported languages (including Rust and C), not Quazilang `.qz` files
or semantic documentation extraction.

When the user types `/graphify`, use the installed graphify skill or instructions before doing anything else.

Rules:
- For codebase questions, first run `graphify query "<question>"` when graphify-out/graph.json exists. Use `graphify path "<A>" "<B>"` for relationships and `graphify explain "<concept>"` for focused concepts. These return a scoped subgraph, usually much smaller than GRAPH_REPORT.md or raw grep output.
- Dirty graphify-out/ files are expected after hooks or incremental updates; dirty graph files are not a reason to skip graphify. Only skip graphify if the task is about stale or incorrect graph output, or the user explicitly says not to use it.
- If graphify-out/wiki/index.md exists, use it for broad navigation instead of raw source browsing.
- Read graphify-out/GRAPH_REPORT.md only for broad architecture review or when query/path/explain do not surface enough context.
- After modifying code, run `graphify update .` to keep the graph current (AST-only, no API cost).

## Source initialization checkpoint (2026-10-22)

`semantic/initialization.rs` snapshots declaration-backed initialization bits and
joins normal paths, with separate truth/falsy states, loop exits and pending
match cases. Deferred closures restore outer state. Match case/fact work is
bounded at 1,000,000 steps; exhaustion is S14. Terminal statement spans align
analysis and emission. Checking follows declared named-argument/field slots;
indirect callees and place operands precede arguments/RHS, and range bounds
precede loop binders. Place validation consumes checked annotations once.

Checked pattern discriminants are published by pattern span and used directly
by codegen. Nested refutable patterns require substituted actual payload types.
Match captures a stable scrutinee snapshot; borrowed scalar slots load, shared
&str preserves its view ABI and &str! loads. Boolean literal patterns use
zero/nonzero truthiness, while integer patterns use exact equality. Float
comparison is IEEE, string comparison uses first-NUL views. Unmatched values
trap; Void matches retain fallthrough. Constant result knowledge cannot erase
executed effects; only elidable expressions publish foldable annotations, and
unknown floating multiplication by zero is not absorbing.

The initialization checkpoint introduced **QZC22**, invalidating previous exact
and reusable
chunks for these checks and corrected execution. QZI13 remains Unverified and
unchanged; rebuild old bodies from source. Stable operand values are covered
by the subsequent QZC23 checkpoint below. Canonical Boolean storage/equality,
partial-place initialization, typed effects,
recursive destruction and verified artifacts remain open. See
[the initialization contract](docs/internals/source-initialization.md).

Constant propagation treats every slot in a Lea-addressed block as runtime
memory in both dataflow and rewrite. Aliased stores, calls and intrinsics
cannot leave a stale local constant. This is conservative alias handling;
non-addressable register values can still fold normally.

## Operand value and place checkpoint (2026-10-22)

Codegen captures eager binding values with `compile_value`, using complete
resolved runtime widths or explicit structural emission evidence. Preserve
`compile_expr` for actual storage and adapt borrowed receivers before copying
argument bits. Slice bindings/captures retain pointer plus length; match results
copy the complete block. Missing widths and register-budget exhaustion fail
closed. Computed places freeze handles/pointers/indexes once before RHS; fixed
arrays retain real frame storage. C field/flexible-array width, signedness and
f32 conversions survive shared lvalue load/store paths.

Pending fields and consuming receivers deactivate source owners at evaluation,
then retain them until call/store commitment or abrupt cleanup. Snapshots do not
create additional cleanup owners. Owned direct assignment-result transfer consumes
its newly assigned destination too; function-valued and projected-owned transfers
retain their gates. Borrow checking uses declared argument/field order and scoped
`pending_storage` pins, separate from shared view loans, so scalar field writes
can proceed while allocation release/replacement is forbidden. These are
conservative source guards, not normalized alias/effect or QZI certificates.

The operand checkpoint introduced **QZC23**; QZI13 remains Unverified and unchanged. See
[the operand contract](docs/internals/operand-snapshots.md).

## Scalar memory checkpoint (2026-10-22)

Current source cache is **QZC24**; QZI13 remains unchanged and Unverified.
Raw f32 accesses share the C scalar descriptor and native conversion flag; safe
float references retain qword VM slots. Float ++/-- uses floating 1.0 plus
flagged Add/Sub, with a captured old value for postfix. Integer local fast paths
remain. General narrow-result normalization, f16 memory and numeric type
obligations remain separate work. See [the contract](docs/internals/scalar-memory.md).

## Numeric mutation checkpoint (2026-10-22)

Current source cache is **QZC25**; QZI13 remains Unverified. Numeric mutations
retain declaration-backed generic obligations and validate every proven concrete
identity after closure. Missing types/budget exhaustion fail closed. Borrowed
builtin indexing preserves element types and loads complete descriptors; Bytes
remains immutable. Known numeric reference RHS operands load even with generic
targets. General arithmetic/coercion/effect proof is still incomplete. See
[the contract](docs/internals/numeric-mutations.md).

## Arithmetic checkpoint (2026-10-22)

QZC26 supersedes QZC25; QZI13 remains Unverified. `semantic/arithmetic.rs`
shares mutation, eager arithmetic and negation requirements over declaration
slots and every concrete identity. Only view Add and pointer-left byte offsets
are special cases. Auto-deref flags describe physical loads; shared string
wrappers preserve views and one exclusive wrapper loads once. Aliases normalize
before collapse. Floating Mod uses guarded FPREM reduction with balanced x87
stack; constprop agrees. General bitwise/Pow, coercion and effect proof remain
open. See [the contract](docs/internals/arithmetic.md).

## Operator requirement checkpoint (2026-10-22)

QZC27 supersedes QZC26; QZI13 remains Unverified. Shared arithmetic facts now
check bitwise integer/Bool pairs, integer shifts, and same-family numeric/string
ordering across every concrete identity. Declaration binders precede nominal
classification, and nominal String markers require Named. Known Bool reference
operands load beside generic peers. Pow and String identity/runtime ABI validation
remain open. See [the contract](docs/internals/operator-requirements.md).

## Typed-power checkpoint (2026-10-23)

QZC28 supersedes QZC27; QZI14 adds typed floating Pow flags and rejects legacy
Pow artifacts with rebuild guidance. `semantic/power.rs` retains bounded numeric
and constant requirements per declaration slot; `bytecode/power.rs` lowers exact
checked integer squaring through portable instructions. Symbolic helper chunks
trap; concrete dependency closure selects numeric implementations. Runtime
negative integer exponents/overflow use retained language panic dependencies.
The floating backend is self-contained: exact integer exponent bits, reciprocal
base first for negative exponents, approximate guarded x87 fractional power.
No implicit pow import or ownership/effect proof follows. See
[the contract](docs/internals/power.md) and
[verification](docs/changes/2026-10-23-typed-power.md).

## ELF object stack requirements (2026-10-23)

The ELF SectionAccumulator adds one empty, nonallocated SHT_PROGBITS
.note.GNU-stack marker with zero flags. This producer declaration covers source,
QZI and cached bodies without changing QZI14/QZC28. COFF has no ELF marker.
Builtin linking already emits RW PT_GNU_STACK; external native inputs and explicit
user flags may request executable stacks. See
[verification](docs/changes/2026-10-23-elf-stack-metadata.md).

## Runtime String declaration and layout (2026-10-23)

QZC29 requires source String ABI evidence; QZI14 stays Unverified. Loader-selected
prelude export identity and SourceTypeImport full target paths/spans reach semantic
analysis. CheckedStringAbi records the actual ResolvedBinding and validated data
offset. Bind declaration parameters before imported aliases; never restore a
qualified leaf fallback. Semantic ordering/parse/borrows/format obligations and
codegen extraction share this identity. Constructor aliases use defining layouts.
Nested owner references and unsupported implicit UTF-8 coercions fail closed.
Builtin root identities participate in cache identity. Global source alias
visibility remains incomplete; this proof is not module isolation or artifact
ownership certification. See [the contract](docs/internals/runtime-string-abi.md)
and [remaining findings](docs/audits/2026-10-23-string-followups.md).

## Source type context: required follow-up (2026-10-24)

Current source builds use QZC40 and emit QZI17. The bytecode module layout is
v14 with ownership schema 3 (2026-11-30; schema 2 still read): a certificate
of per-body bytecode effects that readers recompute and compare
(`bytecode::effects`, `ownership_records`); schema 3 adds direct store/return
subsets from which `Analyzer::certified_borrows` derives D-037 borrow
summaries of QZI callees (docs/internals/ownership-certificates.md).
QZI dependency records reach analysis through `ModuleResolver`/`LoadResult`
`certified_effects` and `analyze_program_with_dependencies`, giving bodiless
callables source parameter effects; production analysis must use that entry
point. No safety rule consumes parameter effects yet (D-014 stage 3).
Verify constants in source and the installed binary separately before reporting
artifact compatibility. Earlier dated cache/ABI checkpoints describe their own
revisions, including QZC30 for the alias-definition prerequisite.

Per-file type visibility (`semantic/type_visibility.rs`, 2026-11-08) rejects
unknown/unimported type spellings and another file's private aliases with S04.
Do not reintroduce a global type-name fallback for loader-backed analysis.
When replacing the remaining global tables,
resolve raw source type spellings in their originating file, alias bodies in
their declaration file, and generic actuals at their call site. Protect declaration
binders before imported-name lookup. Keep canonical report types distinct from
raw AST types: recursive layout/substitution must not remap an already resolved
declaration through a caller's imports. Autoloaded public prelude exports need an
explicit trusted environment. A mutable current-file cursor or qualified-leaf
fallback cannot establish these invariants. Preserve the immutable parsed AST.

The alias-definition prerequisite is implemented: `semantic/type_context.rs`
canonicalizes stored alias bodies and alias symbols in their defining source,
with protected binders and the explicitly selected prelude's public exports.
The resolver never reapplies caller imports inside those canonical bodies.
`semantic/declaration_types.rs` normalizes stored signatures, fields, payloads
and trait methods in their defining context, then refreshes imported copies.
Function parameter/return and retention seeds use source spans. This prerequisite
does not close namespace isolation.
Call-site types and source codegen still need coordinated scope migration. See
[the committed boundary](docs/internals/source-type-context.md) and the workspace `RESUME.md` (outside this repository)
for verification limits and unfinished work.

Preserve binder identity throughout name resolution. A qualified imported type
such as `own.Word` must not become the lexical generic parameter `Word` merely
because canonicalization removes its qualifier. Resolve source lookup and alias
expansion without reclassifying canonical names as caller binders. Stored generic
alias bodies must also distinguish their formal parameters from declarations
with the same spelling. Stored alias formals now use private, unspellable keys;
user-facing symbols retain readable names. Alias expressions must expand through
the authoritative table, not the display body. Preserve regressions for qualified
imports, nominal collisions, dynamic substitution and bare-alias arity.

Verify semantic analysis, deferred generic closure, raw constructor/static-call
codegen, headers and loader-backed LSP against the same identities. See
[the confirmed reproducer and regression requirements](docs/audits/2026-10-23-string-followups.md).
