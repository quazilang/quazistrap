# Type system

Audience: language users and implementers.

## Primitive types

### Signed integers

`i8`, `i16`, `i32`, `i64` — fixed-width two's complement integers.
`isize` — pointer-width signed integer (64 bits on x86-64).

### Unsigned integers

`u8`, `u16`, `u32`, `u64` — fixed-width unsigned integers.
`usize` — pointer-width unsigned integer (64 bits on x86-64).

Signedness affects comparisons, right shifts (sign-preserving for signed,
zero-extending for unsigned), extension, parsing, and C ABI classification.

### Floating point

`f16`, `f32`, `f64` — IEEE-754 floating-point types. `f16` is a source type;
the compiler preserves required target conversions at C boundaries. Division by
zero produces signed infinity; `0.0 / 0.0` produces NaN. These values are
ordinary floats that propagate through calculations.

### Boolean

`bool` — `true` or `false`. Used in conditions and logical operations.

### Void and never

`void` — the unit type. Functions with no meaningful return value use `void`.
A `void` value is `Copy` and holds nothing: it may be bound, passed as an
argument (`f(noop(), 1)`), captured by a closure, or used as a type argument
(`Option[void]`, `Result[void, E]`, `Array[void]`, whose elements take no
storage).

`!` — the never type. Functions that never return (such as `@panic_handler`
handlers or infinite loops that always exit through `core.exit`) use `!`.

## Text types

### `str` and `&str`

Immutable borrowed UTF-8 text. `str` and `&str` are interchangeable. Indexes
count Unicode scalar values (`Rune`, an alias of `u32`). Negative indexes
count from the end. `text[start:end:step]` follows Python's clamped,
end-exclusive slice rules and returns a new `String`; `text.view(start, end)`
is the zero-copy `str` view of the same runes (D-043, D-046). `len()` counts scalars; `bytes_len()` reports
encoded UTF-8 byte length.

A `str` is a view: a pointer and a byte length (two machine words,
[D-030](../decisions/fat-str.md)). `bytes_len()` reads the stored length, so
it costs nothing. A `str` is not guaranteed to end with a NUL byte: an
embedded `\0` is ordinary text (`"a\0b"` has three bytes and differs from
`"a"`). To hand text to C, use `std.ffi.CString` (or a `@api` parameter of
type `str`, see [FFI](../FFI.md)). A shared `&str` has the same
representation as `str`; an exclusive `&str!` points at a `str` variable.
An `&str!` still lends as `&str`: where `&str` is expected (an argument, a
result, a binding, a field, a payload) the view is loaded out of the
variable, also for `&V!` with `type V = &str` and for `&T!` in generic code
where `T` is `str`. A value holding `&str!` does not convert to one holding
`&str` (`[&str!; 1]` for `[&str; 1]` is S01): only an expression loads.

### `String`

Owned growable UTF-8 text with pointer, byte length, and capacity.
`String.as_str()` borrows it as `str`. Local variables are cleaned
automatically at scope exit. Methods returning a new `String` allocate.

### `Rune`

Alias of `u32`. Represents a single Unicode codepoint. Returned by string
indexing.

## Byte types

### `bytes`

Immutable, length-carrying arbitrary byte data. Unlike `str`, it carries no
UTF-8 promise. Provides `len()`, indexing, and `as_ptr()` for FFI. `b"..."`
decodes byte escapes; `br"..."` preserves content exactly.

## Container types

### Fixed arrays

`[T; N]` — a fixed-size value containing exactly `N` elements of type `T`.
Indexing is bounds-checked in safe code.

```quazi
const rgb: [u8; 3] = [255, 128, 0];
const red: u8 = rgb[0];
```

