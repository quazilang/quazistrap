# quazilang bootstrap

**A fast, strict, and expressive systems independent programming language**

Quazilang (`qz`) compiles directly to native x86-64 binaries via its own backend powered by `iced-x86`. It features a clean C-like syntax, strong generics, trait-based polymorphism, move semantics, and a growing standard library. Plain Linux programs require no LLVM, GCC, system linker, or libc; explicitly requested native dependencies remain available through an external toolchain.

**Plan completion: 99.3%.**

**Remaining work: 0.7%.**

Completion of unfinished plan items:

| Plan item | Implemented requirements | Complete | Remaining |
| --- | --- | --- | --- |
| Built-in linker | 8/9 | 88.9% | 11.1% |
| Ownership / RAII bytecode | 14/16 | 87.5% | 12.5% |

Revalidated on 2026-10-25 for the
[declaration-type context prerequisite](docs/changes/2026-10-24-declaration-type-context.md) and
[runtime String checkpoint](docs/changes/2026-10-23-runtime-string-abi.md), using the
[requirement checklist](docs/audits/2026-10-20-readme-plan-checklist.md).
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
([change record](docs/changes/2026-11-08-source-type-visibility.md)).
Every `std` module now passes ownership analysis: examples 26 (HTTP) and 31 (UDP)
build and run end to end after retention, diverging-branch move and module-local
call fixes ([change record](docs/changes/2026-11-08-std-net-ownership.md)).
Functions may end with a tail value and `if` with `else` is an expression
([D-017](docs/decisions/expression-oriented-blocks.md)); both are parsed into
the existing `ret`/`match` forms and pass native, source-removed QZI and COFF runs.
QZC34 rebuilds older source caches; QZI14 remains Unverified. Numeric coercion/normalization, effects,
recursive destruction and artifact certification remain open. Ownership stays
9/16; LSP stays 16/20. On 2026-11-08 the maintainer removed the macOS Mach-O
backend from the plan, leaving a 32-item, 75-requirement rubric.
Statuses and percentages are refreshed before committing.
A read-only method receiver no longer keeps a temporary argument borrow alive
after the call statement. A live reference result still keeps its source
borrowed. This corrects loan tracking within the existing ownership milestone.
The [source ownership graph](docs/internals/source-control-flow.md) records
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
per-target builds or a merge ([contract](docs/internals/qzi.md)).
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
([change record](docs/changes/2026-11-10-numeric-casts.md)); this strengthens
correctness without completing another checklist requirement. Integer
arithmetic is now checked ([D-022](docs/decisions/checked-integer-arithmetic.md)):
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

---

## Features

- **Self-contained Linux binaries** — emits and links static x86-64 ELF executables in-process, with no LLVM, system linker, libc, or CRT by default
- **Generics** — `fn max[T](a: T, b: T) T` with compile-time monomorphization and trait bounds (`fn code[T: Hash + Eq](x: &T)`)
- **Traits** — `trait Foo { fn method(...) ...; }` with `impl Foo for Bar`
- **Enums with payloads** — `enum Option[T] { Some(T), None }` + `match`
- **Move semantics** — non-primitive types are moved by default, borrow with `&`
- **First-class functions & closures** — `|x, y| x + y` stored as `fn(i32, i32) i32`
- **Unsafe system** — `unsafe fn` / `unsafe { ... }` for raw pointer work
- **Modules and libraries** — dotted imports, `pub import`, downloadable dependencies, and compiled QZI libraries (one QZI per project: shared code once, target-specific code conditional)
- **Native test runner** — `@test` discovery with isolated `qz test` execution
- **LSP support** — hover, diagnostics, go-to-definition, completion, formatting
- **Cross-platform** — Linux (ELF), Windows (PE), and experimental NetBSD 11.0/amd64 (ELF with `libc.so.12`) targets

---

## NetBSD 11.0 port (experimental)

Native x86-64 NetBSD 11.0 builds are supported via the built-in ELF linker
(`libc.so.12`) or an external linker when native dependencies require one.
On an actual NetBSD 11.0/amd64 host, the 2026-11-03 example audit reported
**33/39 QZI compilations**, **31/39 native executable builds**, and
**32/32 attempted runtime checks passing** (including the INI library test
suite). This is an experimental port, **not** a claim that every example or
standard-library API works on all three operating systems.

See [NetBSD 11.0 port status, known bugs, and next steps](docs/changes/2026-11-03-netbsd11-port.md).

---

## Install & Build

Building the compiler requires **Rust 2024 edition** (latest stable recommended).
Plain x86-64 Linux and Windows Quazi builds need no system linker or C
toolchain. Static ELF `.a` archives link in process too; native C sources,
shared libraries, and explicit `-l` dependencies may use corresponding
external tools.

```bash
git clone https://github.com/quazilang/quazistrap
cd quazistrap
cargo build --release
```

