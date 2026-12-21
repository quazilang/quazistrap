# Attributes

Audience: language users and implementers.

## Syntax

Attributes use the form `@name` or `@name(arguments...)`. Arguments are
string or integer literals, identifiers, or named values (`name="value"`).
The parser preserves attributes it does not recognize; it does not maintain a
whitelist.

## Conditional compilation

### `@cfg(key="value")`

Conditionally includes declarations based on the build target:

```quazi
@cfg(target_os="windows") fn separator() str { ret "\\"; }
@cfg(target_os="linux") fn separator() str { ret "/"; }
```

Block form, for statements inside a function body:

```quazi
fn platform_name() str {
    var name: str = "other";
    @cfg(target_os="windows") {
        name = "Windows";
    }
    ret name;
}
```

At item level, put `@cfg` on each declaration; an item-level block is not
accepted.

Supported keys:

| Key | Values |
| --- | --- |
| `target_os` | `"linux"`, `"windows"` |
| `target_arch` | `"x86_64"` |
| `target_abi` | `"sysv"`, `"win64"` |
| `target_family` | `"unix"` (Linux, NetBSD), `"windows"` |

`@cfg` on imports excludes disabled dependencies from target-aware discovery.

## C interoperability

### `@api("Symbol")`

Imports a C function or mutable global. The call uses Win64 ABI on Windows
and SysV ABI on Linux. All calls require unsafe context:

```quazi
@api("puts") unsafe fn puts(text: *c_char) c_int;
@api("errno") var errno_val: c_int;
```

Bare `@api` (without a string argument) uses the Quazi function name as the
native symbol. Explicit `@api("Symbol")` is recommended.

### `@export("Symbol")`

Exports a `pub` function under a stable C ABI symbol:

```quazi
@export("quazi_add")
pub fn add(left: c_int, right: c_int) c_int { ret left + right; }
```

Bare `@export` uses the function name. Only `@export` functions coerce to
raw `@repr(C)` callback pointers.

### `@repr(C)`

Declares C-compatible layout for structs, unions, and function-pointer
aliases:

```quazi
@repr(C) struct Point { x: f64, y: f64, }
@repr(C, packed) struct Header { magic: u32, flags: u8, }
@repr(C) type Callback = fn(i32, i32) i32;
```

Supports:

- Scalar and pointer fields.
- `packed` — no padding between fields.
- `align=N` — power-of-two alignment override.
- `union` — overlapping field storage.
- Named integer bitfields.
- Final `[T; ..]` flexible array members (pointer-only, unsafe).
- By-value FFI for arguments and return values.

Empty and generic `@repr(C)` forms are rejected.

### `@opaque`

Declares an empty, non-generic foreign handle type:

```quazi
@opaque pub struct NativeHandle {}
```

Quazi cannot construct opaque types. They exist as pointer targets for FFI.

### `@syscall("name"/num)`

Declares a raw syscall wrapper. The body becomes a `Syscall + Ret`
instruction sequence. Implicitly unsafe:

```quazi
@syscall("write") unsafe fn sys_write(fd: i32, buf: *u8, count: usize) isize;
```

## Code generation

### `@intrinsic("quazi.X")`

Declares a wrapper around a compiler-internal operation, dispatched by
encoder case number. The compiler does not check the declared signature
against the operation, so outside the standard library and the prelude the
declaration must be an `unsafe fn`, called inside `unsafe` (S14 otherwise):

```quazi
@intrinsic("quazi.malloc") unsafe fn alloc(size: usize) *u8;
```

The standard library's own wrappers (`std.core`) are reviewed and stay
safe to call.

### `@inline`

Requests inlining. Recursive functions remain excluded:

```quazi
@inline
fn fast_add(a: i32, b: i32) i32 { ret a + b; }
```

### `@contiguous_elements(element=T, pointer=ptr, length=len)`