`N` is any constant expression of type `usize` (D-033): a literal, a
module-level constant, operators on constants, or a constant computed by a
function call ([constants](declarations.md#constants)). `len()` returns `N`.

```quazi
const SIDE: usize = 3;
struct Grid { cells: [i32; SIDE * SIDE] }
```

A fixed array is stored inline in a struct field or enum payload, also when
its elements own resources (`names: [String; 2]`). Destroying the struct
destroys each element; `s.names[i] = v` destroys the replaced element and
`s.names = [..]` the replaced array; the whole field may be moved out
(`const a = s.names;`, after which `s.names` is unavailable), but a single
element cannot be moved out by index (borrow it with `&s.names[i]`).

```quazi
struct Names { id: i32, names: [String; 2] }
fn label(n: &Names) usize { ret n.names[0].len() + n.names[1].len(); }
fn main() i32 {
    var n = Names { id: 1, names: ["a".to_string(), "bc".to_string()] };
    n.names[0] = "xyz".to_string();
    ret label(&n) as i32;
}
```

`[]` is a fixed array without elements. The place that it is written for
gives the element type (`const a: [i64; 0] = []`); where that place wants
another type it is S01, and where it wants none S14. A list that grows starts
as `Array.new()`.

### Slices

`[T]` — an unsized borrowed view of a contiguous sequence. Used as function
parameters for arrays and for variadic parameters (`...xs: T`). A slice
borrows its storage: a variadic slice belongs to the call and cannot be
returned or captured by a returned closure.

A fixed array is lent as a slice with `&`: `total(&a)` passes `a: [T; N]` to
a `[T]` parameter (the address of its elements and `N`). The slice borrows
`a` like any `&a` argument, so `a` cannot change while a slice the call
returns is alive, and such a slice cannot outlive `a`. Passing `a` itself is
S08 with a hint to write `&a`. Only a local array variable or parameter (or
a row `&g[i]` of one) can be lent this way: an array in a struct field, behind
a reference or in an `Array` element is S08 (copy it into a local first).

A slice is read-only: `xs[i] = v` (or `xs[i] += v`, or a field of an
element) through a `[T]` is S07, as through a shared reference. A field or
element reached through a chain of references is written only when every
level is exclusive: `r.x = 77` of `r: &RW!` with `type RW = &W` is S07. Copying a
slice copies its address and length, like a `str`.

`a.view(i, j)` ([D-046](../decisions/zero-copy-views.md)) is the slice of
the elements `i..j` of a local fixed array (or a row `g[k]`) or of another
`[T]` slice, without copying: it borrows the array like `&a` (or holds what
the receiving slice holds), checks `i <= j <= len` at run time (a panic
otherwise) and has the same restrictions as `&a`. `Array[T]` has no `view`
yet: its heap elements are laid out differently from a slice (plan C26).

### `Array[T]`

Owned growable collection from the prelude. Supports `push`, `get`, `set`,
`len`, `is_empty`, `free`, and checked index assignment. Implements `Index`
for `[]` syntax. Range slicing copies ([D-043](../decisions/array-slicing.md)):
`a[i:j]`, `a[i:]`, `a[:j]` and `a[:]` give a new `Array[T]` holding copies of
the elements `i..j`; it does not borrow `a`, so `a` may change or move while
the copy lives, and the copy may be returned. Bounds are checked at run time
(`0 <= i <= j <= len`, otherwise a panic "slice index out of range"). The
elements must be `Copy` (`Array[String]` slicing is S10); a step
(`a[i:j:k]`) is S04. The same `a[i:j]` forms copy a local fixed array
`[T; N]` (or a row `g[i]` of one) and a `[T]` slice into a new `Array[T]`, with
the same bounds and `Copy` rules; a fixed array in a struct field or behind a
reference cannot be sliced (S04: copy it into a local first). `unsafe as_ptr()` exposes a borrowed pointer to the first
contiguous element for FFI-style APIs; it is invalidated by reallocation,
freeing, or owner cleanup. Callers must not access past `len()` elements and
must preserve valid initialized values and ownership invariants when writing
through the pointer.

```quazi
var items: Array[i32] = Array.new();
items.push(42);
const first: i32 = items[0];
```

## Reference and pointer types

### Safe references

`&T` — a shared safe reference. Currently restricted to a conservative lexical
model:

- `&value` accepts a local variable, a parameter, or a field of one
  (`&point.y`).
- A `var` reference binding may be rebound (`a = &x;`): it then borrows its
  new referent and releases the old one ([safety](safety.md)); closures may
  capture reference bindings (the closure then holds the borrow). A function may return a reference derived
  from a reference parameter ([safety](safety.md)), also an exclusive one:
  `fn n_mut(self: &W!) &i32! { ret &self.n!; }` keeps the argument
  exclusively borrowed while the result is used.
- References may be stored in struct fields, enum payloads and holders such
  as `Option[&T]`, `Array[&T]` and generic structs; the referent (or just the
  referenced field) stays borrowed while the holder is used, and the holder
  cannot outlive it ([borrowed values in aggregates](safety.md),
  [D-037](../decisions/d014-completion.md)). References to references
  (`&&T`) and slices of references are tracked the same way.
- The referenced owner cannot be mutated or moved while the borrow exists.
  A method declared with a read-only `self: &T` receiver is permitted.
- An element of a fixed array is a place: `&a[i]`, `&a[i]!`, `&h.arr[i]`,
  `&grid[1][0]`, also through `&[T; N]` (`&a[i]!` only through
  `&[T; N]!`). The index is bounds-checked. With an integer-literal index
  on a local array the reference borrows only that element, so `&a[0]!` and
  `&a[1]!` may be live together and `a[1] = v` is allowed while `&a[0]`
  lives; a view returned by a method of such an element
  (`const v = a[0].as_str();`) borrows only that element too; a computed index (`&a[i]`), a reference to the array, or a field
  array (`&s.arr[0]` borrows the whole field `arr`) borrows the whole array.
  Nested rows count by their first index (`&m[0][1]!` with `&m[1][0]!`).
  An `Array` element is borrowed with `a.get_ref(i)` (its `[]`
  returns a value). A call result or temporary is not addressable: bind it
  to a local first; for a reference `p` write `p`, not `&*p`.
- Pointee types are invariant: `&i32` is not `&u64`.
- Dereferencing a reference copies a `Copy` pointee out: scalars,
  `@derive(Copy)` structs and enums, `Option[i32]`, fixed arrays of plain
  `Copy` words such as `[i32; 2]` (`const q = *r;`). An owning pointee (`String`, a closure, a
  struct with owned fields) cannot be copied out (S10): use it through the
  reference (`r.field`, a method).
- A field or element is reached through every reference level: `r.x` of
  `r: &RW` with `type RW = &W` reads `W`'s field. The chain is exclusive only
  when every level is: through `r: &RW!` the fields of `W` are shared, so a
  write, an exclusive method or `&r.x!` is S07.
- `str`/`&str` are the representation-identical string-view exception.
- A match on `&Enum` or `&Enum!` may inspect variant discriminants and bind
  payloads that are `Copy` (numbers, `bool`, `str`, references, raw
  pointers); an owning payload cannot be bound through the reference.

### Exclusive references

`&T!` is an exclusive safe reference. It accepts `&value!` for a mutable
local variable or parameter, or a field of one, and permits
assignment through `*reference`. `(*r).field`, `(*r)[i]` and `(*r).method()`
of a reference mean `r.field`, `r[i]` and `r.method()`: they copy nothing out
of it. A string placeholder does not take this form yet: write `"{r.field}"`,
since `"{(*r).field}"` of a referent that is not `Copy` is S10. While the conservative local borrow checker
tracks that exclusive loan, the owner cannot be read, moved, mutated, or
borrowed again; a shared loan and an exclusive loan cannot overlap.

A loan ends after the last statement that uses a binding derived from it
(flow-sensitive loan regions, see [safety](safety.md)). A reference passed
to a call is borrowed for the call only, unless the callee's summary shows
it is retained (returned, stored through a reference parameter or kept in a
result): source callees, QZI callees through their verified ownership
certificate, and calls through `fn` values or `dyn` with a known set of
targets are all summarized. A read-only method may explicitly declare `self: &T`; it can be
called through a shared reference and may not write through that receiver.
An exclusive reference reached through a shared one is shared: with
`struct M { r: &String! }`, `m.r` is a `&String` when `m: &M` (or `self:
&M`), and so are `*p` for `p: &&String!`, `a[0]` for `a: &[&String!; 1]` (or a
slice) and the element of `for x : a` over such an array (a `&U!` whose `U` is
`str` or a reference keeps its type: replacing the slot's view or reference
invalidates no copy of it); writing through it (`m.r.push_str(..)`)
is S07 and passing it for a `&String!` parameter is S08. An
exclusive method may declare `self: &T!`; it borrows the owner exclusively for
the call and may write through that receiver. A direct inherent call to a bare
move-only `self: T` receiver consumes a local or temporary owner. A field of
a struct local can move out (see [place-level moves](safety.md#move-types)),
and so can the element selected from a fixed array returned by a call
(`take(make_tokens()[i])`: the other elements are destroyed), and an owned
struct, enum or container field of a struct temporary without a `free` hook
(`take(make_pair().a)`, `P { .. }.b`: the other fields are destroyed at the
projection, the moved field when its new owner is); fixed-array, closure and
trait-object fields of a temporary, other indexed elements and dereferences
cannot.
References never cross a thread boundary: values that move to another
thread must be `Transfer` ([values that cross
threads](expressions.md#values-that-cross-threads)).

Whatever the compiler cannot prove safe is rejected; there is no lifetime
syntax ([D-014](../decisions/whole-program-ownership.md)).

### Raw pointers

`*T` — a raw native pointer for reading; `*T!` — one for reading and writing
([D-027](../decisions/raw-pointer-access.md)). May be null, dangling,
misaligned, or point to invalid storage. Dereferencing requires an unsafe
context, and a write (`*p = v`, `(*p)++`, `(*p).field = v`) requires `*T!`
(S07). Integer literal `0` is the null-pointer constant for any pointer; other
integers do not convert. Pointee types are mutually compatible (`*T` converts
to `*U`); `*T!` converts to `*T`, the reverse needs `as *T!`. `&x` passes as
`*T`, `&x!` also as `*T!`. Allocation returns `*u8!`. Raw pointers serve FFI
boundaries; typed wrappers are preferred for application code.

## Named types

### Structs

User-defined product types with named fields:

```quazi
struct Point { x: f64, y: f64, }
```

Fields may be `const` (immutable after construction). `pub` makes a struct
visible outside its module. Layout is compiler-defined; use `@repr(C)` for C
compatibility.

### Enums

Sum types with optional payloads:

```quazi
enum Option[T] { Some(T), None, }
enum Shape { Circle(f64), Rectangle(f64, f64), }
```

Matching must be exhaustive. Variants are constructed by name; qualified
construction uses `EnumName.Variant(...)`.

### Type aliases

```quazi
type Rune = u32;
```

Aliases are transparent to the type system. `@repr(C)` function-pointer
aliases define raw C callback types.

## Generic types

Types, traits, functions, and methods may declare type parameters in `[T, U]`:

```quazi
fn first[T](items: Array[T]) T { ret items[0]; }
struct Pair[A, B] { left: A, right: B, }
```

Calls of generic functions infer their type arguments from the positional
argument types (`id(5 as i64)` for `fn id[T](x: T) T`). A closure argument for
a `fn(...) T` parameter infers `T` from its body (`apply(|| square(n))`).
Module-qualified calls (`thread.spawn(|| work(n))`) infer the same way. A
fixed-array parameter infers from the elements (`[T; 2]` from `[4, 5]` gives
`T = i32`, `[&T; 2]` from `[&n, &m]` gives `T = i64`), and a raw-pointer
parameter from the pointer (`*T` from a `*i64` gives `T = i64`). Write explicit
arguments, `function[Type](...)`, when a type parameter appears only in the
result, in named arguments or nowhere: a call that leaves one unbound is S08
(`sz()` of `fn sz[T]() usize`), never a call of the unspecialized function.
An argument with no type of its own binds nothing: `f(None)` of
`fn f[T](o: Option[T])` is S08 as well (write `f[i64](None)`). The arguments
are typed against their parameters with the explicit arguments substituted,
so `f[i64](None)` passes an `Option[i64]`.

A static call `Type.function(..)` infers the same way: `S.show(None)` is S08
and `S.show[i64](None)` is valid. Its explicit arguments name either every
parameter, the type's first (`W.gsz[i64, u8]()` for `impl W[T]` and
`fn gsz[U]() usize`), or only the function's own (`S.sz[i64]()`); another
count is S08. Parameters of the type that explicit arguments do not name
come from the arguments or from the declared result type when the result
names them (`const m: HashMap[str, i64] = HashMap.new()` binds `K` and `V`
through `HashMap[K, V]`, `const b: Bag[i64] = Bag.conv[u8](x)` binds `K`
through `Bag[K]`; `const m = HashMap.new()` is S08). A `usize` result binds
nothing, so `W.gsz[u8]()` is S08 and needs every argument. Explicit
arguments win over the declared type: `const g: W[[i64; 3]] = W.mk[i64](..)`
is a mismatch, not `W.mk[[i64; 3]]`. A module-qualified call
`util.Bag.first[..](..)` infers the same way (`const m:
collections.HashMap[str, i64] = collections.HashMap.new()`). Aliases are seen
through: `first(p)` of `fn first[T](p: [T; 2]) T` and `p: Pair` (`type Pair =
[i64; 2]`) binds `T = i64`. A call that is
already wrong (its arity, a named argument, an argument's type) reports only
that error.
Generic intrinsics keep their explicit form. The compiler monomorphizes each
concrete instantiation.

A generic struct literal takes its type arguments from the declared type when
there is one (`const h: Holder[i64] = Holder { item: 5 };`), so literal fields
take the field type. Otherwise all values together give them, in whatever order
the fields are written: `Node { next: None, val: n }` of `n: i64` is a
`Node[i64]`, and `P { b: x, a: y }` of a `u8` and an `i64` is a `P[i64]`, also
when they are parts of lists, choices or `Some(..)`. Number literals take the
type of the values beside them. A computed literal (`1 << n`) stays an `i32`
beside a narrower signed integer, as in an array. A value whose type names the
parameter inside another type (a variable of `[i64; 2]` for `[T; 2]`) gives
exactly that type. The values still run in written order, and they follow the
assignment conversion rules.

An alias of a struct names it in a literal, with the type arguments that the
alias gives: `IntPair { a: 1, b: 2 }` of `type IntPair = Pair[i64]` is a
`Pair[i64]`. A generic alias and `Self` cannot be used so, and only a struct
has such literals: `En { a: 0 }` of an enum is S04.

A literal or a `Type.function(..)` call that is only a part of the
initialized expression (`[Bag.of(4)][0]`, `id(Bag.new()).tagged(5)`) takes a
type argument from the declared type of the whole when it builds the same
generic type and its own arguments leave the type open: a number literal,
`None` or a call without arguments. Any other argument decides by itself.

Arms and list elements complete each other's `Option` and `Result` types, in
any order: `if c { None } else { Some(x) }` and `[None, Some(x)]` of `x: i64`
are of `Option[i64]`, and an `Ok(a)` arm beside an `Err(b)` arm makes a
`Result` of both types. This covers values written with `None`, `Some`, `Ok`
and `Err`, also inside each other. Any other open type (`G { v: None }`, a
list of `None`, `Array.new()`) needs a declared type (S14).

### Trait bounds

A type parameter may require traits, `T: Trait` or `T: A + B`. Inside the
generic body, a value of type `T` (or `&T`) can call the methods those traits
declare. The receiver is the one the trait declares: `self: &Self` is shared,
`self: &Self!` is exclusive, and an implicit receiver takes the value.

```quazi
trait Hashed { fn hash_code(self: &Self) u64; }
impl Hashed for i64 { fn hash_code(self: &i64) u64 { ret ((*self) as u64) * 31; } }

fn code[T: Hashed](x: &T) u64 { ret x.hash_code(); }

struct Holder[T: Hashed] { item: T }
impl Holder[T] {
    fn total(self: &Holder[T]) u64 { ret self.item.hash_code(); }
}
```

Each specialization calls the concrete implementation (`i64.hash_code`),
including through nested bounded calls and nested bounded types
(`Wrap[Wrap[P]]`); a reference argument (`T = &W[i64]` for `x: T`) calls the
referenced type's implementation (`W.hash_code<i64>`). Bounds are checked when the type parameter is
instantiated, for functions and for every use of a bounded struct or enum
type: using `code[bool]` without `impl Hashed for bool` is S04. A bound must
name a trait (`T: Hashed` or `T: codec.Serialize`). Calling a method that no
bound declares is S04, and so is calling any method on an unbounded type
parameter. Methods of a type with bounds have code only per specialization.

Functions, structs, enums and impl methods take bounds. Trait parameters,
trait-method parameters and type aliases do not yet (E02). A method's own
type parameters (`fn first[T](self: &Shelf[A], x: T) T`) are inferred from
its arguments or given explicitly (`shelf.first[bool](true)`). Known limit:
a bounded call returning an aggregate that holds string views is rejected
(S10) because no result-retention facts exist for it.

Inside a generic body a type parameter `T` is its own type: a concrete
value is not a `T` and a `T` is not a concrete type (`fn f[T](v: i32) T {
ret v; }` is S01 "expected T, got i32").

A value of a type parameter moves unless the parameter is bounded by `Copy`
(D-025): using an owned `T` after passing it by value is rejected (S10).
Prefer `&T` parameters when a generic body needs the value again.
`Option[T]` and `Result[T, E]` are `Copy` when all their type arguments are
(`Option[i32]`, `Option[&T]`, `Result[i32, bool]`); with an owning or
exclusive payload (`Option[String]`, `Option[&T!]`) they move.

## Function types

`fn(T, U) V` — a function value type. Quazi `fn` values own their closure
environment. Assigning, passing, or returning one transfers ownership.
Calling only borrows the environment. Use-after-move is rejected.

Closures capture plain scalars by copy and owned values by move
([closures](expressions.md)). Function values may be struct fields, enum
payloads, generic type arguments (`Option[fn() i32]`, `G[fn() i32]`),
`Array` and fixed-array elements and variadic slices; the holder owns the
closure and destroys its captures once
([closures](expressions.md#closures)).

A function named as a value has a concrete signature: a generic function
(`fn id[T](x: T) T`) is not one until its type arguments are known, so
naming it as a value is S06; wrap the call in a closure (`|x| id(x)`).

A function value keeps every reference of its signature exactly: `clear`
taking `s: &String!` is not a `fn(&String) usize` (S01, S08), since its
callers would lend it shared references it writes through. The same holds
inside a reference or type argument (`&F!` of a `fn(&String) usize` slot,
`&Channel[fn(&String) usize]`) and for a closure body's value. Only a
top-level `&T!` lends as `&T`: an argument, a closure body's result, and a
function value's result (`ex(r: &W!) &W!` is a `fn(&W!) &W`; results also
lend in array elements and in a nested function's result), but not a
`str` view (`&str!` is the address of a `str` variable and, with `type V =
&str`, `&V!` the address of a `V` variable, while `&str` and `&&str` are
views) and not a reference to a type parameter (`&T!` for `&T` in a
generic body: `T` may be `str`; also when the parameter shares its name
with a visible type, `fn d[T]` beside a `struct T`). An
exclusive reference is never loaded out of a shared one (`&&String!` for
`&String!` is S08).

`@repr(C) type Callback = fn(T, U) V` — a non-owning raw C function pointer.
Only `@export` functions coerce to callback values; invocation is unsafe.
A callback is never a Quazi `fn` value, also inside a type argument or an
array (`Option[CB]` is not an `Option[fn(T, U) V]`, S01/S08). An integer
is not a callback either: only the literal `0` (the null constant; not a
folded expression such as `1 - 1`) converts implicitly, also as an
`if`/`match` arm or an array element beside a callback and as `[0, 0]` for
`[CB; 2]`; a callback compares only with a callback or `0` (`c == i` is S06,
also through references), and `n as CB` needs `unsafe` (S11).

## Trait objects

`dyn Trait` — dynamic dispatch through a data pointer and vtable. A value of
a type implementing `Trait` converts to `dyn Trait` wherever `dyn Trait` is
expected (a declaration, an argument, a returned value, a field, a generic
argument such as `Array[dyn Trait]` or `Box[dyn Trait]`), and calling a trait
method dispatches through the vtable. For a generic type the impl must
target its type arguments: with only `impl Run for W[i64]`, a `W[String]`
(or `W[CB]` beside `impl Run for W[fn(i64) i64]`) does not convert to
`dyn Run` (S01), as `w.run()` is S08, and does not satisfy a bound
`T: Run` (S04), also for a trait of `@associated` functions only
(`T.make(n)`) and a generic trait (`impl Conv[i64] for P[A, fn(i64) i64]`
does not satisfy `C: Conv[i64]` for `P[i64, i64]`); `impl Run for W[T]`
covers every `W`. The impl's binders follow the impl-target rule of
[declarations](declarations.md#inherent-implementations): `T` in
`impl Run for W[T]` stays a binder beside a `struct T` or `type T`, while a
qualified argument (`W[stream.ByteSink]`) and a declared type shadowed by a
local or a parameter (`W[K]` beside `const K`) stay concrete. The error
names the impl's targets. A bound argument behind a reference (`f(&p)` for
`f[T: Run](x: T)`, also `&&W`) is checked against the referenced type
(`&P[i64, i64]` is S04 with only `impl Run for P[A, String]`), and stands
in for it only when every method of the trait borrows `self` (`&Self!` only
when every level is exclusive) and names `Self` nowhere else; an
`@associated` function that does not name `Self` is allowed, and so is a
by-value `self` of a scalar behind one reference (`T = &i64`). A by-value
`self` of anything else, `T: Eq` (`other: &Self`) and a `&Self!` method
with `T = &W` are S04. The further levels (`x: &T!` with `T = &W!`, `c[i]`
of `c: &C` with `C = &G`) are loaded. A shared `&str` is the view itself
(only a `&Self!` method is S04); a reference to a `str` view (`&str!`,
`&&str`) is S04. A raw pointer (`T = *W`, also behind references: `&*W`)
satisfies no bound but `Copy` and `Transfer`. `Display`, `Copy` and `Transfer` take any reference. A
trait cannot be implemented for a reference (`impl Index[usize, i64] for
&G!` is S14). The conversion is one way: a `dyn Trait` is not accepted where a concrete type
is expected (S01). A fixed array of trait
objects takes a literal of concrete elements (`const d: [dyn Val; 1] = [K
{ a: 5 }]`): each element becomes its own trait object. An array value of a
concrete type (`= a` of `a: [K; 1]`) keeps that layout and does not convert
(S01). A concrete element or `match`/`if` arm beside trait objects converts
too (`[x, K { a: 2 }]`, `if c { x } else { K { a: 1 } }` of `x: dyn Val`),
while a trait object never becomes a concrete type. Where a `dyn Val` or a
`[dyn Val; N]` is expected, the elements and arms may have different concrete
types, in any order (`[K { a: 2 }, M { .. }]`, `if c { K { .. } } else { M {
.. } }`), also as payloads (`if c { Some(K { .. }) } else { None }` as an
`Option[dyn Val]`, `Ok(..)` of a `Result[dyn Val, E]`). Without an expected type the first element decides: `[K { a: 2 },
x]` is S01, `[x, K { a: 2 }]` is a `[dyn Val; 2]`. A closure returning `[dyn Val; N]`
converts a literal body the same way (`|| [K { a: 3 }]`).

```quazi
trait Readable { fn read(self: &Self) i32; }
struct Counter { value: i32 }
impl Readable for Counter { fn read(self: &Counter) i32 { ret self.value; } }

fn main() i32 {
    var value: dyn Readable = Counter { value: 42 };
    ret value.read() - 42;
}
```

A value whose type is a generic parameter bounded by the trait converts the
same way: in `fn keep[T: Show](item: T) { const object: dyn Show = item; }`
each specialization builds a trait object of its concrete type (a primitive
type argument is a compile error: trait objects hold named types).

A call argument `&value` (or any `&Concrete`, including `&T` with
`T: Trait`) is accepted where `&dyn Trait` is expected. The call borrows the
value through a temporary trait object released at the end of the full
expression; the value itself stays owned by the caller. Views the callee
returns through it (a `str` from a trait method) point into the value and
stay valid, but a result containing a `&dyn` is rejected (S10): bind the
value as `dyn Trait` first when a `&dyn` must outlive the call. Only shared references
convert; `&value!` for `&dyn Trait!` still needs a `dyn Trait` value.

```quazi
trait Readable { fn read(self: &Self) i32; }
struct Counter { value: i32 }
impl Readable for Counter { fn read(self: &Counter) i32 { ret self.value; } }

fn describe(item: &dyn Readable) i32 { ret item.read(); }
fn main() i32 {
    const counter = Counter { value: 42 };
    ret describe(&counter) - 42;   // counter is still owned here
}
```

Through a reference, `&dyn Trait` calls the trait's `self: &Self` methods
and `&dyn Trait!` also its `self: &Self!` methods (S07 otherwise). Because a
trait object might hold views, an exclusive loan `&value!` passed inside a
larger expression (such as an `if` condition) can last to the end of the
enclosing block; bind the call's result first (`const n = bump(&value!);`)
to end the loan at that statement.

A trait object owns its value: when the trait object is destroyed, so is the
value (its `free` hook runs and its owned fields are released). A method
whose receiver is `self: Self` consumes the value; the trait object then
only releases its own storage.

## Prelude types

The prelude automatically provides `String`, `Box[T]`, `Array[T]`,
`Option[T]`, `Result[T, E]`, common traits, `Range`, `fmt`, `PanicInfo`, and
parse errors. No import is required for these types.

## No dynamic `any` type

Quazi has no dynamic value type; `any` is an ordinary identifier
([D-010](../decisions/README.md#d-010-runtime-dynamic-values)). Functions
that format values take `...args: Display`
([D-024](../decisions/display-variadics.md)); use generics or `dyn Trait`
for polymorphism.

## Conversions

Numbers and `bool` never change type implicitly where the slot would need a
conversion: assigning, passing or returning a value of another numeric type
is S01 unless every value of the source type is a value of the target type
(`i32` to `i64`, `u8` to `u32`, `f32` to `f64`). Narrowing, changing
signedness, integer/float and number/`bool` need an explicit `as` (or a
comparison for `bool`):

```quazi
fn main() i32 {
    const small: i32 = 7;
    const wide: i64 = small;          // widening: allowed
    const byte: u8 = wide as u8;      // narrowing: explicit
    const ratio: f64 = small as f64;  // int to float: explicit
    const flag: bool = small != 0;    // number to bool: compare
    if flag && byte > 0 && ratio > 0.0 { ret 0; }
    ret 1;
}
```

The operands of an integer operator follow the same rule: the narrower one
widens, so `byte + word` of a `u8` and a `u32` is a `u32` in either order
([D-051](../decisions/evaluation-order-and-operators.md)).

Literals take the type their context needs (`const x: u8 = 200;`,
`const half: f32 = 0.5;`) as long as the value fits. An integer literal
expression (also parenthesized: `(2)`, `(1 + 2)`) in a float slot is that
float: `const y: f64 = 2`, `f(-3)` for an `f64` parameter, `x += 2` of
`x: f64`, an operand beside a float or a float reference (`1.5 + 2`,
`2 * x`, `x < 2`, `r + 1` of `r: &f64`), the integer literal arms of a
float `match`/`if` and the elements of `[1, 2]` for `[f64; 2]` hold 2.0,
-3.0, 3.5 and so on; so does the constant `a` of `const a: f64 = 3` in
`a - 1`. Integer literal arms or elements before a float one take that
float too: `if c { 1 } else { 2.5 }` is an `f64` and `[1, 2.5]` an
`[f64; 2]`. An integer value is not a float (S01): `[n]` of `n: i64` for
`[f64; 1]`, `[x, n]`, `if c { 2.5 } else { n }`, `x + n`, `x == n` and
`x += n` of `x: f64` need `n as f64`. An array literal for a fixed array
has exactly its length at every level: `[1, 2]` is not a `[i64; 4]`
(S01, or S08 as an argument or field).

In a generic body an integer literal next to or in place of a bare type
parameter (`x + 1`, `[x, 1]`, `[1, x]`, `if c { x } else { 7 }`, `y = 5`
of `y: T`, `x == 1`) is checked per specialization: it is that integer for
an integer `T` it fits (`300` for `u8` is S06), the null constant `0` for a
pointer or C callback `T`, and a compile error (S01) for any other `T`
(`f64`, `String`). An integer and a float never combine either: `y * x` and
`x == y` of `y: f64` with an integer `T` are errors. Write a value of the
parameter's type instead (pass it in). The result of `1 + x` is a `T`, like
that of `x + 1`. A signed and an unsigned integer value do not combine in a
generic body either: `a < b` of `a: A` and `b: B` is an error (S06) for
`i32` and `u64`.

Every other value a generic body gives to a slot of another type is checked
the same way, once per specialization: a `T` returned, passed, assigned or
stored where an `f64` is expected (or the reverse), an arm or array element
of another type, and an `as` cast. An error names the specialization:
``specialization `f<i64>`: expected `i64`, got `f64` ``.

An integer literal must fit the integer type it initializes, is passed as or
returned as: `var y: u8 = 300;` and `const z: u8 = -1;` are S06 errors. This
also applies to expressions made only of literals (`9223372036854775807 + 1`
for an `i64`), to a literal arm or element that takes a narrow type
(`const x: u8 = if c { 300 } else { 1 };`, `[x, 300]` of `x: u8`), and to a
literal beside another integer, whose type it takes (`300 / x`, `x < 256`,
`x += 300` of `x: u8`, `n > -1` of `n: u64`). Use an explicit `as` cast to
truncate on purpose. An expression made only of literals has its exact value,
also when a step of it needs more than 64 bits (`18446744073709551615 * 2 / 2`
is 18446744073709551615); one whose value no integer type holds is S06
everywhere but under a cast.

A literal that nothing else types is an `i32`, or an `i64` or `u64` when its
value needs one: `const x = 5000000000;` is an `i64`. The literal of `1 << n`
takes the type its context needs, that of the integer beside it, or that of a
cast around it: `const m: u64 = 1 << n;`, `x | (1 << n)` of `x: u64` and
`(1 << n) as u64` have 64 bits, `const m = 1 << n;` is an `i32`. A choice
of literals takes the type of its neighbour in the same way:
`(if c { 100 } else { 50 }) + x` of `x: u8` is a `u8`. A computed literal such
as `1 << n` never takes a narrower type of its neighbour with the same sign,
where it could not hold its value: beside an `i16` it stays an `i32`.
Arithmetic on such shifts, or a choice of them, under a cast to a type of 32
bits or less is done in `i64` before the cast takes the low bits
(`((1 << n) - 1) as u32` is a mask of `n` bits up to `n = 32`), and under one to
a type of 64 bits in that type; in `i64` where an operand does not fit it
(`(-(1 << n)) as u64`) or the cast is to a float.

The arms of an `if` or `match`, the elements of an array literal and the
bounds of a range have one type. Where a type is declared, each of them must
convert to it. Otherwise literals take the type of the others, and of two
integer types the one that holds every value of the other is taken: `[a, w]`
of `a: u8` and `w: u32` is a `[u32; 2]`, and `for i: a..w` counts in `u32`.
When neither does (`u64` and `i64`), convert one with `as` (S01). An array
converts like its elements: a `[u32; 2]` is no `[u8; 2]`.

`as` performs explicit numeric conversion:

```quazi
const wide: i64 = 42 as i64;
const byte: u8 = 256 as u8; // truncation: 0
const ratio: f64 = 7 as f64 / 2.0; // 3.5
const clamped: u8 = 300.0 as u8; // saturation: 255
```

`as` converts between the integer and floating families with Rust's
rules (D-021): integer to `f32`/`f64` rounds to nearest-even, directly to the
target precision; `f32`/`f64` to integer truncates toward zero and saturates,
so values beyond the target range become its minimum or maximum and NaN
becomes 0. `f64 as f32` rounds to nearest. Integer casts to a narrower or
differently signed type keep the low bits (`300 as u8` is 44, `(-1) as u32` is
4294967295). `as` binds tighter than unary minus: `-1 as u16` is
`-(1 as u16)`; write `(-1) as u16`. `f16` has no cross-family conversion. Integer overflow checking is not a substitute for input validation;
parsing returns `Result` and rejects malformed or out-of-range values.
