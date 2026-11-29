# Quazi

**A small, strict systems language that compiles straight to native code.**

Quazi (`qz`) turns your code into native x86-64 executables with its own
backend and linker: no LLVM, no GCC, and on Linux no libc. You write a
C-like language with generics, traits, enums with pattern matching, closures
and automatic cleanup, and you get small, fast binaries.

```quazi
import std.io;

struct Point { x: i64, y: i64 }

fn distance2(a: Point, b: Point) i64 {
    const dx = a.x - b.x;
    const dy = a.y - b.y;
    dx * dx + dy * dy
}

fn main() i32 {
    const d = distance2(Point { x: 1, y: 2 }, Point { x: 4, y: 6 });
    io.println("squared distance: {d}");
    ret 0;
}
```

## Why Quazi

- **Native and self-contained.** A plain Linux program is one static
  executable built by `qz` alone; Windows (PE) and NetBSD are supported
  targets too.
- **Safe by default.** Values move unless they are `Copy`, borrows are
  checked, integer overflow is checked, and owned values are cleaned up
  automatically. Raw pointers live behind `unsafe`.
- **Expressive.** Generics with trait bounds, traits and `dyn` objects, enums
  with payloads and exhaustive `match`, closures, `?` error propagation,
  string interpolation, and lightweight `qo` coroutines.
- **Compile-time evaluation without new syntax.** A `const` is computed by
  the compiler whenever it can be, including calls of your own functions.
- **Batteries included.** A standard library for files, processes,
  networking and TLS, time, JSON/INI and more ([std](https://github.com/quazilang/std)),
  plus a test runner, formatter, documentation generator and language server.
- **Talks to C.** Call C functions, export Quazi functions, use `@repr(C)`
  layouts and generate C headers.

## Status

Quazi is young and experimental: it is fit for experiments and tools, not
yet for production systems.

**Plan completion: 99.3%.** **Remaining work: 0.7%.**

| Plan item | Implemented requirements | Complete | Remaining |
| --- | --- | --- | --- |
| Built-in linker | 8/9 | 88.9% | 11.1% |
| Ownership / RAII bytecode | 14/16 | 87.5% | 12.5% |

Each plan item weighs the same; the figures measure checklist coverage, not
remaining effort. Detailed notes and port reports: [docs/STATUS.md](docs/STATUS.md).

## Getting started

Build the compiler (Rust 2024 edition, latest stable):

```bash
git clone https://github.com/quazilang/quazistrap
cd quazistrap
cargo build --release   # the compiler is target/release/qz
```

Create and run a project:

```bash
qz new hello
cd hello
qz run
```

Or compile a single file: `qz build main.qz -o hello && ./hello`.

## A quick tour

```quazi
// Generics with a bound
fn largest[T: Ord](a: T, b: T) T {
    if a > b { ret a; }
    ret b;
}

// Enums with payloads and pattern matching
enum Shape { Circle(f64), Rect(f64, f64) }

fn area(shape: Shape) f64 {
    ret match shape {
        Circle(r) => 3.14159 * r * r,
        Rect(w, h) => w * h,
    };
}

// Errors are values: `?` returns early on Err
fn parse_port(text: str) Result[u16, ParseError] {
    const port = text.parse[u16]()?;
    Ok(port)
}

// Closures
fn apply_twice(f: fn(i32) i32, x: i32) i32 {
    ret f(f(x));
}

fn twelve() i32 {
    ret apply_twice(|x| x * 2, 3);
}
```

The [tutorial](docs/tutorial/README.md) walks through the language step by
step, and the [language reference](docs/language/README.md) covers every rule.

## Everyday tools

| Command | What it does |
| --- | --- |
| `qz new` / `qz init` | Create a project (binary or `--lib`) |
| `qz run` / `qz build` | Build and run, or build an executable, object, library or `.qzi` |
| `qz check` | Type-check without building |
| `qz test` | Run `@test` functions |
| `qz fmt` | Format source code |
| `qz doc` | Generate API documentation |
| `qz add` / `qz remove` | Manage dependencies (paths, Git, archives, QZI) |
| `qz header` | Generate a C header for exported functions |
| `qz lsp` | Language server for editors |

All commands and flags: [docs/CLI.md](docs/CLI.md). Editor support:
[docs/tooling](docs/tooling/README.md).

A project is described by `quazi.toml`:

```toml
[package]
name = "hello"
version = "0.1.0"

[dependencies]
utils = { path = "../utils" }
```

See [projects and manifests](docs/PROJECTS.md) and
[libraries and QZI](docs/LIBRARIES.md).

## Standard library

The standard library lives in its own repository,
[quazilang/std](https://github.com/quazilang/std); its README lists every
module. `Option`, `Result`, `String`, `Array`, `Box` and formatting come with
the compiler's prelude and need no import.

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

## Learn more

- [Documentation index](docs/README.md)
- [Tutorial](docs/tutorial/README.md) and [language reference](docs/language/README.md)
- [C interop](docs/FFI.md), [built-in linker](docs/LINKER.md), [bare metal](docs/BARE_METAL.md)
- [Design decisions](docs/decisions/README.md) and [change log](docs/changes/README.md)
- Compiler internals for contributors: [AGENTS.md](AGENTS.md) and [docs/internals](docs/internals/)

## License

BSD Zero Clause License. See [LICENSE](LICENSE).
