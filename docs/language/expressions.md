# Expressions

Audience: language users and implementers.

## Operator precedence

From lowest to highest precedence:

| Precedence | Operators | Associativity |
| --- | --- | --- |
| 1 | `=`, `+=`, `-=`, `*=`, `/=`, `%=` | Right |
| 2 | `\|\|` | Left |
| 3 | `&&` | Left |
| 4 | `==`, `!=` | Left |
| 5 | `<`, `<=`, `>`, `>=` | Left |
| 6 | `\|` | Left |
| 7 | `^` | Left |
| 8 | `&` | Left |
| 9 | `<<`, `>>` | Left |
| 10 | `+`, `-` | Left |
| 11 | `*`, `/`, `%` | Left |
| 12 | `**` | Right |
| 13 | Unary `-`, `!`, `&`, `*` | Prefix |
| 14 | `as` | Left |
| 15 | Calls, indexing, field access | Left |

Parentheses override precedence. `**` is the power operator between two
operands; in prefix position (`**rr`) it is two dereferences, so `**rr` of
a `&&T` reads the `T`.

## Arithmetic

```quazi
const sum: i32 = 3 + 4;
const product: f64 = 2.5 * 4.0;
const power: i32 = 2 ** 10;
const remainder: i32 = 17 % 5;
```

Integer arithmetic is checked ([D-022](../decisions/checked-integer-arithmetic.md)):
`+`, `-`, `*`, unary `-`, and `MIN / -1` panic when the result does not fit
the type (`attempt to add with overflow`), and the same operation on
constants is a compile error. Use `a.wrapping_add(b)`, `wrapping_sub`,
`wrapping_mul` or `wrapping_neg` to wrap around on purpose.

Integer division by zero panics. Floating-point division by zero produces
signed infinity; `0.0 / 0.0` produces NaN.

Eager `+ - * / %` and unary minus require numeric values. Concrete generic
instantiations satisfy the same requirements. Unary minus on references requires
explicit dereference. Known numeric reference binary operands load their values.
`+` on text ([D-035](../decisions/concatenation-and-operator-traits.md))
returns a new owned `String`, freed automatically: `str + str`, `String + str`,
`String + String` and `str + String`. An owned `String` operand is consumed
(its buffer is reused); a `str` operand is copied. Two compile-time constants
(`"a" + NAME`) stay a constant `str`. `s += x` on a `String` appends
(`s = s + x`); a `str` variable cannot take the owned result, call
`.as_str()` on a `String` bound elsewhere instead.

User types overload `+`, `-`, `*`, `/` and `%` (and `+=` ... `%=`) with the
prelude traits `Add[T]`, `Sub[T]`, `Mul[T]`, `Div[T]` and `Rem[T]`, whose
method takes the right operand and returns `T`:

```quazi
@derive(Copy)
struct V { x: i32, y: i32 }
impl Add[V] for V {
    fn add(self: V, rhs: V) V { ret V { x: self.x + rhs.x, y: self.y + rhs.y }; }
}
fn main() i32 {
    var v = V { x: 1, y: 2 } + V { x: 3, y: 4 };
    v += V { x: 1, y: 1 };
    ret v.x;
}
```

`a + b` calls `a.add(b)`, so a non-`Copy` left operand is moved. Only an
`impl Add[...] for Type` overloads `+` (a method merely named `add` does not).
Built-in numeric operators keep their meaning. In generic code, `a + b` with
`a: T` needs a bound such as `T: Add[T]`; an unbounded `T` instantiated with
`str` is rejected, because text concatenation returns `String`, not `T`.

`s += x` on a `String` place (a local, a field) appends in place with
`push_str`. A compound assignment through an operator trait needs a local
variable target; write `place = place + value` otherwise. Inside a `{...}`
placeholder `str + str` works as before; an operator that becomes a call
(`String` text, an operator trait) must be bound to a name first. Raw pointer `+`/`-` integer uses byte offsets with the pointer
on the left; pointer differences are unsupported.

