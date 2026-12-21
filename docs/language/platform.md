# Platform and target behavior

Audience: language users and implementers.

## Supported targets

Quazi currently supports three production target triples:

| Target | Architecture | OS | ABI |
| --- | --- | --- | --- |
| `x86_64-linux` | x86-64 | Linux | SysV |
| `x86_64-windows` | x86-64 | Windows | Win64 |
| `x86_64-netbsd` | x86-64 | NetBSD 11 | SysV |

`x86_64-none` builds freestanding code without an operating system
([bare metal](../BARE_METAL.md)).

Select a target with `--target`:

```bash
qz build src/main.qz --target x86_64-linux
qz build src/main.qz --target x86_64-windows
qz build src/main.qz --target x86_64-netbsd
```

The default target matches the host system.

## Conditional compilation

`@cfg(key="value")` gates declarations and imports on the build target:

```quazi
@cfg(target_os="windows") fn separator() str { ret "\\"; }
@cfg(target_os="linux") fn separator() str { ret "/"; }
```

At item level each declaration carries its own `@cfg` (an item-level block
is not accepted, see [attributes](attributes.md)); imports work the same way:

```quazi
@cfg(target_os="windows")
import std.windows;
@cfg(target_os="windows")
const platform_name: str = "Windows";
```

Conditional imports are excluded from dependency discovery when the condition
does not match, preventing cross-platform dependencies from loading on
incompatible targets.

### Available keys

| Key | Supported values |
| --- | --- |
| `target_os` | `"linux"`, `"windows"`, `"netbsd"`, `"none"` |
| `target_arch` | `"x86_64"` |
| `target_abi` | `"sysv"`, `"win64"` |
| `target_family` | `"unix"` (Linux, NetBSD), `"windows"` |

## Platform-specific behavior

### Integer sizes

`isize` and `usize` are 64 bits on all currently supported targets (x86-64).

### Integer division

Integer division by zero panics with `"integer division by zero"`. Integer
remainder by zero panics with `"integer remainder by zero"`. With
`std = false`, the panic runtime is omitted and behavior falls back to the
target's hardware divide trap.

### Floating-point division

IEEE-754 behavior on all targets. Division by zero produces signed infinity;
`0.0 / 0.0` produces NaN.

### Console I/O

On Linux and NetBSD, console I/O uses UTF-8 through file descriptors.

On Windows, `std.io` distinguishes a console from a redirected handle:

- Consoles receive UTF-16 through `WriteConsoleW`.
- Files and pipes receive UTF-8 through `WriteFile`.

This prevents box-drawing characters from displaying incorrectly in Windows
terminals.

### File system

`std.fs` operations use Linux syscalls on Linux, NetBSD libc on NetBSD and
Win32 APIs on Windows.
Path separators, file metadata, and directory iteration adapt to each
platform.

### Networking

`std.net` uses raw syscalls on Linux, NetBSD libc on NetBSD and Winsock
(`ws2_32`) on Windows. TLS client streams and HTTPS are in
[`std.tls`](../api/tls.md): the system OpenSSL 3 on Linux and NetBSD and
Schannel on Windows. `std.net.send_url` itself does not do TLS: an `https`
URL returns `TlsUnavailable` (use `std.tls.send_url`). IPv6 is not yet
available.

### Sleep and time

`std.os.sleep` uses the `nanosleep` syscall on Linux, libc `nanosleep` on
NetBSD and `Sleep` on Windows.
Windows sleep durations above `0xFFFFFFFE` milliseconds are split into finite
chunks; `0xFFFFFFFF` is reserved for the infinite sentinel.

Monotonic time uses `clock_gettime(CLOCK_MONOTONIC)` on Linux and NetBSD and
`GetTickCount64` on Windows.

### Process and OS information

`std.os` functions select the appropriate platform implementation
automatically. Functions without a Windows equivalent return documented
sentinel values (typically `-1`).

## Linker behavior

Plain Linux and Windows binaries use in-process ELF/PE linkers with no
implicit native libraries. NetBSD binaries use an in-process ELF linker too;
they always link the system `libc.so.12`, through which std reaches the
kernel. The built-in linker is selected by default or
explicitly with `--linker builtin`.

Archives, shared libraries, `-l` flags, an explicit linker path, or
`QZ_LINKER` select an external linker (`ld.lld`/`mold`/`ld` on Linux,
`lld-link`/`link` on Windows). libc/CRT libraries are never added
implicitly; `libc = true` in `quazi.toml` is an explicit opt-in.

## Implementation-defined behavior

- Struct layout (without `@repr(C)`) is compiler-defined and not stable.
- Integer arithmetic is checked: overflow panics, constant overflow is a
  compile error ([D-022](../decisions/checked-integer-arithmetic.md)).
- `f64` math functions in `std.math` are lightweight approximations, not
  correctly rounded scientific implementations.
- ASCII-only case conversion until Unicode tables are shipped.
- `{}` formats an `f64` with at most six fractional digits, trailing zeros
  removed; magnitudes of at least `1e18` use `e+N` and nonzero magnitudes
  below `1e-4` use `e-N` with a six-digit mantissa (`2.5e-7`, never `0`).
  `{:.N}` always prints fixed notation with `N` fractional digits.

## Experimental and incomplete features

The following features exist but have known limitations:

- **Concurrency**: `std.thread` spawns OS threads with typed results
  (`JoinHandle[T]`), joins on drop, returns panics from `join()`, supports
  cooperative cancellation, `Mutex`, `AtomicI64` and channels
  ([thread](../api/thread.md)); moving owned values into threads waits for
  D-014 (D-007).
- **Serialization**: `@derive(Serialize, Deserialize)` with `std.codec`
  covers named non-generic structs with nested structs, `Array[T]` and
  `Option[T]` fields; generic structs, borrowed `str` fields and nested
  `Array`/`Option` are rejected ([codec](../api/codec.md)).
- **Generic storage**: Values wider than 255 register slots require an
  explicit indirect-value design that is not yet implemented.
