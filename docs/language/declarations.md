# Declarations

Audience: language users and implementers.

## Functions

```quazi
fn name(param: Type) ReturnType {
    ret value;
}
```

Functions may return `void` (explicitly or by omission), a value type, or `!`
(never returns). Parameters are typed. Recursion uses normal call semantics;
a terminating base case is the programmer's responsibility.

### Generic functions

```quazi
fn first[T](items: Array[T]) T {
    ret items[0];
}
```

Type parameters are declared in `[T, U]` after the function name. Generic
calls normally infer arguments; explicit arguments use `function[Type](...)`.
A matching `Some`, `Ok` or `Err` argument can infer a direct type parameter
from its payload. Other call arguments must provide any remaining type
information, or the caller can supply explicit type arguments.

A generic body is borrow-checked once with its type parameters, and again
for every specialization whose type arguments may hold borrowed views
(`str`, references, closures, aggregates holding them). A value of type
`U` that borrows a local of the body cannot escape when `U` is such a type:

```quazi
fn with_temp[R](f: fn(&String) R) R {
    const s = String.from("scratch");
    ret f(&s);
}
// with_temp(length) with R = usize: accepted
// with_temp(view) with R = str: S10, specialization `with_temp<str>`:
//   cannot return a borrowed value ... it borrows `s`
```

### Variadic functions

```quazi
pub fn sum(first: i32, ...rest: i32) i32 { ... }
```

A typed final parameter `...name: Type` collects additional arguments. Bare
`...` in `@api` declarations marks C variadic calling convention.
Trait methods are not variadic, so neither is a method implementing one (S14).
The function owns owned arguments of its variadic tail (`...xs: String`):
`for x : xs` moves each into the loop variable, `...xs` forwards them all,
and the ones neither consumed nor forwarded are destroyed when the function
returns. Indexing (`xs[i]`) only borrows an element.
A reference to the whole tail (`&xs`, `&xs!`) points into the call's frame:
`&xs!` may be bound to a local of its own or passed to a call, but not stored
in a struct, an array or another variable, nor yielded by an `if` or `match`
(S07).

### Unsafe functions

```quazi
unsafe fn read_raw(pointer: *u8) u8 {
    ret *pointer;
}
```

Functions with raw pointer parameters (`*T`) must be declared `unsafe`. Calling
them requires an unsafe context. `@syscall` and `@api` functions are
implicitly unsafe.

### Entry points

Explicit generic function calls must supply the declaration's exact number of
type arguments; a wrong explicit count is `S08`. Specialization types currently
have compiler limits of 64 constructor levels and 4,096 type nodes across their
arguments. Expanding recursion or colliding emitted specialization names is
rejected with `S14`, rather than silently selecting another representation.
See [generic-call diagnostics](../changes/2026-10-09-ownership-specialization-graph.md).

```quazi
fn main() i32 { ret 0; }
// or, to receive the arguments:
// fn main(args: Array[str]) i32 { ret args.len() as i32; }
```

`main` may take no arguments or a single `Array[str]`. It may omit its return
type (or write `void`), return an integer status (`i32`, `u32`, ...), or
return `!`. Argument-aware programs receive the
executable path at `args[0]`.

## Structs

```quazi
pub struct Point { x: f64, y: f64, }

struct Config {
    name: str,
    const version: i32,
}
```

Fields may be `const` (immutable after construction). `pub` makes a struct
visible outside its module. Structs are constructed with field initialization
syntax:

```quazi
const origin = Point { x: 0.0, y: 0.0 };
```

### Field attributes

Struct and union fields accept attributes before the field or after its
type:

```quazi
@serde("json", "ini")
struct User {
    @serde("user_name")
    name: String,
    age: u32 @serde("json:age", "ini:years"),
}
```