Declares the physical storage contract for a generic, contiguous container.
It is for standard-library and runtime container implementers, not ordinary
application structs. `element` names the generic element parameter (at any
position in the container's generic parameter list); `ptr` names a
raw-pointer field; and `len` names a `usize` field. The initialized elements
must occupy exactly the half-open range `[0, len)`.

```quazi
@contiguous_elements(element=T, pointer=ptr, length=len)
pub struct Array[T] {
    ptr: *u8,
    len: usize,
    cap: usize,
}
```

The type must be a non-`@repr(C)` struct and provide a consuming
`free(self: Type[...])` method. For an owned element type, the compiler destroys
elements from the final index down to zero before calling that source `free`
method to release the backing storage. Compiler-inserted cleanup and a direct
`.free()` call use the same sequence. If the compiler has no recursive
destruction action for a concrete owned element type, compilation fails rather
than releasing its storage without cleanup.

The declaration does not make element reads or replacement operations safe.
In particular, `Array.get()` still rejects owned element types until
provenance-tracked borrowed-element access, replacement cleanup, and removal
semantics are implemented. Container `free` implementations must release only
their allocation and must not independently destroy those elements.

## Trait derivation

### `@derive(Trait, ...)`

Registers derived traits for a struct:

```quazi
@derive(Serialize)
struct Config {
    name: String,
    count: i64,
    enabled: bool,
}
```

Currently generates implementations for:

- `Serialize` — JSON serialization (`to_json`) for structs; a generic struct
  needs each field's type parameter bounded with `Serialize`.
- `Deserialize` — JSON decoding (`Type.from_json`) for non-generic structs.

  Fields may be `bool`, integers, `f32`, `f64`, `String`, nested structs, and
  `Option` or `Array` of those ([field matrix](../api/codec.md#derived-field-matrix)).
  Both respect `@json(name="...")` field attributes. Unsupported field types
  produce an `S14` diagnostic.

Other derived trait names are recorded as metadata but do not generate code.

## Warning control

### `@ignore`

Suppresses all warnings on a declaration:

```quazi
@ignore
fn unused_helper() void { ... }
```

### `@ignore(category)`

Suppresses specific warning categories:

- `@ignore(unused_vars)` — suppresses W01/W02 unused-variable warnings.
- `@ignore(dead_code)` — suppresses W03/W07 dead-code warnings.

## Testing

### `@test`

Marks a zero-argument `void` function for `qz test`:

```quazi
@test
fn addition_works() void {
    if (20 + 22 != 42) {
        panic("addition produced the wrong value");
    }
}
```

Tests must use `fn name() void`, take no attribute arguments, and have a
body. They cannot be named `main`. See [testing](../TESTING.md).

## Panic handling

### `@panic_handler`

Declares a terminal panic handler:

```quazi
@panic_handler
fn handle_panic(info: PanicInfo) ! {
    core.exit(101);
}
```

Exactly one non-generic, non-variadic `fn(PanicInfo) !` handler per program.
See [panic handling](panic.md).

## Threads

### `@thread_local`

Marks a struct or enum whose values must stay on the thread that created
them (an OS handle bound to its thread, a runtime object that is not
thread-safe, or a value whose `free` must run on its creating thread). Such
a type, and any type containing it, is never `Transfer`: it cannot be sent
through a `Channel`, returned from a thread or `qo`, or captured by a
`thread.spawn` closure ([values that cross threads](expressions.md#values-that-cross-threads),
[D-036](../decisions/thread-transfer.md)).

```quazi
@thread_local
struct GlContext { handle: i64 }
```

## Field attributes

Struct and union fields accept postfix attributes after their type:

```quazi
struct User {
    name: String @ini("username") @json(name="user_name"),
    age: u32 @ini("age"),
}
```

Field attributes are language metadata for derive implementations and
tools. The serialization attributes (`@serde`, `@json`, `@ini`) are checked:
they are valid only on fields of a struct deriving `Serialize` or
`Deserialize` (S06 otherwise, see [codec](../api/codec.md)), so the example
above needs `@derive(Serialize, Deserialize)`. Other identifiers are not
interpreted by the compiler.

## Package settings (not source attributes)

Standard-library inclusion, crash-handler registration, and native symbol
mangling are configured in `quazi.toml`, not through source attributes:

```toml
[package]
std = true           # inject prelude and resolve std
crash_handler = true # register crash handler
mangling = true      # module-qualify function names
```

The removed `@no_std`, `@no_crash`, and `@no_mangle`/`@no_mangling` source
attributes are replaced by these package settings.
