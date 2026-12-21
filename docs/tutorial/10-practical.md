# Chapter 10: Building a complete program

This chapter puts together everything from the tutorial into a realistic
program: a command-line byte-position indexer that reads a file and reports
how many byte positions it indexed with the `usize`-keyed `Map`; a
word-frequency table would use `HashMap[String, usize]` the same way.

## The program

This program reads a text file, records every byte position in a `Map`, and
prints the number of indexed positions:

```quazi
// tutorial: runnable
import std.io;
import std.fs;
import std.collections.Map;

fn index_positions(text: str) Map {
    var counts = Map.new().unwrap();
    for i : 0..text.bytes_len() {
        counts.insert(i, 1).unwrap();
    }

    ret counts;
}

fn main(args: Array[str]) i32 {
    // Check arguments
    if (args.len() < 2) {
        io.errln("Usage: byte-index <file>");
        ret 1;
    }

    const indexed: i32 = match fs.read_to_string(args[1]) {
        Ok(content): index_positions(content.as_str()).len() as i32,
        Err(_): -1,
    };
    if (indexed < 0) {
        io.errln("Cannot read input file");
        ret 1;
    }
    io.println("Indexed {} byte positions", indexed);
    ret 0;
}
```

## Project setup

```bash
qz new byte-index
```

Edit `src/main.qz` with the code above, then:

```bash
qz run -- myfile.txt
```

## Concepts used

This program demonstrates:

- **Imports** — `std.io`, `std.fs`, `std.collections.Map`.
- **Functions** — `index_positions` encapsulates logic.
- **Variables** — `var` for mutable state and `const` for results.
- **Control flow** — `for` range loops and `if` conditions.
- **Pattern matching** — `match` on `Result`.
- **Error handling** — `Result[String, FsError]` from file operations.
- **Collections** — `Map` for byte-position indexing.
- **Command-line arguments** — `main(args: Array[str])`.
- **String operations** — `bytes_len()` and `as_str()`.

## Testing

Add tests alongside the application:

```quazi
// tutorial: fragment — requires the surrounding chapter context.
@test
fn empty_text_has_no_positions() void {
    const counts = index_positions("");
    if (counts.len() != 0) {
        panic("expected empty map for empty text");
    }
}
```

Run tests:

```bash
qz test
```

## Building an application

```bash
qz build
```

The compiler does not currently expose a release-profile flag. `qz build`
produces the normal native artifact; use `qz build -s` only when stripping
debug symbols is appropriate. Note that `qz build -r` means **run after a
successful build**, not a release build.

## Cross-platform builds

Build for Windows from a Linux host:

```bash
qz build --target x86_64-windows
```

Use `@cfg` for platform-specific code:

```quazi
// tutorial: fragment — requires the surrounding chapter context.
@cfg(target_os="windows")
fn path_separator() str { ret "\\"; }

@cfg(target_os="linux")
fn path_separator() str { ret "/"; }
```

## Measuring elapsed work

Use `std.time` only for elapsed-time measurements. Its `Instant` values are
monotonic and deliberately are not calendar timestamps, so do not use them for
file names, logs that need a date, or serialized deadlines.

```quazi
// tutorial: fragment — add imports and handle TimeError in the surrounding application.
import std.time.Instant;

const started = Instant.now()?;
index_positions(content.as_str());
const elapsed = started.elapsed()?;
```

See [`std.time`](../api/time.md) for the checked `Duration` arithmetic and
platform-resolution limits.

## Networking and background work

The current networking surface is blocking IPv4 TCP/UDP plus small HTTP/1.1
helpers. Start with the documented request and response types in
[`std.net`](../api/net.md), and set response-size limits before reading
untrusted peers. Socket read/write timeouts are available, and
[`std.tls`](../api/tls.md) provides verified TLS client streams and HTTPS on
Linux and NetBSD (system OpenSSL 3) and Windows (Schannel); IPv6 is not yet
available.

`std.thread` is experimental: `thread.spawn(|| work())` returns a
`JoinHandle` whose `join` gives the result or `ThreadError.Panicked`, a
dropped handle joins its thread, cancellation is cooperative, and the prelude
`Channel[T]` connects threads. Read the contract in
[`std.thread`](../api/thread.md) before using it; most applications should keep
their first projects single-threaded or use `qo` qoroutines.

`std.process` starts programs without a shell. On Linux, `process.Command`
finds the program in `PATH`, sets arguments, a working directory and
environment variables, and returns the exit status; together with
`fs.read_dir` it replaces small shell scripts (see
[example 38](../../examples/38-shell-scripting/README.md) and
[`std.process`](../api/process.md)). On Windows the same API starts processes
through `CreateProcessW`.

## Debugging failures

Use `qz check` for type diagnostics before a native build, and reduce failures
to the smallest complete program. The [diagnostics guide](../guides/diagnostics.md)
explains error locations, warning codes, and source snippets. For tests, use
the chapter's `@test` pattern and run `qz test`; do not depend on elapsed-time
thresholds or host-local configuration in a test.

## What to explore next

Now that you have completed the tutorial, explore these resources:

- [Language specification](../language/README.md) — complete language
  reference.
- [Standard-library API](../api/README.md) — every public module documented.
- [Practical guides](../guides/README.md) — projects, testing, FFI, and
  diagnostics.
- [Examples](../../examples/README.md) — 38 runnable example projects.
- [C interoperability](../FFI.md) — calling C code and exporting to C.
- [Tooling](../tooling/README.md) — LSP, Tree-sitter, and editor setup.