The binary is at: `target/release/qz`

---

## Quick Start

Create a new project:

```bash
qz new my_app
cd my_app
qz run
```

Or compile a single file:

```bash
qz build src/main.qz -o hello
./hello
```

---

## Language Syntax

```quazi
import std.io;

fn main() i32 {
    io.println("Hello, Quazilang!");
    ret 0;
}
```

```quazi
// Generics
fn max[T](a: T, b: T) T {
    if a > b { ret a; }
    ret b;
}

// Structs with methods
struct Vec2 { x: f64, y: f64, }
impl Vec2 {
    fn dot(self: Vec2, other: Vec2) f64 {
        ret self.x * other.x + self.y * other.y;
    }
}

// Enums + pattern matching
enum Shape { Circle(f64), Rect(f64, f64), }
fn area(s: Shape) f64 {
    match s {
        Shape.Circle(r) => 3.14159 * r * r,
        Shape.Rect(w, h) => w * h,
    }
}

// Closures
var double: fn(i32) i32 = |x| x * 2;

// Unsafe raw pointer work
unsafe fn memzero(p: *u8, len: usize) void {
    var i: usize = 0;
    for (i < len) { *p = 0; p++; i++; }
}
```

### String escapes

Ordinary double-quoted strings support C- and Rust-style escapes:

| Escape | Value |
|--------|-------|
| `\0` | Null (`U+0000`) |
| `\a`, `\b`, `\e`, `\f`, `\v` | Bell, backspace, escape, form feed, vertical tab |
| `\n`, `\r`, `\t` | Newline, carriage return, tab |
| `\\`, `\"`, `\'`, `\?` | Literal punctuation |
| `\xNN` | Exactly two hexadecimal digits; ASCII range `00`–`7F` |
| `\ooo` | One to three octal digits |
| `\uNNNN`, `\UNNNNNNNN` | C-style 4- or 8-digit Unicode scalar |
| `\u{H...}` | Rust-style Unicode scalar with one to six hex digits; `_` separators allowed |
| Backslash + newline | Continue the string, ignoring following whitespace |

Malformed and unknown escapes are compile errors. Backtick raw strings preserve
all characters exactly, never decode escapes, and may span lines:

```quazi
const escaped = `\n\e\x41\u{41}`;
const message = `first line
second line`;
```

An unterminated raw string is a compile error.

### String types

- `str` is an immutable borrowed UTF-8 view. String literals have this type.
  It does not own or free its bytes. A `str` is a pointer and a byte length
  ([D-030](docs/decisions/fat-str.md)): `bytes_len()` is O(1), an embedded
  `\0` is ordinary text, and no terminating NUL is guaranteed (use
  `std.ffi.CString` for C).
- `&str` currently has the same representation and accepted operations as
  `str`; it makes borrowing explicit for readers and future lifetime checking.
- `String` owns a UTF-8 allocation and stores data, byte length, and capacity.
  Local `String` values are automatically freed; use `.as_str()` to borrow one
  without transferring ownership.

---

## CLI Reference

```
qz build [source.qz|program.qzi|native.o ...] [-o out] [-i] [-c] [-r] [-s]
         [--bin name|--lib] [--target x86_64-linux|x86_64-windows]
         [--linker builtin|path] [-L dir] [-l name]
         [--static-lib|--shared-lib] [--no-incremental]
         [--silent|--no-progress] [--no-color] [--no-unicode]
qz run [source.qz|program.qzi|native.o ...]  # build and run; project if omitted
qz run --jit [...]        # experimental: link in memory and run inside qz (Linux, NetBSD, Windows)
qz header [file ...] [-o quazi.h] [--target x86_64-linux|x86_64-windows]
qz check                  # type-check every artifact without compiling
qz doc                    # Markdown API pages for public declarations (build/doc)
qz test [filter]          # run @test functions from src/ and tests/
qz test --target x86_64-netbsd --no-run  # build the runners for another OS
qz fetch                  # download, verify, and lock dependencies
qz deps                   # show resolved dependency sources
qz add <path-or-url> [--alias name]  # infer package name and add dependency
qz remove <name>          # remove dependency
qz fmt [--check] [files]  # canonical layout of .qz files (docs/tooling/formatter.md)
qz clean                  # remove build artifacts
qz new <name> [--lib]     # scaffold a new project
qz init [--lib]           # init in current directory
qz lsp                    # start language server
```

`qz new` and `qz init` initialize a Git repository when Git is available and
create a project `.gitignore` for `build/` and native/QZI artifacts.
`quazi.lock` stays tracked for reproducible dependency builds.

`qz add ../math` reads the local package name from `quazi.toml`.
`qz add https://host/math.git --type git` derives an identifier from the URL,
and `qz add ../math --alias numbers` selects a different import name while
retaining the discovered package identity in `quazi.lock`; no separate
`package` manifest field is required.
then validates it against downloaded package metadata. Git `--version` accepts
a tag, commit hash, or `latest`.