Field attributes are language metadata. Apart from `@serde` (D-026,
[marshalling](../api/codec.md#serde-marshalling)) Quazi assigns no built-in
meaning; libraries, derive implementations, or tools choose their
interpretation. Metadata is retained in the parsed AST and public QZI
interfaces.

### Generic structs

```quazi
pub struct Pair[A, B] { left: A, right: B, }
```

### Layout

Ordinary structs use compiler-defined layout. `@repr(C)` gives target C
layout for C scalar fields and a final flexible array member. See
[attributes](attributes.md) for `@repr(C)` details.

## Enums

```quazi
pub enum Option[T] { Some(T), None, }
enum Shape { Circle(f64), Rectangle(f64, f64), }
```

Variants may carry zero or more payload values. Construction:

```quazi
const some: Option[i32] = Some(42);
const none: Option[i32] = None;
const circle: Shape = Shape.Circle(5.0);
```

Qualified construction (`EnumName.Variant(...)`) is validated for variant name,
arity, and payload representation. Matching must be exhaustive.

## Traits

```quazi
pub trait Area {
    fn area(self: Rectangle) f64;
}
```

Traits declare method signatures. The `self` parameter names the receiver
type explicitly. Trait methods have no default implementations: every
implementation defines each method.

A method marked `@associated` has no receiver at all; generic code calls it
through a bound on the type parameter:

```quazi
trait Make { @associated fn make(n: i32) Self; }
fn build[T: Make](n: i32) T { ret T.make(n); }
```

Its implementations (`fn make(n: i32) P { ... }`) may not return values that
borrow from their arguments, so the result of `T.make(...)` is a fresh owner.
A trait method without `self` and without `@associated` keeps the legacy
implicit receiver.

A call through a bound (`x.method(..)`, and `c[i]` for `C: Index[I, E]`)
checks its arguments against the bound's signature, and each specialization
calls its concrete implementation:

```quazi
fn at[C: Index[usize, i64]](c: &C, i: usize) i64 { ret c[i]; }
```

`c["x"]` there is an `S08` error, and `c[i]` on an unbounded `T` is `S04`. An
`i` of a type parameter is checked per specialization: any integer type
indexes a 64-bit integer index, as with a concrete `c`.

### Generic traits

```quazi
trait Convert[T] {
    fn convert(self: Self) T;
}
```

## Impl blocks

### Inherent implementations

```quazi
impl Rectangle {
    fn square(size: f64) Rectangle {
        ret Rectangle { width: size, height: size };
    }
}
```

Static methods (without `self`) are called as `Type.method(...)`.

Generic impl targets introduce implicit local binders. A bare name that repeats
a formal parameter of the target declaration is a binder, even if a global
alias or type has that name (nor does `type T = i64;` in one file change the
`T` of a generic declaration in another). For `struct Holder[T]`,
`impl Holder[T]` is generic;
use `impl Holder[i32]` or a differently named concrete alias for a fixed target.
Undeclared bare target-argument names may rename binders, such as `impl Holder[U]`.
A declared concrete name that does not repeat a target formal parameter stays
concrete, and qualified names do not introduce binders. An alias target
(`impl QI` with `type QI = Q[i32]`) is an impl for the type it names. Arrays and
slices cannot have an `impl` (S14); wrap them in a struct.

### Trait implementations

```quazi
impl Area for Rectangle {
    fn area(self: Rectangle) f64 {
        ret self.width * self.height;
    }
}
```

An implementation's parameters (the receiver too) and result must match the
trait's declaration (S14). Calls through the trait (`g[i]` through `Index`,
format values through `Display`, bounded generics, `dyn`) lend references as
the trait declares them, and a value behind a reference, inside a type
argument (`Channel[T]` is written through `&`) or in a function type can
flow both ways, so every `&T` and `&T!` must match the trait exactly, at any
depth: `self: &G!` for `self: &Self`, `w: &W!` for `w: &W`, `Option[&W!]`
for `Option[&W]` and `g: fn(&W!) i64` for `fn(&W) i64` are S14 (`&str!` also
has another layout than the `&str` view). Only a returned reference may be
exclusive where the trait returns it shared (`&W!` for `&W`), and not a
`str` or slice view (`&str!` for `&str` is S14).

## Type aliases

```quazi
type Rune = u32;
```

Aliases are transparent to the type system. The compiler resolves them
before type checking. `@repr(C)` function-pointer aliases define raw C
callback types:

```quazi
@repr(C) type CCallback = fn(i32, i32) i32;
```

Generic aliases require exactly their declared number of type arguments.
Alias parameters are lexical: `type Id[T] = T` uses its parameter even if a
global alias named `T` exists. Nested uses such as `Id[Id[i32]]` are valid.
Recursive aliases, including cycles through pointers, are rejected with `S14`,
even when unused. Use a named struct or enum for recursive data.

Expansion is bounded by 64 type-constructor levels and 4,096 expanded nodes,
with separate limits for alias-chain depth, resolution work, and type-name
storage. Exceeding a bound produces a diagnostic; the compiler never silently
truncates the type. See [alias-resolution limits](../internals/type-alias-resolution.md).

## Derive

```quazi
@derive(Clone, Display)
struct Point { x: f64, y: f64, }
```

`@derive(Trait, ...)` registers derived traits for a struct. Currently
supported:

- `Serialize` and `Deserialize` — compiler-generated JSON encoding
  (`to_json`) and decoding (`Type.from_json`) for structs whose fields are
  scalars, `String`, nested structs, or `Option`/`Array` of those
  ([field matrix](../api/codec.md#derived-field-matrix)). Respects
  `@json(name="...")` field attributes for wire names. Unsupported field types
  produce an `S14` diagnostic.
- A generic struct derives `Serialize` when every type parameter used by a
  field is bounded with it; an unbounded one is `S14` naming the bound to add.
  `Deserialize` is not yet available for generic structs (`S14`):

  ```quazi
  @derive(Serialize)
  struct Page[T: Serialize] { items: Array[T], next: Option[T], }
  ```

Other derive names are recorded as metadata but do not generate
implementations.

`@derive(Copy)` makes a struct whose fields are all `Copy`, or an enum whose
payloads are all `Copy`, a `Copy` type: using it by value copies it instead of
moving it ([safety](safety.md)).

## Constants

`const` declares an immutable binding whose value the compiler computes at
compile time whenever it can ([D-032](../decisions/implicit-const-evaluation.md)).
There is no separate `comptime` keyword: the same `const` is a compile-time
value where its initializer can be evaluated, and an ordinary immutable
runtime binding elsewhere. Only a context that *requires* a constant turns
a failed evaluation into an error.

### Module constants

A module may declare constants (maintainer answer В20А). A module constant
requires a compile-time value:

```quazi
pub const MAX_USERS: i32 = 100;
const HALF: i32 = MAX_USERS / 2;
pub const GREETING: str = "hello";
const TABLE_SIZE: i64 = next_power_of_two(1000);
const LABEL: str = describe(TABLE_SIZE);

fn next_power_of_two(n: i64) i64 {
    var power: i64 = 1;
    for (power < n) { power = power * 2; }
    ret power;
}

fn describe(size: i64) str {
    ret match size { 1024: "1 KiB", _: "other" };
}

fn main() i32 {
    if HALF > 10 && TABLE_SIZE == 1024 { ret 0; }
    ret 1;
}
```

- The type is required and must be a number, `bool` or `str`.
- Every use is replaced by the value; constants occupy no memory, and a
  function called only to compute constants is not compiled into the
  program.
- Order does not matter: a constant may use constants and functions
  declared anywhere in the program, including other modules. Constants that
  depend on each other in a cycle are an error.
- `pub const` is visible to other modules as `module.NAME` or through
  `import module.NAME`; a private constant is visible only in its module.
- A QZI library exports the computed value of every `pub const`, so a
  consumer of the QZI alone reads it like a literal.

### Local constants

Inside a function, a `const` whose initializer can be evaluated is replaced
by its value; otherwise it is computed when the statement runs, exactly as
written. Nothing reports which of the two happened, because the program
behaves the same either way:

```quazi
fn twice(x: i32) i32 { ret x * 2; }

fn example(input: i32) i32 {
    const a = twice(21);    // compile time: 42
    const b = twice(input); // run time: `input` is not a constant
    ret a + b;
}
```

### What is evaluated at compile time

An initializer is evaluated when everything it uses is known:

- literals of numbers, `bool` and `str`, and other constants;
- operators: arithmetic, comparison, logical, bitwise, shifts, `**`, `as`
  between integer types, text concatenation with `+` and comparison (a
  module `str` constant may be computed from `String` text, such as
  `const TAG: str = tag("lib");` with `fn tag(t: str) String`);
- `str` methods `bytes_len()`, `len()`, `is_empty()` and `as_str()`;
- calls of non-generic functions written in Quazi whose arguments are known
  and whose body uses only the above plus local `var`/`const` bindings,
  assignments, `++`/`--`, `if`, `match` on number, `bool` and `str` literal
  patterns (with guards), `for` loops (conditions, C style and integer
  ranges), `break`, `continue` and `ret`, and calls of other such functions
  (recursion included).

A call is *not* evaluated (the value stays unknown) when the function, or
anything it calls, does something whose result is not fixed at compile time
or that has an effect: I/O and formatting (variadic functions such as
`io.println`), `unsafe` blocks and raw pointers, foreign (`@api`), intrinsic
and other attributed functions, `@cfg` blocks, generic functions, methods of
user types, struct/enum/array values, function values and closures, reading
anything other than a constant or a local of the evaluation, `f32`
arithmetic, floating-point remainder and powers, casts between integers and
floats, shift counts outside the type's width, and functions with
target-specific (`@cfg`) definitions or blocks.

### Same result as at run time

A compile-time value is exactly what the program would compute:
integer arithmetic is checked (D-022), integer `**` is exact (D-016),
division truncates toward zero, `as` between integers keeps the low bits,
shifts keep the low bits of their type, `f64` uses the same IEEE
operations and rounding, and an integer or float literal takes the type of
the other operand. `f32` arithmetic is left to run time, where intermediate
results may keep extra precision. Where the program would panic (overflow, division by
zero, a negative integer exponent), evaluation fails: a module constant is
then an error, and a local constant is left to run time, where it panics as
written.

### Limits

One evaluation may take at most 1,000,000 steps (expressions and
statements), 128 nested calls and 1 MiB of created `str` text. Exceeding a
limit makes a module constant an error that names the limit; a local
constant then runs at run time.

### Errors

A module constant that cannot be evaluated is error S06:

```text
error[S06]: module-level const `N` must be known at compile time, but `io.println` is unsafe or variadic (formatting and I/O run only at run time) (at src/main.qz:2:18)
```

The message names the reason and, when it lies inside a called function,
where. Other reasons read, for example, `the program panics here: attempt to
multiply with overflow`, `compile-time evaluation exceeded its step limit
(1000000 steps)`, `exceeded its call depth limit (128 nested calls)`, `it
uses `B`, whose value is not known (constants that depend on each other, or
on a constant that cannot be evaluated)`, or `` `unsafe` blocks are not
evaluated at compile time``.

Contexts that require a constant: module constants and fixed-array lengths
(`[T; N]`, D-033). A length may use literals, module-level constants
(declared anywhere, including other modules) and calls evaluated by these
rules, but not local constants; it must be a non-negative `usize`. Errors
read, for example, `the array length must be known at compile time, but
...` or `unknown identifier 'n' (an array length may use module-level
constants, not local ones)`.

```quazi
const COUNT: usize = 4;
const CAPACITY: usize = next_power_of_two(COUNT * 3);

fn next_power_of_two(n: usize) usize {
    var power: usize = 1;
    for (power < n) { power = power * 2; }
    ret power;
}

struct Queue {
    slots: [i64; CAPACITY],
    used: usize,
}

fn main() i32 {
    var flags: [bool; COUNT + 1] = [true, false, true, false, true];
    if flags.len() == 5 { ret 0; }
    ret 1;
}
```

## Visibility

`pub` on functions, types, constants, and imports makes them visible outside
their module:

```quazi
pub fn api_function() void { ... }
pub struct PublicType { ... }
pub import codec.Decoder;
```

Private declarations (without `pub`) are accessible only within their file.
`pub import` re-exports an imported name from the current module.