Floating `%` uses a quotient truncated toward zero, preserves the dividend's
zero sign, yields NaN for infinite dividends or zero divisors, and returns a
finite dividend unchanged for infinite divisors. An integer literal beside a
float operand is that float (`1.5 + 2`, `2 * x`); an integer value beside one
is S01 (`x + n` needs `n as f64`, see [conversions](types.md#conversions)).
Integer literals of a generic body specialized to a float (`x + 1` of `x: T`
with `T = f64`), narrow-result normalization and `**` lowering remain
incomplete;
these checks do not establish general numeric correctness. See
[upgrade guidance](../migrations/arithmetic.md).

Two integers of the same signedness and different widths give the wider type
([D-051](../decisions/evaluation-order-and-operators.md)): `byte + word` and
`word + byte` of a `u8` and a `u32` are both a `u32`, computed and
overflow-checked as one. The result needs `as u8` to become a `u8` again.
Mixed signedness (`i32 + u32`) is S01.

## Compound assignment

Mutable lvalues support `+=`, `-=`, `*=`, `/=`, `%=`. The value may not be
wider than the target (`byte += word` is S01, write `byte += word as u8`):

```quazi
var count: i32 = 0;
count += 1;
count *= 2;
```

Prefix and postfix `++` and `--` are supported:

```quazi
count++;
++count;
count--;
```

## Comparison

`==`, `!=`, `<`, `<=`, `>`, `>=` compare values. String comparisons compare
contents lexicographically, not addresses. Signedness affects integer
comparisons. Ordering accepts integer pairs, float pairs or recognized strings,
including through generic helpers; mixed integer/float ordering is rejected,
except that an integer literal beside a float is that float (`x < 2`).
Use explicit comparison methods for other structured values. Struct and enum
values (including `Option` and `Result`) are heap handles, so `==` and `!=` on
them are rejected with `S06`; test a variant with `match`
(`match kind { Kind.A: true, _: false }`). Earlier compilers accepted the
operators and compared addresses, so even `Kind.A == Kind.A` was false. Runtime String
identity validation remains incomplete; see [the implementation boundary](../internals/operator-requirements.md).

## Logical operators

`&&` (logical AND) and `||` (logical OR) short-circuit. `!` is logical NOT.

`&&` and `||` accept booleans or integers. Zero is false and nonzero is true;
the result is always a `bool`, with canonical `false`/`true` values, rather than
the integer value of an evaluated operand. The right operand is evaluated only
when needed to determine the result.

`!` of an integer has the integer's type: 1 for zero, 0 for any other value.

```quazi
var ok: bool = true && false;
ok = true || false;
ok = !ok;
```

## Bitwise operators

`&` (AND), `|` (OR), `^` (XOR), `<<` (left shift), `>>` (right shift).
`&`, `|` and `^` also accept two Boolean operands and return Bool. Shifts require
integer operands. These constraints apply to concrete generic instantiations;
floats and arbitrary owning values are rejected. This does not define normalization
of noncanonical Bool values created through casts or foreign code.
An integer literal beside `&`, `|` or `^` takes the type of the other operand
and must fit it (`byte | 256` of a `u8` is S06). Of two integers of different
width, the result has the wider type: `byte | word` of a `u8` and a `u32` is a
`u32`, and needs `as u8` to become a `u8` again. In a generic body `x | y` has
the type of `x`, so a specialization whose `y` is wider is S01.
Right shift is sign-preserving for signed integers and zero-extending for
unsigned integers. Results preserve the integer type:

```quazi
var bits: u32 = 0xFF & 0x0F;
bits = bits | 0x01;
bits = bits ^ 0x0F;
bits = bits << 2;
bits = bits >> 1;
```

## Type casts

`as` performs explicit numeric conversions and conversions between
supported pointer/function-pointer representations:

```quazi
const wide: i64 = 42 as i64;
const index: usize = length as usize;
const mean: f64 = total as f64 / count as f64;
const whole: i32 = 3.99 as i32; // 3
```

`as` converts between the integer and floating families with Rust's
rules (D-021): integer to `f32`/`f64` rounds to nearest-even, directly to the
target precision; `f32`/`f64` to integer truncates toward zero and saturates,
so values beyond the target range become its minimum or maximum and NaN
becomes 0. `f64 as f32` rounds to nearest. Integer casts to a narrower or
differently signed type keep the low bits (`300 as u8` is 44, `(-1) as u32` is
4294967295). `as` binds tighter than unary minus: `-1 as u16` is
`-(1 as u16)`; write `(-1) as u16`. `f16` has no cross-family conversion.

References do not cast (S06): `p as &T!` of a shared `p` would write
through a shared borrow, `p as &G!` of `p: &F!` (with `F = fn(&String)
usize`, `G = fn(&String!) usize`) would store a `fn(&String!)` in a
`fn(&String)` slot, and an identity cast changes nothing. Pass the
reference itself: `&T!` lends as `&T` where `&T` is expected. A cast between
function types accepts what the implicit conversion does. A struct, enum, array, slice or trait object casts only to
the same type (aliases aside), since a cast converts no element (`[G; 1] as
[F; 1]`, a cast between unrelated structs, `[d] as [K; 1]` of a `dyn`
element or `[5, 0] as [bool; 2]` is S06); a value whose type arguments are
not inferred yet (`Array.new()`) needs an annotated binding (`var out:
Array[u8] = Array.new()`).

## Function calls

```quazi
const result: i32 = compute(10, 20);
```

### Named arguments

Positional arguments must precede named arguments:

```quazi
greet(punctuation="!", name="Quazi");
```

Arguments are evaluated left to right in the order they are written, named
ones included, and then passed to the parameters they name:
`w(p(1), c=p(3), b=p(2))` runs `p(1)`, `p(3)`, `p(2)`, as `qo w(...)` does.
Moves and borrows are checked in the same order, so
`w(c=s.len(), b=take(s))` is accepted and `w(c=take(s), b=s.len())` is a use
of a moved value (S10). The fields of a struct literal are evaluated in the
order they are written too, whatever order the struct declares
([D-049](../decisions/evaluation-order-and-operators.md)):
`Entry { size: s.len(), text: s }` is accepted.

A function type names no parameters, so a call through a `fn` value takes
positional arguments only: `f(n=4)` of `f: fn(i64) i64` is S09.

### Quazi variadics

A typed final parameter `...values: T` collects additional arguments:

```quazi
fn sum(first: i32, ...rest: i32) i32 { ... }
sum(1, 2, 3, 4);
```

Inside the function the parameter is a slice (`rest.len()`, `rest[i]`).
`...rest` as the last argument of another variadic call forwards it:

```quazi
fn total(...values: i32) i32 { ret sum(0, ...values); }
```

`...values: Display` accepts any values whose types implement `Display`; each
arrives as its text. Formatting functions are written this way
([D-024](../decisions/display-variadics.md)):

```quazi
import std.io.println;

fn report(template: str, ...args: Display) void {
    const text = format(template, ...args);
    println(text.as_str());
}
report("{} of {}", 3, "four");
```

The template is the `str` parameter directly before the tail
([D-050](../decisions/evaluation-order-and-operators.md)). Parameters in front
of it are ordinary arguments (`fn log(level: i32, template: str, ...args:
Display)`, called as `log(2, "x={}", 7)`): an owned one moves
into the call, and a `&str!` one passes the place, not its text. A call
evaluates its arguments in written order, named ones included; a literal
template's `{expr}` placeholders run where the template is written, before
the values of the tail. The texts of the tail belong to the call: an element can be
read, copied into a local container or formatted again, but not returned
or stored where it outlives the call. A `...: Display` tail forwards into
a `...: Display` call; a `...: str` tail only into one without a template
(`fn vd(...ys: Display)`); forwarding `...xs` of `...xs: i64` is S08
(format the values first), and so is a forwarded tail for a `{}` beside `{expr}`
placeholders of a literal template (`log(1, "x={x} {}", ...args)`), which
give the tail its values too. A callee without a template (`fn vd(...ys:
Display)`, `fn sum(n: i64, ...ys: Display)`) formats nothing: a literal is an ordinary value, interpolated where it is written. All
of this holds for functions, methods and functions of a type alike
(`L.mk("{}-{}", 9, 1)`), except a method called through its type: in
`L.log(&l, "{} {}", 1, 2)` the template's empty `{}` is S01 (write
`l.log("{} {}", 1, 2)`). A `dyn Display` value is shown through its own
`to_string`.

Bare `...` is reserved for C variadic `@api` declarations.

An arm of a `match` or `if` used directly as a trait-object receiver may
convert a fresh value to `dyn` (`(if c { one() } else { K { .. } }).show()`),
but not a named one (S10); bind the whole expression to a `const` first.

## Indexing

`collection[index]` accesses elements. Safe indexing is bounds-checked:

```quazi
const first: i32 = items[0];
items[0] = 42;
```

A user type indexes through the `Index` trait: `g[i]` calls its `index`,
and each operand is typed and checked against `index`'s parameters as a
method argument is (`g[99]` for `impl Index[CB, i64]` is S08, as
`g.index(99)` is; `g[Some(5)]` for `Option[i64]` takes the parameter type;
`g[1, 2]` for a one-index `index` is S08). An owned operand moves into
`index` as an argument does (`o[st]` of `impl Index[String, i64]` moves
`st`; a later use is S10). As in built-in indexing, any
integer indexes a 64-bit integer parameter (`i64`, `u64`, `isize`,
`usize`), which receives the full value (`a[i]` of `Array[T]` with
`i: i32`, `text[i]` with `i: usize`); a narrower parameter takes its own
type (`g[n]` of `n: i64` for `index(self, i: u8)` is S01), and an integer
literal must fit the parameter. Indexed assignment supports fixed arrays,
slices and `Array`; an `Index` implementation only reads, even beside a
`set` method. A user `[]` takes its receiver through at most one reference:
`rr[i]` of `rr: &&W` is S04 (write `(*rr)[i]`). A user `index` returning a
value makes a temporary like any call: `const s = g[0].as_str()` of an
`Index[i64, String]` is S10 (bind `g[0]` first); one returning a reference
borrows `g`.

## Field access

```quazi
const x: f64 = point.x;
const name: str = user.name;
```

A field that the type does not have is S04 wherever it is written, also as an
assignment target (`n.a = 5` of `n: i64`), and so is an index into a type that
has none (`d[0]` of `d: dyn Val`). Fields and the methods of a type's own `impl`
are reached through any number of references (`r.a`, `r.me()` of `r: &&W`); a
trait method of a bounded `T` too, one of a `dyn` value through one. Parentheses
around a place change nothing: `(p.a).b` moves and borrows as `p.a.b`.

## Method calls

Methods are called with dot syntax:

```quazi
const length: usize = text.len();
const upper: String = text.to_uppercase();
```

## Closures

Closure expressions create function values. Parameters are inferred from an
expected `fn(...) Return` type:

```quazi
var double: fn(i32) i32 = |value| value * 2;
var add: fn(i32, i32) i32 = |a, b| a + b;
```

Context for parameter inference may come from a typed binding, assignment,
return, or a function argument. A standalone closure binding needs an explicit
function type.

A closure captures plain scalars by copy and owned values (structs, enums,
`String`, `Array`) by move: the variable is moved into the closure, which
borrows it each time it runs and destroys it together with its environment
(D-023 В14Г). Shared references, `str` views and slices are captured by copy;
an aggregate holding borrows (`struct A { r: &i32 }`, `Array[&T]`) is
captured like any owned value. The closure holds their borrows like a struct
holding them would
([safety](safety.md#function-value-ownership)). Moving a capture out of the
body is only possible in a one-shot `qo` call; other closures may run more
than once:

```quazi
fn make_counter() fn() usize {
    const name: String = String.from("Quazi");
    ret || name.len();        // `name` lives as long as the closure
}
```

A closure that captures borrows cannot outlive what they borrow, cannot be
returned past it, and cannot reach another thread. A variadic parameter's
slice belongs to the call, so a closure capturing it (or the slice itself)
cannot be returned; its elements may be.

A closure may change a captured `var` ([D-044](../decisions/mutable-captures.md)):

```quazi
var count: i32 = 0;
const bump: fn() void = || count += 1;
bump();
bump();
// `count` is usable again after the closure's last use: 2
```

Assigning the variable (also `count.field = ..`, `count[i] += ..`, `++count`)
or borrowing it exclusively in the body (`|| push_all(&items!)`,
`|| (&items!).push(x)`) makes the closure take `&count!` where it is
created. While the closure is live, `count` is exclusively borrowed: using
it outside the closure is S10 ("borrowed at" points at the closure). Such a
closure holds an exclusive reference, so it cannot return or store borrowed
values, cannot reach another thread and cannot outlive `count`
([function value ownership](safety.md#function-value-ownership)). A
`const` or parameter cannot be changed by a closure (S07): assigning it,
`&p!` of it kept exclusive (`|| bump(&n!)`) or an exclusive method on it
would change the closure's copy, so copy a parameter into a local `var`
first. The variable of a `for` loop is changed like a `var` in the loop's
body; a closure in the header of a C-style `for` cannot change that loop's
own variable (S07). `&p!` lent on as a shared reference (`|| peek(&w!)` with `peek(x:
&W)`) or dereferenced to a value changes nothing and is allowed, and so is
writing through a reference the capture holds (`|| bumpw(&l.target!)`
with `target: &W!`). Captures the body only reads are copied (or moved,
for owners) when the closure is created.

Current closure limitations:

- A method with an exclusive receiver called directly on a captured variable
  (`|| items.push(x)`) is S07: write `(&items!).push(x)`, which borrows
  `items` for the closure's lifetime. The explicit form
  (`const p = &count!; || *p = *p + 1`) keeps working.
- The implicit `&count!` is taken at the start of the statement that creates
  the closure, so the statement's other uses of `count` conflict with it
  (`f(count, || count += 1)` is S10), and so do two mutating closures in one
  `if`/`else if` chain, `for` header or `match` scrutinee and the statement's
  body. Bind such a closure to a `const` in a statement of its own.
  Closure parameters and results may be plain
  scalars, references (`&T`, `&T!`), `str` views, slices and owned values
  (`String`, structs, enums, generic containers, fixed arrays, `fn` values,
  trait objects; a concrete body converts to a `dyn` result). A closure owns its by-value parameters like a
  function: each is destroyed when the call ends unless the body moves it
  (also one field of it); an owned result moves to the caller. A borrowed result
  may not point into the closure's environment or its by-value parameters
  ([function value ownership](safety.md#function-value-ownership)):

  ```quazi
  const longer: fn(str, str) str = |a, b| if a.len() > b.len() { a } else { b };
  const owner = String.from("text");
  const view = owner.as_str();
  const get: fn() str = || view;     // not `|| owner.as_str()`
  ```
- A struct field or enum payload may hold a closure
  (`struct Handler { run: fn() i32 }`, called as `(h.run)()`); the
  aggregate owns it and destroys its captures once. Generic holders own
  closures the same way (`Option[fn() i32]`, `G[fn() i32]`, a generic
  function's `T`), and `Array[fn() i32]`: take a closure out with `remove`
  (indexing by value is S10, as for any owned element), and fixed arrays
  (`var a: [fn() i32; 2] = [f, g]; a[0] = h;` destroys the replaced
  closure). A variadic tail may carry closures (`...fs: fn() i32`, called
  as `(fs[i])()` or iterated). A reference to a closure borrows it, also
  in declared types (`struct H { f: &fn() i32 }`). A closure may be
  called through a reference (`(*r)()`, `(*a.get_ref(0))()`), but not
  copied out of it (`const g = *r;` is S10).
- A function that sends a parameter able to hold borrows to another thread
  cannot be used as a `fn` value, and a closure may not send such a
  parameter at all (`|f| thread.spawn(f)` is S10; see
  [safety](safety.md)).
- Parameter and return types must match exactly; numeric conversions do not
  adapt a function signature.
- A `void` closure body may be an assignment (`|v| p.total = v`) or a call
  whose result is a plain `Copy` value, which is discarded
  (`|| (|| n += 1)()`); a body of number literals, also as array elements
  or arms, takes the declared result type (`fn() usize = || 0`,
  `fn() f64 = || 1`, `fn() [f64; 2] = || [1, 2]`), and so does a sum or a
  shift of them (`fn(u16) u16 = |w| 1 + (if c { 2 } else { 3 })`).

See [closures migration](../migrations/closures.md).

## Qoroutines (`qo`)

`qo f(args)` runs the call in a new qoroutine and evaluates to a
`Qoroutine[T]`, where `T` is the call's result type. `handle.join()` waits for
the qoroutine and returns `Result[T, QoroutineError]`:

```quazi
fn square(n: i64) i64 { n * n }

fn main() i32 {
    const handle: Qoroutine[i64] = qo square(7 as i64);
    const value = handle.join().unwrap(); // 49
    0
}
```

Qoroutines are scheduled M:N on a pool of OS worker threads that starts on the
first `qo` ([D-019](../decisions/qoroutines.md)). The operand must be a call
or a closure without parameters: `qo || text.len() + job.id` runs the closure
once in the new qoroutine, moving its owned captures there (using them
afterwards is a use-after-move error; a captured reference cannot cross the
thread boundary). When `main` returns, the program ends and running
qoroutines stop.

A qoroutine that calls `join` gives its worker to other qoroutines while it
waits, so joins may nest arbitrarily deep; `join` outside a qoroutine yields
its OS thread.

Arguments that are variables move into the qoroutine: owned values such as
`String` and structs are consumed by `qo` (using them afterwards is a
use-after-move error), scalars are copied. Every other argument
expression is evaluated in the spawning context, in the order the
arguments are written (named ones included), before the qoroutine starts,
and its value moves in the same way: `qo work(j.s, j.id + 1)` moves the
field `j.s` like an ordinary call would, and `qo work(s, s.len())` is a use
after move. A panic or a `?` in an argument therefore happens in the
spawning code, not in the qoroutine. An argument cannot be a reference or a
view; a reference to a number or a `bool` passed to a parameter of that
type is read, as in an ordinary call, and the value is copied. A closure
literal argument is created in its turn, and a generic callee infers its
parameter types from the other arguments, as an ordinary call does
(`qo apply(|x| x + 1, k())`). Literals, numeric literal expressions
(`3 + 4`, `-1`) and a forwarded `...values` are left in place; a string
literal with placeholders is formatted in the qoroutine (its placeholders
read the variables it captures). `qo || f(args)` instead evaluates the
arguments inside the qoroutine.

Results move out through `join()` the same way: a qoroutine may return a
`String` or a struct.

References and `str` views cannot be passed or returned, and every argument
and the result must be [transferable](#values-that-cross-threads).
Dropping a handle without `join` detaches the qoroutine: it keeps running,
and its task record and unclaimed result are released when both the handle
is gone and the qoroutine has finished. Current limits: at most
1024 qoroutines (256 on Windows) are alive at once.

On Linux, qoroutines are preempted: a qoroutine that runs for 10 ms without
waiting is moved back to the run queue, so busy loops cannot starve others.
Windows, NetBSD and programs that link libc are scheduled cooperatively (a
qoroutine runs until it finishes or waits in `join`, `send` or `receive`).

A panic inside a qoroutine prints `qoroutine panicked at '...'`, ends only that
qoroutine and makes its `join()` return `Err(QoroutineError.Panicked)`, also
when the program has a custom `@panic_handler` (which runs only for fatal
panics); the owners pending in the abandoned qoroutine's frames are destroyed first
([D-041](../decisions/isolated-panic-cleanup.md)). A panic outside
qoroutines ends the program with status 101 as before.

### Channels

`Channel[T]` is a bounded FIFO for qoroutines (built in, no import):

```quazi
fn produce(ch: Channel[i64], count: i64) i64 {
    for i : 0..count { ch.send(i as i64); }
    ch.close();
    count
}

fn main() i32 {
    const ch: Channel[i64] = Channel.new(16);
    const writer = ch.clone();
    const producer = qo produce(writer, 100 as i64);
    var total: i64 = 0;
    for (true) {
        const value = ch.receive();          // Option[i64]
        if (value.is_none()) { break; }      // closed and drained
        total = total + value.unwrap();
    }
    producer.join().unwrap();
    0
}
```

`send` waits while the buffer is full and panics on a closed channel;
`receive` waits while it is empty and returns `None` once the channel is
closed and drained; `close` stops further sends. The handle is reference
counted: `clone()` creates another owner (pass the clone to `qo`), and the
buffer is released with the last owner, destroying values nobody received.
A waiting qoroutine yields its worker. Any one-slot `Transfer` value can be
sent: scalars, `String`, `Array`, structs and enums of such values (see
[values that cross threads](#values-that-cross-threads)). `receive` returns
`Option[T]`, whose payload is one slot, so a multi-slot `T` such as
`[i64; 3]` is rejected (S14); send it inside a struct.

### Values that cross threads

A qoroutine may run on another worker thread, and `std.thread.spawn` starts
an OS thread, so what crosses those boundaries is checked
([D-036](../decisions/thread-transfer.md)). A type is `Transfer` when the
compiler infers it from its contents; nothing is declared by hand
(`impl Transfer for T` is an error):

- primitives, functions, and structs, enums and fixed arrays whose fields,
  payloads, elements and type arguments are `Transfer`;
- the library's owning types (`String`, `Array[T]`, `Box[T]`, `Channel[T]`,
  `Qoroutine[T]`) when their type arguments are;
- **not**: references, `str` views, trait objects, user types holding raw
  pointers, and types declared `@thread_local`, nor anything containing them.

`Channel[T]`, the result of `thread.spawn` and of `qo` require `T: Transfer`;
a `qo` argument must be transferable too, and so must every value any
closure captures (a closure value can reach another thread however it is
passed on). A bare raw pointer may be passed (using it takes `unsafe`
on the other side). Generic code forwarding values to these APIs declares
`T: Transfer`.

```quazi
@thread_local
struct Window { id: i64 }   // an OS handle bound to its thread

const ch: Channel[String] = Channel.new(4);   // ok
// const bad: Channel[Window] = Channel.new(4);  // S10: not transferable
```

## Match expressions

`match` evaluates an expression against a series of patterns:

```quazi
const label: str = match message {
    Data(value) if value > 0: "positive",
    Data(_): "other data",
    Message.Closed: "closed",
};
```

Match supports:

- Literal patterns: integers, floats, strings, booleans. An integer pattern
  must fit the type of the matched value (`300:` for a `u8` is S06).
- Binding patterns: `name` captures the matched value. A binding of a
  `Copy` aggregate (a `@derive(Copy)` struct, `Option[i64]`), whole or a
  part of the matched value (`V { a, .. }`, `Some(e)`), is a copy: the arm
  may replace the place it was matched from (`match h.v { e: seth(&h!) +
  e.x }` reads the old `e.x`).
- Wildcard: `_` matches anything without binding.
- Enum variant patterns: `Variant(payload)`, `EnumName.Variant(payload)`.
- Nested payload patterns.
- Struct patterns: `Point { x, y: 0 }` destructures a struct; a field written
  without `:` binds a variable of the same name, `field: pattern` matches a
  sub-pattern (literals, nested structs, enum variants), and `..` ignores the
  remaining fields. Without `..` every field must be listed. Struct patterns
  also work inside variant payloads (`Some(Point { x, y })`). C-layout
  (`@repr(C)`) structs cannot be destructured yet.
- Guards: `if condition` after a pattern.

Every arm has the same type. An arm that is an assignment (`x = v`,
`x += v`) has type `void`: it yields nothing, so a `match` of such arms is
a statement, and the assigned value stays with its target:

```quazi
match t {
    true: x = make(1),
    _: x = make(2),
};
use(x);
```

Mixing an assignment arm with a value arm (`true: v = 7, _: 0`) is a type
error (S01); write an `if` instead. When some arm always runs (an unguarded
catch-all, an enum scrutinee, or both `true` and `false`) and every arm
assigns an owner moved before the `match`, the owner is valid after it, as
after an `if` with an `else`.

Enum matches must be exhaustive: every variant must be covered, or a `_`
wildcard must be present. A variant arm whose payload is refutable covers
the variant only together with the other arms: `Some(Some(x))` and
`Some(None)` cover `Some`, while a literal payload (`E.A(1)`) needs another
arm for the remaining values (S09). Refutable struct sub-patterns are
checked at run time.

Known scalar value matches also require complete coverage or a catch-all arm.
If a value match reaches no arm at runtime, it traps; Void matches may fall
through. A nested refutable payload pattern requires its actual payload type.
A qualified constructor (`Pair.Both(a, b)`, `Option.Some(x)`, `Mb.Non`) has
its enum type once every type parameter is known from the payloads or the
expected type (a declared variable, a parameter, a field, a return type);
otherwise a user enum's constructor is S14 (`const m = Mb.Non;`, `bad(Ei.L(2.5))`
of `bad(x: i64)`), while `Option`/`Result` take the other payload from their
context. Each payload is checked against its field, in generic code too
(`Option.Some(v)` of `v: T` is not an `Option[&T]`).

A by-value `match` of an owned value (an enum, a struct, a `String`, an
`Array`, a closure or a `dyn` value; a local, a parameter, a field or a call
result) consumes it (D-021 В10А). The selected arm's bindings own their
payloads or fields and are destroyed at the end of the arm unless the arm
moves them on (also into a closure the arm returns); parts matched by `_` are
destroyed when the arm is chosen. A guard runs before its arm is chosen and
may only borrow: moving a binding or any other value in a guard is S10,
because a later arm or the code after the match still uses it. A matched
place that holds storage (an aggregate, a `String`) stays shared-borrowed
while a guard runs, so `e if reset(&v!) == 1` of `match v` is S10; a
scalar, view or reference scrutinee is snapshotted by value and may be
assigned. An arm cannot yield a reference out of its own by-value binding
through a call either (`e: e.me()` of `fn me(self: &V) &V` is S10, as `e:
&e` is), nor store one that outlives the arm (`e: keep = e.me()`): match
`&value` with a `ref e` binding to refer to the value itself. A call that
returns another argument is accepted (`e: e.pick(&z)` of a body `ret o;`). A
binding that is itself a reference lends its referent. A `?` that
leaves the function from a guard destroys the consumed value. Using the
matched value afterwards is S10 (use of a moved value). A struct or enum
with its own `free` hook is destroyed whole by the hook when the arm ends:
the bindings of its fields or payloads may be read and borrowed, but moving
or capturing one is S10 (clone it instead). `match &value` only inspects:
through a reference, a bare binding binds only `Copy` values (or reborrows
`&T!` through an exclusive `&(&T!)!`), and a struct pattern or an enum
payload binds only plain `Copy` values (numbers, `bool`, `str`, references,
raw pointers), unless the binding is written `ref name` (D-047): then it
binds a reference to the part, `&T` through `&value` and `&T!` through
`&value!` (also through a reference parameter), and borrows the referent
like any reference.

```quazi
struct P { name: String, n: i64 }

fn label(o: &Option[String]) usize {
    ret match o {
        Some(ref text): text.len(),   // text: &String
        None: 0,
    };
}

fn rename(p: &P!) void {
    match p {
        P { ref name, n }: name.push_str("!"),   // name: &String!
    };
}
```

`ref` on a by-value scrutinee is S14 (match `&value`). `ref` is a
contextual word: elsewhere it is an ordinary identifier. Matching a field place by value
consumes that field like any other operand (maintainer answer В10А); write
`match &value.field` to inspect it without moving it. `?` consumes an owned operand the same way: the success
payload becomes the result and a failure payload moves into the returned value.
The operand moves however the result is used: after `r?.len()`, `r` is
moved. A fresh scrutinee value (a call, a cast, a struct or array literal,
an `if`) is consumed like a local.

```quazi
fn take(slot: Option[String]) usize {
    ret match slot {
        Some(text): text.len(),   // `text` is destroyed after the arm
        None: 0,
    };
}
```

A match snapshots its scrutinee once before evaluating patterns and guards.
Boolean literals test truthiness: true matches any nonzero integer or Boolean
operand, false matches zero. Integer literals retain exact equality. Float
patterns use IEEE equality: signed zeros compare equal and NaN does not match
a numeric literal. String patterns compare length and bytes (D-030): an
embedded NUL is part of the text.
These rules do not establish canonical Boolean storage or change equality and
bitwise operations. See [the migration guide](../migrations/source-initialization.md).

A borrowed enum may be matched to inspect its variant, for example
`match view { Some(_): true, None: false }` where `view: &Option[T]`.
Its payloads may be tested against literals and bound when their type is a
plain `Copy` value (a number, `bool`, `str`, reference or raw pointer): the
binding is a copy and the enum stays untouched.

```quazi
enum Shape { Circle(i64), Rect(i64, i64), Empty }

fn area(shape: &Shape) i64 {
    ret match shape {
        Circle(r): r * r * 3,
        Rect(w, 0): 0,
        Rect(w, h): w * h,
        Empty: 0,
    };
}

fn main() i32 {
    const rect = Shape.Rect(2, 5);
    if area(&rect) == 10 && area(&rect) == 10 { ret 0; }
    ret 1;
}
```

Owned payloads (`String`, structs, other enums) cannot be bound through a
borrowed enum (S10); match the owned value to move them out.

A pattern that names a module-level constant compares the value with the
constant instead of binding a new name: `LIMIT: ...`, `limits.MAX: ...`
or an imported `MIN: ...`. The constant may be computed at compile time
([constants](declarations.md#constants)) and must have the scrutinee's kind
(integer, float, `bool` or `str`). A local binding with the same name
shadows the constant, so the name binds there.

```quazi
const LIMIT: i32 = 10;
const NONE: i32 = 0 - 1;

fn describe(value: i32) i32 {
    ret match value {
        LIMIT: 1,
        NONE: 2,
        _: 0,
    };
}

fn main() i32 {
    if describe(10) == 1 && describe(-1) == 2 && describe(3) == 0 { ret 0; }
    ret 1;
}
```

## `if` expressions

`if` produces a value when it appears where an expression is expected:

```quazi
fn abs(x: i32) i32 {
    const result: i32 = if (x < 0) { -x } else { x };
    result
}

fn sign(x: i32) i32 {
    ret if (x < 0) { -1 } else if (x == 0) { 0 } else { 1 };
}
```

- `else` is required; `else if` chains are allowed.
- Each branch contains exactly one expression with no `;`. Use an `if`
  statement, a function tail, or a helper function when a branch needs
  statements.
- The condition follows `if` statement rules: `bool`, or an integer that is
  true when nonzero.
- Branch types must be compatible like `match` arms. A branch of type `!`, such
  as `panic(...)`, is compatible with any type.
- Only the selected branch is evaluated, and its value (including an owned
  value) is moved out of it exactly once.

An `if` expression is equivalent to `match condition { true: then, _: else }`,
so its diagnostics report match arm mismatches. Design and alternatives:
[D-017](../decisions/expression-oriented-blocks.md).

## Range expressions

`start..end` creates an exclusive-upper-bound `Range`. `start..=end` creates
an inclusive-upper-bound range:

```quazi
for i : 0..10 { ... }      // 0 through 9
for i : 0..=10 { ... }     // 0 through 10
```

Outside loop headers, range expressions produce the prelude `Range` value,
consumed by APIs such as `std.random.range(0..=5)`.

Transparent aliases to enum types are resolved before checking match patterns,
payload bindings and exhaustiveness. An alias to `&Option[T]` keeps the same
borrowed-enum restrictions as the underlying reference.

## Error propagation

`expression?` unwraps `Some`/`Ok` values. `None` or `Err` returns early from
the nearest function or closure. `Option[T]?` requires an `Option[U]` return
type; `Result[T, E]?` requires `Result[U, E]`. The success types `T` and `U`
may differ. After transparent alias resolution, error types must match without
conversion: `?` never widens numbers, changes signedness or converts error
pointers. Handle and convert errors explicitly with `match` when needed.

A closure has its own return context and cannot propagate to the enclosing
function. Its return type must be known and compatible; wrapper-returning
closures currently also fail the separate closure-result ownership gate.
A constructor may be a `?` operand where its payload, or the type expected of
the unwrapped value, tells its types: `Option.Some(1)?`, or `Some(None?)` in a
function returning `Option[i32]`. `const n = None?;` leaves them open, and so
does the error type of `Ok(1)?`. Use a typed local, or a function with a
declared wrapper return type.
Incompatible or unknown propagation emits `S14`.

For example (fragment, requiring a `ParseError` type and `parse` method):

```quazi
fn port(text: str) Result[u16, ParseError] {
    const value = text.parse[u16]()?;
    ret Ok(value);
}
```

## String operations

String expressions support content comparison, slicing, and search:

```quazi
const equal: bool = name == "Quazi";
const slice: String = text[1:5];       // a new String holding a copy
const window: str = text.view(1, 5);   // a view of the same bytes, no copy
const reversed: String = text[::-1];   // a step builds a new String too
const found: bool = text.contains("hello");
```

`text[a:b]` (rune indices, either bound may be omitted, negative indices
count from the end, out-of-range bounds are clamped) returns a new owned
`String` holding a copy of those runes ([D-043](../decisions/array-slicing.md)):
it does not borrow `text`, so `text` may change or be dropped afterwards and
the slice may be returned. With a step, `text[a:b:step]`, the result is a new
`String` as well.

`text.view(a, b)` ([D-046](../decisions/zero-copy-views.md)) returns the same
runes as a `str` view into `text`, without allocating: the indices are those
of `text[a:b]` (runes, clamped to the text; both are `usize`). A view taken
from a `String` borrows it: the `String` cannot change or be dropped while
the view is used. Compare one character without copying with
`text.view(i, i + 1) == "/"`.

See [primitive APIs](../PRIMITIVE_APIS.md) for the complete string method
reference.
