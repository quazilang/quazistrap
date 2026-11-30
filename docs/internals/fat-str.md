# Fat `str` (D-030) — implementation plan

Audience: compiler developers.

Status: stage 1 landed for concrete plain structs (fixed-array fields,
2026-11-27); stage 2 landed (variadics with element stride; inline enum payloads;
multi-slot fn-value calls and raw-pointer moves); stages 3-6 landed
2026-11-28 (`str` is `{ptr, len}`; QZI 19, QZC 43; transitional NUL
invariant below); stage 7 (zero-copy slicing, removing NUL-dependent
consumers) open. Decision: [D-030](../decisions/fat-str.md)
(`str` is `{ptr, len}`, no terminating NUL).

## Measured starting point (2026-11-27)

Switching only `runtime_value_layout(Str)` to the two-slot `Slice` layout
fails 68 of 1195 compiler tests, all at existing one-slot gates:

| Gate (diagnostic) | Where str hits it |
|---|---|
| "cannot store `str` through the current one-slot aggregate representation" | struct fields: `String.data`, `PanicInfo.message`, `PanicInfo.file` |
| "cannot be passed by value in variadic parameter ... one-slot internal ABI" | `println`, `fmt.format` and every `...args: str` |
| "enum payloads use the one-slot representation" | `Result[T, str]`, `Option[str]` |

Fixed arrays, locals, parameters, results and contiguous containers
(`Array[T]` element stride) already handle multi-slot values.

## Stages

Each stage ends with `cargo test`, std `qz test`, every `scripts/check_*.py`
(Wine and NetBSD columns where available) passing. Run the scripts and std
with the release compiler (`cargo build --release`, `--qz
target/release/qz`); the debug compiler is several times slower.

1. Multi-slot struct fields: layout-driven field offsets and multi-slot
   field load/store/drop/move. Test vehicle: slice (`[T]`) fields, which hit
   the same gate today; `str` stays one slot.
2. Multi-slot enum payloads (layout-driven payload offsets, `match`
   bindings, drop glue) and variadic parameters (internal ABI).
3. Multi-slot captures in closures, `dyn` values, generic `T` storage.
4. Flip `str` to `{ptr, len}`: literals carry their length (constant pool
   keeps a trailing NUL only as an implementation detail), `StrLen` reads
   slot 1, `str_from_ptr` measures once, `String.as_str` builds the pair
   (`String` keeps `data`/`len`/`cap`; `data` becomes `*u8!`), formatting
   and concatenation produce lengths, `byte_at` bounds checks become O(1).
5. FFI: `@api` parameters of type `str` get a temporary NUL-terminated
   copy (or require `CStr`); `@api` results of `char*` are measured;
   `@repr(C)` `str` fields stay one `char*`; audit every
   `core.str_as_ptr`/`core.strlen` use in std that assumed a terminator.
6. QZI format and QZC cache bump, JIT, Windows COFF/PE, NetBSD.
7. Zero-copy `str` slicing; remove std/quazifetch workarounds for O(n)
   `bytes_len` (e.g. `raw_byte`).

## Stage 3 inventory (measured 2026-11-28)

After stages 1-2, flipping only the layout fails 19 compiler tests (one
remaining gate: generic specializations passing variadic `str`,
typecheck `record_fn_value_layout`). The runtime work is in the places
that treat `str` as a NUL-terminated `char*`:

