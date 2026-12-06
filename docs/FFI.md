# C Interoperability

Quazi supports x86-64 SysV and Win64 C ABI calls. FFI is explicit: declarations
use C-compatible types/layout, calls are unsafe, and native linking stays under
manifest/CLI control.

```quazi
import std.ffi.{c_char, c_int};

@api("puts") unsafe fn puts(text: *c_char) c_int;

@export("quazi_add")
pub fn add(left: c_int, right: c_int) c_int { ret left + right; }
```

`@api("symbol")` imports functions or mutable globals. Bare `@api` uses the
Quazi name. `@export("symbol")` exposes a `pub` function through a stable C ABI
adapter. `qz header` emits matching C/C++ declarations.

A function that never returns may declare `!` across the boundary: it crosses
as a C `void` function, and a call to it ends the control path like any `!`
call. `qz header` marks such exports `QUAZI_NORETURN` (`[[noreturn]]`,
`_Noreturn` or the compiler attribute). Declaring `!` for a C function that
does return is undefined behavior.

```quazi
@api("abort") unsafe fn abort() !;
```

`@repr(C)` supports structs/unions, scalar fields, packed layout, power-of-two
alignment, named integer bitfields, final flexible arrays, and callback aliases:

```quazi
@repr(C) struct Point { x: f64, y: f64, }
@repr(C) type Callback = fn(i32, i32) i32;
@opaque pub struct NativeHandle {}
```

Only exported Quazi functions coerce to raw C callback values. Calling any raw
callback is unsafe. C variadic imports end with bare `...`; Quazi typed
variadics use `...name: Type` and are not C varargs.

A Quazi `str` is `{ptr, len}` ([D-030](decisions/fat-str.md)), not a C
`char*`. At the C boundary one word crosses: an `@api` import with a `str`
parameter passes the text's pointer, and a `str` result is measured once with
`strlen`; an `@export` function with a `str` parameter measures the incoming
`char*`, and a `str` result returns its pointer. Today every `str` the
implementation creates still ends with a NUL byte, but the language does not
promise this (zero-copy slices will not), so prefer `CString` for text that a
C function reads as a NUL-terminated string.

`std.ffi.CStr` borrows a foreign NUL-terminated pointer. `CString` owns an
allocated NUL-terminated buffer and validates embedded NUL. Raw ownership,
lifetime, alignment, callback validity, and mutable global synchronization stay
caller responsibilities.

Native inputs use `[cc]`/`[link]` or CLI object/library flags. Ordinary Quazi
programs use built-in ELF/PE linkers; archives, shared libraries, and arbitrary
native dependencies may select external tools. See [LINKER.md](LINKER.md).

Native library artifacts use one C ABI surface:

```bash
qz build src/lib.qz --shared-lib --target x86_64-windows -o build/acme.dll
qz build src/lib.qz --shared-lib --target x86_64-linux -o build/libacme.so
qz header src/lib.qz --target x86_64-windows -o build/acme.h
```

Only `@export` symbols enter a DLL/SO export table. Windows DLL and Linux SO
creation use an external linker. `std.dylib.DynamicLibrary` loads DLL/SO files
at runtime and returns untyped symbol addresses. Casting an address to an exact
`@repr(C)` callback and calling it both require `unsafe`; keep the library open.