Project builds use QZC v39 at `build/quazi/<target>/<artifact>/incremental.qzc`.
Exact hits reuse linked QZI; partial hits restore unchanged pre-WPO functions,
compile changed files, and rerun full WPO. Progress reports hit/partial/miss,
restored/compiled function counts, and cache writes.
For `qz build -i`, an exact hit reuses the QZI after resolving imports and
skips analysis and bytecode generation. A changed input triggers one full build.
Pass `--no-incremental` to bypass both reads and writes. See
[Libraries, QZI, and incremental builds](docs/LIBRARIES.md) for dependency TOML,
QZI library rules, lockfile behavior, and cache guarantees.

`qz header` reads the current project when no files are supplied and emits the
public C surface formed by `@export` functions and their C-compatible type
dependencies. Select `x86_64-linux` or `x86_64-windows` explicitly so `@cfg`,
`c_long`, packing, and alignment match the intended consumer. The result can be
included from either C or C++ and does not require compiling or linking the
Quazi project.

**Flags:**
- `-i` — emit `.qzi` bytecode only (no backend)
- `-c` — emit `.o` object file only (no linker)
- `-r` — run the emitted binary after `qz build`
- `-s` — strip symbols
- `--static-lib` / `--shared-lib` — emit a native static or shared library
- `--no-incremental` — bypass reads and writes of the project QZC cache
- `--linker builtin` — require the in-process ELF/PE linker
- `--linker <path>` — explicitly use an external linker
- `--jit` (`qz run` only, experimental) — link with the built-in linker into memory and run the
  program inside the `qz` process without writing an executable (Linux x86-64 targets; no
  external linker or shared libraries; `.a` archives are fine); `qz` exits with the program's status
- `-L <dir>` / `-l <name>` — opt into a native library search path/library

- `-q`, `--silent` — emit nothing for successful builds; errors still print
- `--no-progress` â€” hide stages and print only `built <name>` on success
- `--no-color` â€” remove ANSI color from progress and diagnostics
- `--no-unicode` â€” use ASCII headers, trees, and `[ok]`/`[fail]` markers

**Environment variables:**
- `QUAZI_LINKER=builtin` — require the in-process ELF/PE linker
- `QUAZI_LINKER=/path/to/linker` — select an external linker
- `QUAZI_TRACE=1` — enable panic and crash backtraces with function names
- `QUAZI_TRACE=2` — also print the general registers at a crash (Linux)

---

## Built-in Linker and Runtime

On x86-64 Linux and Windows, ordinary builds use Quazi's in-process linker.
Linux emits static ELF; Windows emits PE32+ with direct Win32/Winsock imports.
Compiler objects and supported native objects may be combined:

```bash
qz build src/main.qz native/helper.o -o app
qz build program.qzi native/helper.o -o app
qz run program.o helper.o
```

No library is implicit. In particular, libc and libm are not linked merely
because they exist on the host. Passing `-l`, a shared-library input,
or an explicit external linker path selects the external
linking path. `--linker builtin` rejects unsupported native flags instead of
silently falling back. To use libc intentionally:

```bash
qz build src/main.qz -l c -o app
# or choose the exact linker as well:
qz build src/main.qz --linker ld.lld -l c -o app
```

The compiler embeds only the pure-assembly Linux runtime routines referenced
by the program. This currently covers allocation, memory/string primitives,
and numeric formatting; allocation calls `mmap`/`munmap` directly.

The linkers target x86-64 ELF and PE/COFF. Mach-O, archives, shared objects,
TLS, linker scripts, and general-purpose native compatibility remain external
linker territory. See [docs/LINKER.md](docs/LINKER.md).

---

## Project Config (`quazi.toml`)

```toml
[package]
name = "hello"
version = "0.1.0"

[[bin]]
name = "hello"
path = "src/main.qz"

[dependencies]
utils = { path = "../utils", version = "0.1.0" }
```

If a `quazi.lock` file exists, it pins dependency versions. It is created automatically on first build when dependencies are present.

See [project and manifest documentation](docs/PROJECTS.md) and
[`std.net` documentation](docs/NETWORK.md).

---

## Standard Library

