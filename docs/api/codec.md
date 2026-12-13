# `std.codec`

`std.codec` defines the typed boundary above `std.json`. `Serialize` covers
booleans, every integer width, `f32`/`f64`, and text; typed decoding is exposed
through explicit `decode_*` functions. `@derive(Serialize)` and
`@derive(Deserialize)` support structs whose fields are scalars,
`String`, nested codecs, and `Option` or `Array` of those (see
[the field matrix](#derived-field-matrix)); a generic struct derives
`Serialize` with each field's type parameter bounded `T: Serialize`, and
`Deserialize` only when non-generic. Non-generic enums use
[external tags](#externally-tagged-enums).

## Encoding

`Serialize.to_json()` produces one owned JSON value token:

```quazi
import std.codec;

fn main() i32 {
    const enabled: String = true.to_json().unwrap();
    const offset: i64 = -42;
    const number: String = offset.to_json().unwrap();
    const label: String = "ready".to_json().unwrap();
    // `enabled` is `true`; `number` is `-42`; `label` is `"ready"`.
    ret 0;
}
```

The current implementations cover `bool`, `i8`–`i64`, `u8`–`u64`, `isize`,
`usize`, `f32`, `f64`, `str`, owned `String`, and `time.SystemTime`, which encodes as an RFC 3339 UTC JSON string such as
`"2000-02-29T12:34:56Z"`; `codec.decode_system_time(source)` decodes it
(numeric offsets are normalized to UTC, malformed text is `InvalidValue`).
Integers use their exact base-10 representation. A float uses the shortest
decimal (at most 17 significant digits for `f64`, 9 for `f32`) that decodes
back to the same value, in plain notation for moderate exponents and
scientific notation (`1.23e-7`) otherwise; a NaN or infinite float has no JSON
form and is `EncodeError.InvalidValue`. Text is escaped through `std.json.quote`; encoding a
`String` produces a new JSON token and does not expose mutable aliases.
`codec.optional_json(value)` encodes an `Option` (`null` for `None`) and
`codec.array_json(values)` an `Array` of any `Serialize` element type.
`EncodeError.UnsupportedType` is reserved for a later dynamic codec boundary;
unsupported derived fields will remain compile-time diagnostics.

`EncodeError.OutputLimit`, `DepthLimit`, and `InvalidValue` normalize bounded
JSON-object failures at the typed codec boundary. Derived serializers therefore
do not expose `std.json.JsonError` directly.

## `@serde` marshalling

`@serde("json")` on a struct (D-026) generates its `Serialize` and
`Deserialize` implementations. Fields match JSON keys by name; a field
attribute renames one, before the field or after its type. A key is
`"json:key"` for JSON only, `"*:key"` for every format, or the bare
`"key"`, which means the same as `"*:key"`. The JSON key wins over the
`*` key. Other format names, such as `"toml:key"`, are kept for the
formats that read them. Keys apply in the same way to a struct that
writes `@derive(Serialize, Deserialize)`:

```quazi
import std.codec;

@serde("json")
struct User {
    id: usize,
    name: String,
    @serde("user_age")        // every format
    age: u8,
    level: u8 @serde("json:lvl"),   // JSON only
    score: u32 @serde("*:points", "json:pts"),   // `pts` in JSON
}

fn main() i32 {
    var doc = codec.Document.parse("{{\"id\": 7, \"name\": \"Ada\", \"user_age\": 36, \"lvl\": 3, \"pts\": 9}}");
    var user: User = doc.decode[User]().unwrap();
    user.age = user.age + 1;
    doc.encode(user).unwrap();
    // doc.text() is {"id":7,"name":"Ada","user_age":37,"lvl":3,"pts":9}
    ret 0;
}
```

`Deserialize` declares `@associated fn from_json(source: str)
Result[Self, DecodeError]`, so generic code decodes with a `T: Deserialize`
bound (`T.from_json(text)`). `codec.Document` holds one JSON value and the
file it came from: `Document.load(path)`, `Document.parse(text)`,
`decode[T]()`, `encode(value)` (consumes the value), `text()`, `save()` and
`save_as(path)`; failures are `DocumentError` (`Io`, `Decode`, `Encode`,
`NoPath`). `@serde("ini")` is described in [`std.ini`](ini.md). A format
without a built-in codec, such as `yml`, is rejected on the struct. The older
`@derive(Serialize, Deserialize)` with `@json(name="...")` remains a
JSON-only shorthand; `@json(name=...)` wins over `@serde` keys.

## Derived structs

Import `std.codec`, annotate a named struct, and call the generated
method normally. Fields are required, emitted in source order, and use their
source name unless `@json(name="...")` overrides the wire key.

```quazi
import std.codec;

@derive(Serialize)
struct Request {
    enabled: bool @json(name="active"),
    offset: i64,
    label: String,
}

const request: Request = Request {
    enabled: true,
    offset: -42,
    label: String.from("Ada"),
};
const encoded: String = request.to_json().unwrap();
// Exactly: {"active":true,"offset":-42,"label":"Ada"}
```

Unsupported fields (borrowed `str`, an unbounded type parameter, nested `Option` or
`Array` such as `Array[Array[i64]]`) are rejected with a field-level compiler
diagnostic. The generated method emits a fresh quoted token for every `String`
field and moves every other field out of the consumed receiver. A type
must choose either `@derive(Serialize)` or its own `impl Serialize`: combining
them is rejected as a duplicate `Type.to_json` declaration, diagnosed at the
derive attribute.

## Externally tagged enums

`@derive(Serialize, Deserialize)` generates `to_json` and `from_json` for a
non-empty, non-generic enum. A unit variant is a JSON string. A variant
with one payload is a one-member object whose value is that payload. A
variant with multiple payloads stores them in a JSON array in declaration order.
`@serde` keys on a variant set its wire name, with the same rules as field
keys (`@serde("name")`, `@serde("*:name")`, `@serde("json:name")`). Tags
must be unique and non-empty.

```quazi
import std.codec;

@derive(Serialize, Deserialize)
enum Event {
    Ready,
    Note(String) @serde("note"),
    Position(i32, i32),
}

fn main() void {
    const event: Event = Event.Position(2, 3);
    const text = event.to_json().unwrap();
    // text contains {"Position":[2,3]}.
    Event.from_json(text.as_str()).unwrap();
}
```

Decoding rejects unknown tags, incorrect case forms, and incorrect tuple
lengths with `DecodeError.InvalidValue`. A repeated object tag gives
`DecodeError.DuplicateField`. Payloads follow the derived field matrix.
The compiler uses `tagged_json`, `tuple_json` and `enum_input` to compose or
decode the envelope within the default JSON size and depth limits.

## Decoding

`decode_bool(source)` accepts exactly JSON `true` or `false` after JSON syntax
validation (including legal leading/trailing JSON whitespace). It returns
`DecodeError.InvalidJson` for malformed input and `DecodeError.TypeMismatch`
for a valid non-boolean JSON value. `decode_bool_with_limits(source, max_input,
max_depth)` preserves resource failures as `InputLimit` and `DepthLimit`:

```quazi
const enabled: bool = codec.decode_bool("false").unwrap();
```

`decode_string(source)` and `decode_string_with_limits` expose the same typed
boundary for one JSON string token. They preserve the JSON module's Unicode,
surrogate-pair, and embedded-NUL guarantees while normalizing failures to
`DecodeError`.

Every scalar decoder has a `_with_limits(source, max_input, max_depth)` form
with the same results plus `InputLimit`/`DepthLimit` (`decode_u64`,
`decode_f64`, the sized integers, `decode_isize`, `decode_usize`,
`decode_f32`, `decode_system_time`).

`decode_i64(source)` and `decode_i64_with_limits(source, max_input, max_depth)`
decode one JSON integer into a signed 64-bit Quazi value. The input must first
be syntactically valid JSON and then fit the `i64` decimal range; legal JSON
fractions and exponent forms such as `1.0` and `1e0` are numbers but are not
integer values, so they return `DecodeError.InvalidValue`. A valid non-number
token returns `TypeMismatch`, malformed JSON returns `InvalidJson`, and the
limit-aware form preserves `InputLimit` and `DepthLimit`.

```quazi
const offset: i64 = codec.decode_i64("-42").unwrap();
```

`decode_i8`, `decode_i16`, `decode_i32`, `decode_u8`, `decode_u16`,
`decode_u32`, `decode_u64`, `decode_isize`, and `decode_usize` decode a JSON
integer of that width; an integer outside the width's range is
`InvalidValue`. `decode_f64` and `decode_f32` accept any JSON number within
their finite range; a larger one such as `1e999` is `InvalidValue`.
`array_items(source)` returns the raw JSON text of each element of an array
(`TypeMismatch` for another JSON value).

## Derived decoding

`@derive(Deserialize)` on a non-generic struct generates an associated
function `Type.from_json(source: str) Result[Type, DecodeError]`. Fields follow
the [field matrix](#derived-field-matrix); `@json(name="...")` renames the key as
for `Serialize`. The object policy (maintainer answer
В19В) is strict rather than silent:

- a key the struct does not declare is `UnknownField`;
- a repeated key is `DuplicateField`;
- a missing required field is `MissingField`;
- an `Option` field is `None` when its key is missing or its value is
  `null`;
- a value of the wrong JSON type is `TypeMismatch`.

### Derived field matrix

| Field type | JSON | Serialize | Deserialize |
| --- | --- | --- | --- |
| `bool`, integers, `f32`, `f64` | number or boolean | `to_json` | `decode_<type>` |
| `String` | string | through its `str` view | `decode_string` |
| struct `S` | object | `S` must implement `Serialize` | `S.from_json` must exist |
| enum `E` | external tag | `E` must implement `Serialize` | `E.from_json` must exist |
| `Option[T]` | `T` or `null` | `null` for `None` | `None` when missing or `null` |
| `Array[T]` | array of `T` | `codec.array_json` | each element decoded as `T` |

`T` above is any non-container row.

```quazi
import std.codec;

@derive(Deserialize)
struct Profile {
    name: String,
    age: Option[i64],
}

fn main() i32 {
    const profile = Profile.from_json("{{\"name\": \"Bo\"}}").unwrap();
    if profile.age.is_some() { ret 1; }
    ret 0;
}
```

For hand-written decoders, `field_bool`, `field_i64` and `field_string`
decode a required field from `object_fields` spans (`MissingField` when
absent), and `optional_bool`, `optional_i64` and `optional_string` return
`None` for a missing or `null` field.

The generated function calls ordinary `std.codec` helpers:
`object_fields(source, keys)` finds each expected key in one pass,
`field_raw`/`optional_raw` return a field's raw JSON value, and the element
decoders above convert it. Each field is decoded by its own generated private
method, so the size of every generated function is independent of the number
of fields. Individual keys can also be read
with `json.object_field(source, key)`, which returns `Option` for a missing
key. Since a trait method needs a receiver, `from_json` is an associated
function rather than a `Deserialize` trait method. `EncodeError.message()` and
`DecodeError.message()` provide display text; callers should make policy from
the structured variants instead of matching the message.
