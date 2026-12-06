# Command-line reference

Audience: Quazi users. A short overview is in the [README](../README.md).

## Commands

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
qz fmt [--check] [options] [files]  # layout of .qz files; options/[fmt] select rules (docs/tooling/formatter.md)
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
[Libraries, QZI, and incremental builds](LIBRARIES.md) for dependency TOML,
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
- `QZ_LINKER=builtin` — require the in-process ELF/PE linker
- `QZ_LINKER=/path/to/linker` — select an external linker
- `QZ_TRACE=1` — enable panic and crash backtraces with function names
- `QZ_TRACE=2` — also print the general registers at a crash (Linux)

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

The linkers target x86-64 ELF and PE/COFF. Archives, shared objects,
TLS, linker scripts, and general-purpose native compatibility remain external
linker territory. See [docs/LINKER.md](LINKER.md).
