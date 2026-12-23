# Quazi Bootstrap

**A small, strict general-purpose programming language that compiles straight
to native code, built around one portable format: QZI.**

Quazi Bootstrap (`qz`) is the Quazi compiler. It turns your code into native
x86-64 executables with its own backend and linker: no LLVM, no GCC, and on
Linux no libc. You write a C-like language with generics, traits, enums with
pattern matching, closures and automatic cleanup, and you get small, fast
binaries.

Underneath, every Quazi program and library compiles to **QZI**, the
language's universal portable format. A `.qzi` file is at once a program you
can run, a library others depend on without its source, a module with a
typed interface, and the compiler's intermediate representation, from which
`qz` produces native code for each target.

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

- **One portable format.** QZI is the foundation of Quazi's portability:
  build once, then run the same `.qzi` directly, link it as a dependency, or
  turn it into a native Linux, Windows or NetBSD executable. A QZI library
  carries a machine-checked ownership certificate, so the safety checks
  still hold without its source.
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

Readiness is reported as three separate measures, not one percentage.

| Measure | Status |
| --- | --- |
| Implementation | Original compiler checklist complete except the borrow checker plan item ([D-038](docs/decisions/borrow-checker-completion.md)): 52/54 D-038 items closed (open: 11 full audit, 53 remaining "not yet" diagnostics) |
| Verification | Every closed item has positive and negative regressions and passed the full suite (`cargo test`, `scripts/check_*.py`, std tests and valgrind); the independent borrow-checker audit (item 11) is in progress: round 1 done (seven unsafe programs found and fixed), round 2 done (twenty-five unsafe or leaking programs found and fixed, nine of them by the review of the round's fixes; some false positives open), round 3 done (five unsafe or leaking program families found and fixed; its independent review found three more, fixed; false positives open); `ref` pattern bindings (D-047) reviewed independently, three unsafe forms found and fixed; fixed-array element moves (D-048) reviewed independently, two unsafe forms found and fixed; focused audit of item 8 (nested aggregates, generics, closures, `dyn`, indirect calls) found two unsafe families, fixed, re-audit pending; the review of per-specialization result retention found two older unsafe forms (overloaded `Index` results, generic parameters named like types), fixed; full verification of the inert-call precision change (C20f) exposed one older unsafe form (a `ref` binding of a reference parameter stored into another parameter), fixed; user `@intrinsic` declarations must be `unsafe fn` and an `unsafe fn` is no longer a safe `fn` value (two ways to free live memory from safe code, reviewed); false-positive fixes of 2026-12-22 (reference-slot precision, `*pp` writes, generic wrappers, format calls) were each reviewed independently, and the reviews found three unsafe forms in them (slices of `&&T`, slot writes in loops, slot writes through a merged pointer), fixed before commit; the C18 re-audit of item 8 (seven rounds) found two unsafe families (stores through `&r!` into a reference variable's own slot; values rebound later in a loop body, pre-existing), fixed, last round clean; a fresh independent re-audit found one more pre-existing unsafe family (loans ended before a `break`/`continue` edge), fixed, its follow-up round clean; a second fresh re-audit (~100 programs) found no hole, closing item 8; evaluating `qo` arguments in the spawning context (C20h) was reviewed in four rounds, which found and got fixed a writable hidden argument name (a D-036 bypass), borrows lost through a bound closure (use after free) and a leak; testing it exposed an older unsafe form (closures sharing a captured `Copy` match binding), fixed separately; `void` assignment match arms (C20bi) were reviewed in two rounds, which found no unsafe program it accepts and exposed an older unsafe form (`void` call arguments, C20ea); C20ea (`void` arguments and zero-sized elements, QZI format 21) was reviewed in two rounds, which found and got fixed four more zero-sized storage paths and exposed an older double free through `dyn` calls (C20eb, fixed and reviewed by a three-lens workflow that found no unsafe program); evaluating call arguments in written order, named ones included (C20dz), was reviewed in two rounds: round 1 found the variadic, named-tail and format-method paths still in declared order (use after free), fixed; round 2 found no defect in it and exposed two older unsafe format forms (C20ed open); C20ec (format values run in written order, and values no `{}` takes are evaluated) was reviewed by a cloud review that found two regressions, fixed: `void` arguments of format methods and forwarded tails without a `{}`; testing C20ec exposed two older unsafe format forms (C20ef: a closure placeholder changing a copy of a capture; a `Display` value shown after a later argument changed or freed it), fixed and reviewed in fourteen rounds (the last found nothing caused by the fix), which found false rejections, a register-budget regression, a leak on an isolated panic and older copy-changing closure forms, all fixed, and older defects (C20eg, C20eh, C20ei, C20ej, C20ek, C20el, C20em, C20eo, C20ep, C20eq, C20er, C20es, C20et, C20eu, C20ew, C20ex open; C20ev fixed: a function value keeps every reference of its signature and references do not cast, reviewed in seven rounds, which found reference and aggregate casts that added `!`, reinterpreted values or hid loans, `str`-view and type-parameter layouts and alias-typed C function pointer casts, all fixed, and older holes C20ez, C20fa, C20fb, C20fc and the for-each defect C20fd, open; C20en fixed: a trait implementation must keep every `&T`/`&T!` of the trait exactly, reviewed in three rounds, which found function-typed parameters, both-way type arguments and `&str!` results, all fixed, and the older `&str!` to `&str` conversion C20ey, open) |
| Production-readiness blockers | Borrow checker not fully audited (D-038 item 11; some false positives open); 15 confirmed memory-safety holes open (C20ed, C20ei, C20ej, C20ek, C20eq, C20er, C20es, C20et, C20eu, C20ew, C20ey, C20ez, C20fa, C20fb, C20fc: unsafe programs accepted); native Windows (tiny11 VM) runs the linker matrix, the codec matrix (`check_deserialize.py --windows-run`), the whole std suite and every std target matrix |

Detailed notes and port reports: [docs/STATUS.md](docs/STATUS.md).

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

## Learn the language

New to Quazi? The [quick tour](docs/QUICK_TOUR.md) shows the language in
ten minutes with small complete programs. The [tutorial](docs/tutorial/README.md)
walks through it step by step, and the [language reference](docs/language/README.md)
covers every rule.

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

## Learn more

- [Documentation index](docs/README.md)
- [Quick tour](docs/QUICK_TOUR.md), [tutorial](docs/tutorial/README.md) and [language reference](docs/language/README.md)
- [C interop](docs/FFI.md), [built-in linker](docs/LINKER.md), [bare metal](docs/BARE_METAL.md)
- [Design decisions](docs/decisions/README.md) and [change log](docs/changes/README.md)
- Compiler internals for contributors: [AGENTS.md](AGENTS.md) and [docs/internals](docs/internals/)

## License

BSD Zero Clause License. See [LICENSE](LICENSE).