| Module | Description |
|--------|-------------|
| `std.io` | `println`, `print`, `eprintln`, `read_line` |
| `std.math` | Dependency-free GCD/LCM, combinatorics, floating arithmetic, trig, powers, roots, and logarithms |
| `std.fmt` | `format("{}", ...args)` — `{}` placeholder formatting; any function can take `...args: Display` and forward `...args` |
| `std.string` | `String`: owned heap string with automatic lexical cleanup |
| `std.collections.array` | `Array[T]`: dynamic array with index, push, iteration |
| `std.collections.map` | Hash map with open-addressing |
| `std.collections.set` | Hash set |
| `std.fs` | Cross-platform owned files, whole-file reads, paths, and metadata |
| `std.net` | TCP, HTTP/1.1 requests, and local server support |
| `std.os` | Cross-platform environment, hostname, memory, process, and OS queries |
| `std.thread` | spawn/join |
| `std.option` | `Option[T]` + `?` operator |
| `std.result` | `Result[T, E]` + `?` operator |
| `std.box` | `Box[T]`: heap-allocated single value |
| `std.panic` | `panic("msg")` with file/line injection |
| `std.ffi` | C types (`c_int`, `c_char`, `va_list`), `CString`, `CStr`, `nullptr` |

---

## Examples

| Example | Description |
|---------|-------------|
| [`01-hello-world`](examples/01-hello-world/) | Minimal "Hello, world!" |
| [`02-struct-methods`](examples/02-struct-methods/) | Structs and inherent methods |
| [`03-enum-pattern-matching`](examples/03-enum-pattern-matching/) | Payload enums and matching |
| [`04-closures`](examples/04-closures/) | First-class functions and closures |
| [`05-generics`](examples/05-generics/) | Generic functions |
| [`06-panic-and-backtrace`](examples/06-panic-and-backtrace/) | Panic diagnostics and backtraces |
| [`07-no-standard-library`](examples/07-no-standard-library/) | Direct intrinsic without std convenience |
| [`08-dynamic-arrays`](examples/08-dynamic-arrays/) | Owned `Array[T]` usage |
| [`09-modules-and-imports`](examples/09-modules-and-imports/) | Multi-file modules and selected imports |
| [`10-bitwise-operations`](examples/10-bitwise-operations/) | Masks, shifts, bitwise operators |
| [`11-conditional-branches`](examples/11-conditional-branches/) | `if`, `else if`, `else` |
| [`12-loop-control`](examples/12-loop-control/) | `break` and `continue` |
| [`13-command-line-arguments`](examples/13-command-line-arguments/) | Arguments via `Array[str]` |
| [`14-console-input`](examples/14-console-input/) | Fallible console input |
| [`15-boolean-logic`](examples/15-boolean-logic/) | Short-circuit boolean operators |
| [`16-module-visibility`](examples/16-module-visibility/) | Public API and private implementation |
| [`17-constant-expressions`](examples/17-constant-expressions/) | Application calculations with constants |
| [`18-string-formatting`](examples/18-string-formatting/) | Formatting, raw strings, ANSI, escapes |
| [`19-c-interop`](examples/19-c-interop/) | Calling C and exporting Quazi functions |
| [`20-c-variadic-functions`](examples/20-c-variadic-functions/) | C-style variadic `@api` with `printf` |
| [`21-c-abi-aggregates`](examples/21-c-abi-aggregates/) | Aggregates, callbacks, globals, exports |
| [`22-quazifetch-demo`](examples/22-quazifetch-demo/) | Portable OS/CPU/memory information |
| [`23-standard-library-tour`](examples/23-standard-library-tour/) | Unicode strings, parsing, results, math |
| [`24-local-library`](examples/24-local-library/) | Source/QZI library artifact |
| [`25-local-dependency`](examples/25-local-dependency/) | Relative dependency and QZC cache |
| [`26-http-client-server`](examples/26-http-client-server/) | HTTP client and local server |
| [`27-text-and-math`](examples/27-text-and-math/) | Unicode text, checked parsing, practical math |
| [`28-git-library-dependency`](examples/28-git-library-dependency/) | Git dependency and repeated recursive factorial calls |
| [`33-ini-library`](examples/33-ini-library/) | Source-backed INI parsing library |
| [`34-ini-parser`](examples/34-ini-parser/) | Local INI dependency with executable checks |

String indexing/slicing, checked parsing, numeric methods, math accuracy goals,
automatic cleanup, and Windows UTF-8 console behavior are documented in
[Primitive APIs and portable text output](docs/PRIMITIVE_APIS.md).

Complete reference: [docs/README.md](docs/README.md). Full curriculum:
[examples/README.md](examples/README.md).

---

## Architecture

```
source → Loader → Lexer → Parser → Analyzer → Codegen → Backend (iced-x86) → .o → Linker → binary
```

The loader visits each source dependency once and reuses the merged parse for
dependency symbol discovery. Whole-program reachability maintains a call-edge
adjacency index, so tree shaking and codegen walk the used graph in `O(V + E)`
instead of rescanning every edge for every reachable function. This cache is
per compilation; persistent incremental artifact caching may be added
separately.

For full technical details, see [AGENTS.md](AGENTS.md).

---

## License

This project is licensed under the **BSD Zero Clause License**.  
See [LICENSE](LICENSE) for details.