| Site | Today | With `{ptr, len}` |
|---|---|---|
| string literal (`MovConst` of `ConstPoolEntry::Str`) | address | address + constant length |
| `StrLen` / `quazi.strlen` on a `str` | scans for NUL | `Mov` of slot 1; the opcode stays for C pointers |
| `StrAsStr` (`quazi.str.from_ptr`) | moves the pointer | pointer + one `strlen` |
| `StrConcat` (`quazi.str_concat`) | strlen of both | lengths from slot 1 |
| `PrimToStr` | static NUL buffer | buffer + its length |
| `StrToInt` / `StrToFloat` | parse to NUL | parse `len` bytes |
| `quazi.str.cmp`, `byte_at`, `rune_len`, `as_ptr` | NUL scans | lengths; `as_ptr` = slot 0 |
| `core.write(fd, s)` and the print path | `strlen` | slot 1 |
| `@api` parameters of type `str` | pointer passed | temporary NUL copy (or `CStr`) |
| `@api` results of type `str` | pointer | pointer + `strlen` |
| startup stubs building `main(args: Array[str])`, env access | 8-byte elements | 16-byte elements + `strlen` |
| `String.data: str` and the checked String ABI | data at offset 0 | keep `data: str`; `as_str` builds `{data.ptr, len}` from `String.len` (the field's own length may be stale after in-place appends) |
| panic messages and file names | constants | constants with lengths |
| std raw uses (`core.str_as_ptr(s)` to C, `core.strlen(s)`) | rely on NUL | audit each (fs, os, netbsd, process, net, io, tls) |


## Stage 3 plan (transitional NUL invariant)

D-030 removes the NUL guarantee from the language contract. Until zero-copy
slicing (stage 7) exists, every `str` the implementation creates still ends
with a NUL byte (constant pool entries, `String` buffers of `len + 1`,
`str_from_ptr` sources). Stage 3 therefore changes representation and ABI
only; the NUL-dependent consumers below keep working and must be converted
before stage 7 makes NUL-less views possible:

- `quazi.str_concat` (`__string_str_concat`), `getenv`, `__net_connect`
  (IP text), `process_spawn` (`program`), `quazi.str.cmp`,
  `StrToInt`/`StrToFloat`, every `@api` `str` parameter (needs a temporary
  NUL copy or `CStr`).

Stage 3 steps (each green in both modes before the flip, `str_slots()`):

1. Intrinsic chunks: a fat `str` parameter passes only its pointer to the
   backend implementation; a fat `str` result is completed with one
   `strlen`; `strlen`/`__string_strlen`/`__panic_strlen` read slot 1.
2. The 5 direct opcode sites in codegen (`StrLen` in string patterns,
   `PrimToStr` x2, `StrAsStr`).
3. `@api` imports/exports: `str` parameters pass the pointer, `str` results
   are measured.
4. Runtime startup: `main(args: Array[str])` elements become 16 bytes
   (`{ptr, strlen}`); std `process_spawn` passes a `char**` it builds.
5. Flip `runtime_layout` (`Str` -> `Slice`), fix remaining tests, QZI/QZC
   version bump, full verification (release compiler, Wine, NetBSD).

## References to multi-slot values (landed with the flip)

A `str` occupies a register block (slot `k` at frame offset `-8k` from slot
0) when it is a local, and ascending words (`+8k`) when it is a struct field,
a collection element or raw memory. A safe reference to it (`&str!`, and
generally `&T`/`&T!` with a multi-slot `T`) therefore uses the fixed-array
convention of `fixed_array_reference_layout`: an aligned address is a
descending register block, a set low bit marks ascending heap words.
Producers: `mem_lea_block` of a local (untagged), `&holder.field!` and a
field method receiver's place (tagged), contiguous element references
(tagged). Consumers: `load_reference_value`, `emit_autoderef_load` and the
`LvalueAddr::ReferenceBlock` store of `*r = v`. A shared `&str` is the view
itself, never an address (the `@contiguous_element_borrow` lowering returns
the element's words for `Array[str]`).

Remaining NUL-dependent consumers for stage 7 (zero-copy slices) are listed
in the stage 3 plan above; `str.len()` already counts to the stored length
(intrinsic 34 with two arguments).

## Stage 7 preparation (2026-11-30)

The NUL-dependent consumers listed in the stage 3 plan no longer rely on a
terminator:

- `str + str` and `quazi.str_concat` (`push_str`) pass both views' pointers
  and lengths (intrinsic 14 with four arguments, adapter list
  `LENGTH_AWARE_STR_INTRINSICS`); comparisons (`==`, `<`, ...) use intrinsic
  33 with four arguments: bytes up to the shorter length, then the lengths.
- Strings handed to C or the OS (`@syscall` and `@api` parameters, the
  `getenv`, `net.connect_tcp` and `process.spawn` intrinsics) go through
  `emit_c_string_arguments`: the view itself when the byte after it is NUL,
  otherwise a temporary NUL-terminated copy released after the call
  (`emit_release_c_strings`). Every string the implementation creates is
  still terminated, so today no copy is made; a mid-string view (stage 7)
  gets one.
- `StrToInt`/`StrToFloat` are never emitted (parsing is prelude code over
  `bytes_len`/`byte_at`).

What remains for stage 7 is the slicing surface itself (asks В40) and the
ownership of `str + str` results (asks В41).

## Stage 7 (2026-11-30, D-034)

`text[a:b]` lowers to `str.__view` / `String.__view`, which return
`{ptr + from, to - from}` built by the `quazi.str.from_parts` intrinsic: the
first view that does not end with a NUL. The transitional "every `str` the
implementation creates is NUL-terminated" invariant is therefore gone;
consumers already use lengths, and C/OS boundaries copy unterminated views
(stage 7 preparation above). `String.from_raw` also builds its view with
`from_parts` instead of measuring to a NUL. Regression:
`scripts/check_str_views.py` (pointer identity of a slice, a slice passed to
`getenv`).

