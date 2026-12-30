# Safety and ownership

Audience: language users and implementers.

## Unsafe system

Quazi separates safe and unsafe code at the function and block level.

### Unsafe functions

A function with raw pointer parameters (`*T`) must be declared `unsafe fn`.
`@syscall` and `@api` functions are implicitly unsafe.

```quazi
unsafe fn read_raw(pointer: *u8) u8 {
    ret *pointer;
}
```

### Unsafe contexts

The following operations require an `unsafe` block or `unsafe fn`:

- Calling an `unsafe fn`.
- Dereferencing a raw pointer (`*T`).
- Calling an `@api` or `@syscall` function.
- Reading or writing a mutable `@api` foreign global.
- Invoking a raw C callback (`@repr(C)` function pointer).

```quazi
unsafe {
    const byte: u8 = *pointer;
    puts(message);
}
```

An `unsafe` block does not make surrounding code unsafe. It grants permission
for specific unsafe operations within its braces.

An `unsafe fn` (including `@api` and `@syscall` functions) cannot be used as
a Quazi `fn` value (S11): a `fn` type carries no `unsafe` marker, so the
value could be called from safe code. Call it inside a closure with an
`unsafe` block instead. An `@export unsafe fn` may still coerce to a
`@repr(C)` callback type, whose invocation is itself unsafe.

Reading a value through a raw pointer by value copies a `Copy` value of a
concrete type (`*p` with `p: *P` for a `@derive(Copy) struct P`). In a
generic body, `*(p as *T)` of a type parameter `T` instead takes the value
out of the storage, like `ptr::read`: the storage no longer owns it, so it
must not be read again or destroyed. This holds even when `T` has a `Copy`
bound; to copy, read through a pointer variable (`const q: *T = ...; *q`).
The runtime's task results and channel slots are read this way exactly once.

### `@intrinsic` functions

The standard library's `@intrinsic` functions are safe wrappers around
compiler-internal operations: their signatures are reviewed, and callers do
not need `unsafe`. Any other `@intrinsic` declaration must be an `unsafe fn`
(S14): its signature is not checked against the operation, so a safe
`@intrinsic("quazi.free") fn ff(s: str) void;` could free a live `String`.

## Ownership model

Quazi uses value semantics with compiler-managed lexical destruction.

### Copy types

Primitive scalars (`bool`, integers, floats, raw pointers, C function
pointers) are implicitly copied on assignment and parameter passing.

### Move types

Owned types — `String`, `Array[T]`, `Box[T]`, OS handles, `fn` values —
transfer ownership on assignment, parameter passing, or return. The previous
binding becomes invalid:

```quazi
var a: String = String.from("hello");
var b: String = a;  // ownership moves to b
// a is no longer valid here
```

A fixed array `[T; N]` of `Copy` elements is `Copy`
([D-045](../decisions/copy-arrays.md)): plain words (numbers, `bool`, `rune`,
`str`, shared references, raw pointers), `@derive(Copy)` structs and enums,
and nested such arrays. Assigning or passing it duplicates the elements
(each aggregate element gets its own copy), and the copies change
independently. A fixed array of owning elements (`[String; 2]`) or of
exclusive references moves.

Use-after-move is a compile-time error. Moves are tracked along every path:
after an `if`, a value moved in any branch that continues is moved; a branch
that returns, `break`s or `continue`s does not affect the code after it.
Assigning a moved variable makes it valid again.

A value declared outside a loop may be moved inside it if the next
iteration does not use it before assigning it again, or the path leaves the
loop:

```quazi
var t = make();
for i < n {
    take(t);          // moved
    t = make();       // valid again before the next iteration
    i += 1;
}
for true {
    take(t);
    break;            // the loop does not repeat; `t` is moved after it
}
```

A move that the next iteration would repeat or read is S10. The loop can end
at its condition after any iteration, so a value moved on a `continue` path or
by the condition itself is moved after the loop unless that path assigned it
again.

`for x : v` moves an owning local `v` into the loop, which owns it until the
loop ends: assigning or otherwise mutating `v` in the body is S10 (the loop would
keep reading storage that was freed). After the loop, `v` may be assigned
again. A fixed array of `Copy` values is iterated as a copy (D-045) and a
reference is only borrowed, so neither restricts the body. A temporary iterable that holds views or references
(`for k : [s.as_str(), "b"]`, `for k : words(s.as_str())`) keeps their owners
borrowed for the whole loop.

Inside generic code a value of a type parameter `T` moves like any owned
value unless `T` is bounded by the compiler-known marker trait `Copy`
(`fn twice[T: Copy](x: T)`; D-025). Integers, floats, `bool`, `str`, shared
references and raw pointers are `Copy`. Returning `self.value` of type `T`
from `self: &S[T]` is rejected; bound `T` with `Copy` or return
`&self.value`.

A struct becomes `Copy` with `@derive(Copy)` (or `impl Copy for S {}`) when
every field is `Copy` and it has no `free` hook; a generic `P[T]` with
`@derive(Copy)` is `Copy` exactly when `T` is. Using a `Copy` struct place
by value gives the receiver its own copy (nested `Copy` structs are copied
too), so the original stays usable and each copy is released on its own.
A `Copy` struct, enum or fixed array copied through a reference
(`const c = *r;`) holds what the referent
holds (the views and references inside it), not a loan of the referent: the
referent may be reassigned while `c` lives once `r` is no longer used.

An enum becomes `Copy` the same way (`@derive(Copy)` on the enum) when every
payload of every variant is `Copy` and it has no `free` hook. Using it by
value copies its current variant and payloads (`Copy` struct and enum
payloads are copied too); `@derive(Copy) enum Bad { A(String) }` is S14.

A field can move out of a local struct (a place-level move), for example
`const name: String = person.name;`, `take(person.badge)`, `ret person.name`
(also from a by-value parameter) or, through nested
structs, `take(order.customer.badge)`. The local then
destroys only its remaining fields; using it whole afterwards, moving the same
field again, reading the moved field, or using a struct that contains it
(`order.customer` after `order.customer.badge` moved) is an error. The move may happen on
only some paths (inside an `if`, `else` or before an early return): after the
branches join, the field counts as moved, and scope cleanup consults a runtime
mask so each remaining field is destroyed exactly once on every path.
Reassigning the whole local destroys its remaining fields first; assigning
the moved field (`order.customer.badge = Badge { ... }`) makes it owned
again. A field moved inside a loop that does not declare the local must be
assigned again before the iteration ends (or the path leaves the loop). The
moved field must not be borrowed: no loan of the whole local or of that
field (or a field inside it) may be live, while a loan of another field
(`const r = &p.b; take(p.a);`) is fine. The local's type must be a struct without its own
`free` hook (generic structs included: each concrete specialization has its
own cleanup plan). The one exception is the by-value `self` of the type's own
method: it may move fields out even when the type has a `free` hook, and the
hook then does not run for it; the remaining fields are destroyed one by one
(D-028).

An element of a local fixed array (or a by-value array parameter) moves out
the same way when its index is an integer literal (D-048):

```quazi
fn first(names: [String; 2]) String {
    const a = names[0];   // element 0 moves out; names[1] is destroyed at the end
    ret a;
}
```

The array then destroys only its live elements (a runtime mask, so moves on
some paths are exact). Reading or moving the moved element, using the whole
array, or indexing it with a runtime index (`names[i]`, which might name the
moved element) is S10 until the element is assigned again
(`names[0] = ...`). As for fields, the element must not be borrowed, a move
inside a loop must be undone before the iteration ends, and an array behind
a reference (`r[0]` with `r: &[T; N]`) or with more than 61 elements keeps
the rule that an element cannot move out.

### Borrowed method receivers

An explicit reference receiver borrows the owner. A bare move-only `self: T`
receiver consumes it at a resolved direct inherent call:

```quazi
const length: usize = text.len();  // `len` declares a shared receiver
```

An implementation may declare a read-only receiver explicitly as
`self: &T`. Such a method is permitted through a shared reference and while
other shared loans of the same value are live. The compiler rejects writes
through that receiver. The receiver pointee must match the enclosing `impl`
target. An explicit `self: &T!` receiver may write through its receiver and
exclusively borrows the owner for the call. A bare move-only receiver transfers
its cleanup responsibility to the callee. A field of a struct local may move
out (see Move types). The element selected from a fixed array returned by a
call (`take(make_tokens()[i])`) may move out: the array is a temporary and the
other elements are destroyed at the indexing. Any other move-only indexed
element, or a value reached through a safe dereference, cannot be moved in a
consuming position. Scalar
projections and whole-owner moves remain valid. Whole-program and cross-call
effects remain D-014 work.
A consuming `free(self: T)` hook may consume projections rooted in that
receiver while performing its own cleanup, because the complete receiver was
already transferred to the hook. After the hook returns, the compiler
destroys every owned field the hook did not move out (reverse declaration
order), then releases the struct (D-028).

## Scope cleanup (RAII)

Owned locals are destroyed in reverse lexical order when they go out of scope.
This applies on:

- Normal fallthrough at the end of a block.
- Early return via `ret`.
- `break` and `continue`, for the body scopes they exit.

A loop initializer and any compiler-owned iterable have a scope lasting until
loop exit. `continue` keeps those owners alive; `break` or condition exhaustion
destroys them before the next statement. Body locals are destroyed before a
C-style update runs. Supported locals carry runtime cleanup flags: skipped
initialization leaves cleanup disabled, successful assignment enables it, and
movement or destruction disables it on the executed path. A `match` result
transfers only its selected owner. An enum owns its active payload: dropping
the enum destroys the payload, and a by-value `match` moves payloads into the
arm's bindings (see [match expressions](expressions.md#match-expressions)).
Structs destroy owned enum fields the same way. These flags protect cleanup. Source checks
separately require local reads initialized on every normal path; they do not
establish partial-place initialization or interprocedural effects. Complete
recursive destruction remains open in [D-014](../decisions/whole-program-ownership.md).

`String.clear()` takes an exclusive receiver and releases an owned allocation
while retaining an empty, reusable `String`. A direct `String.free()` call
consumes the named owner and suppresses its later automatic cleanup; do not use
that owner again. Any borrowed string view or raw pointer obtained before
either operation is invalid afterward.

Assignment to a previously initialized owned variable destroys the old value
before storing the new one. Returning an owned value transfers it to the
caller, skipping destruction.

```quazi
fn example() void {
    var s: String = String.from("hello");
    var t: String = String.from("world");
    // t is destroyed first, then s, at scope exit
}
```

### `free()` methods

`free(self: T)` is a consuming destructor on resource-owning types. It runs
for every value of the type, so a generic type declares it for all its
instances (`impl W[T]`); one in an impl for some type arguments (`impl
W[String]`) is S14. Normal application code should rely on scope cleanup. Inside a `free` hook the
whole `self` cannot move on (passed by value, bound to another variable or
captured by a closure): its new owner would destroy it and run the hook
again. The hook may still move fields out of `self` (D-028), and may hand
`self` to a consuming method of its own type (`self.close()`), which knows
the hook's protocol (for example, it marks the value released so the hook
returns early when it runs for `close`'s receiver). The compiler cannot
prove that such a protocol ends: a consuming method that lets its receiver
drop whole, or wraps it into another value, runs the hook again, and a hook
that never stops recursing ends the program with the runtime's stack
overflow report like any unbounded recursion. Assigning a field of `self`
in the hook destroys the field's old value first. Types that support reusable
in-place release expose a distinct exclusive operation such as `clear()` or
`close()`; its exact postcondition belongs to that type's API. Foreign pointers
and borrowed `CStr` never gain ownership automatically.

## Safe references

`&T` is a shared safe reference with conservative restrictions:

- `&value` accepts a local variable or parameter, or a field reached from one
  (`&point.y`); a field borrow borrows only that field of the root
  (field-level loans, below).
- A value never converts into a reference. Pointee types are invariant:
  `&i32` is not `&u64`.
- A `var` reference binding (`&T` or `&T!`) may be rebound: `a = &x;`
  replaces what `a` borrows. The old referent is free again unless another
  holder keeps it (after an `if`/`else`, once every branch that continues
  has rebound `a`); the new one stays borrowed while `a` is used, also when
  the assignment happens inside a branch or a loop (a loop iteration that
  writes the new referent while `a` still points to it is S10), and it must
  outlive `a`. The new value has the shape of a reference initializer (a
  local, a parameter, a field of one, an existing reference or a
  reference-returning call on them). Rebinding a `&T!` gives up the old
  capability. A rebinding on a `break` path holds after the loop, and a
  reference parameter rebound to a local cannot be returned
  (`p = &local; ret p;` is S10). A reference binding may also be captured by a closure, stored
  in a struct field, enum payload or holder such as `Option[&T]` (described
  below).
  A function may return `&T` only when it derives from a parameter: a
  reference parameter, a field of one, a reference stored in a parameter's
  field (`ret self.r`), a payload bound from a parameter
  (`ret match e { Has(r): r, No: d }`), or a local reference binding whose
  referents are such (`var r: &i32 = a; if c { r = b; } ret r;`; the caller
  keeps borrowed the arguments it may hold); see
  [types and memory](../TYPES_AND_MEMORY.md). A local may likewise be bound
  to a reference read from a holder's field (`const p: &i32 = h.r`) or
  produced by an `if`/`match` whose arms yield such references; the
  referents stay borrowed while it is used.
- The referenced owner cannot be mutated or moved while the borrow exists.
  A read-only method declared with `self: &T` is permitted.
- Address-of operands (S14 otherwise, each message names the alternative):
  - an element of a fixed array is a place: `&a[i]`, `&grid[1][0]`, also
    through `&[T; N]` (see [types](types.md));
  - an `Array` element is not addressable with `&a[i]` (its `[]` returns a
    value): borrow it with `a.get_ref(i)`;
  - a dereference `&*p` is rejected: use the reference `p` itself;
  - a call result or other temporary (`&f()`, `&(x + 1)`) is rejected: bind
    it to a local first. These rules are permanent (C4, 2026-12-13).
- Dereferencing a shared reference works for scalar pointees. Aggregate
  pointees require immutable receiver semantics.
- `str`/`&str` are the representation-identical string-view exception.
- `Array.get_ref(i)` returns a bounds-checked `&T` to an element (D-015) and
  `AsRef[T]` lends `&T` from a type (`fn show[S: AsRef[String]](value: &S)`,
  D-025); both keep their owner borrowed while the reference is used.
  Generic trait bounds such as `S: AsRef[Array[T]]` are matched against
  implementations with their type parameters substituted.

`&T!` is an exclusive safe reference. It may target a mutable local variable
or parameter, or a field of one, through `&value!`, and assignment through
`*reference` is allowed.
The conservative local checker rejects owner reads, moves, mutation, and any
overlapping shared or exclusive borrow while the loan is live.
An exclusive borrow taken by a call (an `&x!` argument or a `self: &T!`
receiver) is two-phase: it is reserved while the other arguments are
evaluated and starts when the call begins. The other arguments may therefore
read the owner (`a.push(a.len())`, `add(&x!, x)` with a scalar `x`), but a
loan one of them passes into the call conflicts: `s.push_str(s.as_str())`,
`two(&x!, &x)` and moving the owner (`give(&s!, s)`) are S10. A receiver that
is a part of a variable is found after the arguments ran, as the target of an
assignment is (D-052): `self.tokens.push(self.next())` and
`self.items.push(self.items.remove(0))` are accepted, and `o.i.w.set(o.rep())`
writes into what `rep` left in `o`. An argument may not rebind a reference that
the receiver goes through. The address in an explicit `&place!` argument or
receiver (`(&w.q!).put(n)`), and a
receiver found by a call (`w.at(0).set(n)`), is taken before the later
arguments run, so none of these may write to what holds the place:
`two(&o.w!, o.rep())` is S10 when `rep` takes `o` exclusively; bind the
argument first (`const n = o.rep(); two(&o.w!, n);`).
The operands of a string interpolation, a struct literal and a fixed-array
literal are evaluated before the value is built, like call arguments: what an
operand reads or views stays borrowed while the later operands run, so
`"{s.as_str()}{s.clear()}"`, `"{s}{take(s)}"`,
`W { a: s.as_str(), n: take(s) }` and `[s.as_str(), f(&s!)]` are S10.
A variable that an earlier operand read keeps what it borrows, too: a later
operand cannot assign it another reference, view or holder of one.
`show(r, (r = &b).n + eat(a))` of `r = &a` is S10, since `show` still uses `a`;
assign `r` in a statement of its own.
A `for` loop borrows what its header reads until it ends. In
`for x : [r, r] { r = &b; .. }` the loop still walks the old referent of `r`,
which the body cannot change, and a variable of the header
(`for var q = r; ..; q = q.next()`) keeps what it refers to borrowed like any
other. The value of an assignment is the assigned variable: a view of
`(t = make())` borrows `t`.
For a temporary `&value` or `&value!` argument, the checker ends the loan
after the call when the callee's effects are fully described
([D-031](../decisions/effect-driven-loans.md)): a Quazi function, a
statically dispatched method or a module-path call whose body (transitively)
reaches no function value, foreign, intrinsic or dynamically dispatched
call, or a QZI dependency function whose ownership certificate is complete
and returns none of its arguments. Safe references cannot escape such a
callee except through its result, which keeps the loan as usual. A QZI
artifact without a certificate keeps the loan, and the error asks to rebuild
that dependency. A view stored by a callee through one of its exclusive
reference parameters keeps the corresponding argument's owner borrowed
while the target lives; storing a view of a local through a parameter this
way is rejected, as is doing it in place. A generic function whose every
parameter is a `&T!` or `&T` of a type parameter without bounds (`Copy`
aside) can only move or copy whole `T` values between them: after
`swap(&a!, &b!)` each target depends on what the other one held, not on the
other variable itself.
A field path of a local that yields an owned value or a `Copy` aggregate
(`ret w.part`, `const p = w.part;`) takes the part with its storage: the
result depends on what the local held, not on the local.
A loan ends after the last statement of its block that mentions a binding
holding a reference or view derived from it (a statement mentioning a holder
or the root makes its other non-scalar locals holders too), so
`const r = &p.y; use(r); p.y = 2;` is accepted. Inside a statement, a loan
whose holders are all references declared in the block ends after their last
use when the operands run in a known order (both operands of an arithmetic
or comparison operator, the left operand of `&&`/`||`, the positional
arguments of a call): with `const r: &P! = p;`, `take(r) + take(p)` is
accepted, while `take(p) + r.v`, `both(p, take(r))` and `both(r, take(p))`
are not (`r` is used, or passed, while `p` is). An earlier operand counts as
finished only when it is a scalar computed from variables, fields, literals,
operators and direct calls that take at most one non-scalar argument; any
other value keeps its holders live until its parent runs. Loans are per field of a
local (D-037 item 2): while `const r = &p.a` is live, `p.b = 5` is accepted
and `p.a = 5` or `p = ...` is not; `&p.a!` still allows reading and
borrowing `p.b`. A reference to a field stored in an aggregate
(`H { r: &p.a }`, `items.push(&p.a)`) also borrows only that field, and
loans of several fields of one local stay independent (`&p.a` and `&p.b`
leave `p.c` free). A loan created
next to a call through a function value whose targets are not known (a
closure in the target set, a QZI dependency) stays until the end of its
scope, and a loan that a loop body leaves to an outer view or holder is
checked against the next iteration as well.

A struct, enum or generic value may hold `str` views
([D-037](../decisions/d014-completion.md) stage 1): the owners of those views
stay borrowed while the value is used, and the value cannot be returned or
stored where it would outlive them. Its regions are inferred; there is no
lifetime syntax. A type with a user `free` hook cannot hold a local's view.

Shared references (`&T`) may be fields and enum payloads as well (stage 2a):

```quazi
struct Cursor { text: &String, at: usize }
const owner = String.from("abc");
const c = Cursor { text: &owner, at: 0 };   // `owner` stays shared-borrowed
```

The referent stays shared-borrowed while the value is used: mutating, moving
or dropping it is an S10 error, as is returning the value past the referent,
keeping it in an outer scope, or storing a local's reference through a
parameter (`out.r = &x`, `out.r = r`, `out.r = t.r`). A reference read back
out of a field (`t.r`) borrows what `t` borrows. A value cannot hold a view
of or reference to itself (`s.r = &s.a` and `s.items.push(&s.a)` are S10
errors), nor a view of a temporary owner (`a.push(make().as_str())`); nor can
a `for` loop iterate over such views (`for k : [make().as_str()]`), because
the temporaries of its iterable end before the first iteration. A
callee that stores a reference parameter into a field (`out.r = p`) makes its
callers keep the argument borrowed. Replacing a field (`c.text = &other`)
borrows the new referent and releases the old one, unless another field of
the value, or a copy taken from it, still holds it.

Exclusive references (`&T!`) may be fields and payloads too (stage 2b):

```quazi
struct Cursor { buf: &String!, n: i32 }
var text = String.from("a");
var c = Cursor { buf: &text!, n: 0 };   // `text` is exclusively borrowed
c.buf.push_str("b");                    // writes go through the holder
```

While the holder is used, its referent cannot be read, written, borrowed
again or moved by any other path. Storing a `&T!` variable or field in a
holder (`W { r: p }`, `v.r = w.r`, `E.Has(p)`) reborrows it: the source stays
exclusively borrowed while the holder lives. Binding one to a local
(`const q = p;`, `const p = self.pmm;`) reborrows it the same way: `p` (and
the value holding the field) cannot be used or borrowed while `q` is still
used, and is usable again after `q`'s last use. A holder of an exclusive
reference is never `Copy`, and a call cannot pass an exclusive reference
together with another use of its root (`both(w.r, &w)`). A view stored
through a call result that took the capability out of a holder
(`o.unwrap().push(v)` with `o: Option[&Array[str]!]`) lands in the
capability's owner, as through `const r = o.unwrap(); r.push(v)`. A callee
may also store what a holder holds through a reference that the same holder
holds:

```quazi
struct Job { out: &str!, text: str }
fn run(j: Job) void { *j.out = j.text; }
```

After `run(Job { out: &line!, text: owner.as_str() })` the variable `line`
keeps `owner` borrowed as long as `line` is used. The same holds for a call
that the source does not write out: the `to_string` of a value shown in a text
(`"{job}"`) and a user `index` (`job[0]`). `&line!` refers to the text
variable itself, not to the text, so it cannot outlive `line`. Inside a
loop, a holder that the body mentions again keeps its referent borrowed for
the whole iteration.

References may also sit inside other types (D-037 item 2):
`Option[&T]`, `Array[&T]`, generic arguments such as `Holder[&i32]`, and
fields of those types. Such a value is checked like a struct with a
reference field: `items.push(&x)` keeps `x` borrowed while `items` is used,
and an `Option[&T]` assigned in an inner scope cannot outlive its referent.
References to references (`&&T`, `Option[&&T]`, `&Option[&T]`, fields
of type `&&T`) are tracked the same way: `**rr` keeps the innermost
referent borrowed, and `ret *rr` of a parameter `rr: &&T` is a returned
reference. `&r` of a reference variable `r` points at `r` itself: a
`&&T` value made from it (`o = Some(&r)`, `w.rr = &r`, `a.push(&r)`) keeps
both `r` and its referent borrowed and cannot outlive `r`'s scope, and a
function cannot return `&p` of its own parameter `p`. A value whose type
cannot hold a reference to a reference (`*rr`, `R { r: *pp }`, a `&T`
result) keeps only what `r` refers to. Fixed arrays (`[&x, &y]`, `[o.as_str(), "c"]`) and variadic slices
(`...xs: &i32`) of references and views are holders too; `ret xs[0]` from a
parameter is a returned reference like `ret self.r`. A view or reference
read out of a container (`a[0]`, `for x : a`, `for x : &a`) and a slice copy
`a[i:j]` (D-043) hold what the elements hold, not a loan of the container;
the container may grow or be dropped while they live. A `[T]` parameter
does not own its elements (`fn first(xs: [String]) str { ret xs[0].as_str(); }`
returns a view into the caller's array), but a variadic parameter of owned
values does (`...xs: String`): a view of one cannot be returned. Function values may
take and return borrows (`const f: fn(&i32) &i32 = id; const p = f(&x);`):
the result borrows what any possible target's result borrows, or every
borrowed argument when the targets are not known. Values returned by QZI
dependencies are checked through their verified ownership certificates; a
value holding borrows returned by an artifact without one is rejected with
a rebuild hint.

Calls through `fn` values and `dyn` trait objects are checked with the
borrow effects of every function or implementation they can reach (when
that set is known): a result keeps what any target's result borrows, and
what a target stores through a reference parameter keeps its owner
borrowed. A `dyn` call in a program that links other libraries, and a
call on a trait-bounded generic receiver, may reach any implementation of
the trait: a `self: &Self!` method writes the receiver's referent, and
what any visible implementation stores through a parameter keeps its owner
borrowed. When that is not known (no visible implementation, one without
a store summary, or a generic one whose argument types mention its type
parameters), every argument may be stored through the receiver and
through each `&T!` parameter. A trait object can hold views and references like a struct, and
a value pointing into it keeps it borrowed. A closure that captures
references or views holds them like a struct field.

A reference result keeps borrowed only the arguments it may hold: with
`fn first(a: &i32, b: &i32) &i32 { ret a; }`, `const r = first(&a, &b);`
keeps `a` borrowed while `r` is used, and `b` is free again after the call.
This holds for direct calls, methods, QZI callees with certificates and
calls through `fn` values whose targets are known; anything a callee stores
through a reference parameter keeps its owner borrowed as before. An
argument built in place may carry the references too:
`const y = take(R { r: &x });`, `first([&a, &b])` and `get(Some(&x))` keep
`x` (and `a`, `b`) borrowed while the result is used.

Borrowed values never reach another thread. A function or method that
passes a parameter able to hold borrows (a reference, a view, a closure, a
holder) to `thread.spawn` or another `Transfer` boundary makes its callers
pass only values without borrows there. Such a function cannot be used as
a `fn` value, and a trait method implementation cannot do it at all: calls
through `fn` values and trait objects are not checked per call.

What cannot be proven safe is rejected; there is no lifetime syntax
([D-014](../decisions/whole-program-ownership.md), completed by
[D-037](../decisions/d014-completion.md)). See
[reference migration](../migrations/references.md).

## Borrowed fields in aggregate results

A source helper returning a struct, enum, or array that retains a borrowed
string view also retains its caller's owner root. For example, after
`const view = wrap(owner.as_str())`, releasing or moving `owner` is rejected
while `view` is still used. Returning such a result from a local
owner, or assigning it beyond that owner's scope, is also rejected. A source
helper that copies its input into a fresh owned allocation does not retain the
input loan. Static-only results and synchronous observation remain supported.

The compiler composes parameter dependencies through source helpers, QZI
callees (verified certificates) and calls with known targets; loans end
after their last use and are tracked per field. See [source result
retention](../internals/source-result-retention.md) and
[QZI certificates](../internals/ownership-certificates.md).

## Raw pointers

`*T` is a raw native pointer. Properties:

- May be null, dangling, misaligned, or point to invalid storage.
- Integer `0` is the null-pointer constant for any `*T`.
- `*T!` converts implicitly to `*T` and `*U`; a read-only `*T` becomes
  writable only with an explicit `as *T!` (see [types](types.md)).
- Dereferencing requires an `unsafe` context.
- A `&local` may be stored or passed as an exact raw pointer, but
  dereferencing that pointer still requires unsafe context.
- Raw pointers never convert back into safe references.

## Function value ownership

`fn` values own a heap-allocated closure environment:

- Assigning, passing, or returning a `fn` value moves ownership.
- Calling a `fn` value only borrows the environment (repeatable).
- Replacing a binding destroys its previous environment.
- The last owner is destroyed at scope exit.

Current restrictions:

- Function values may be struct fields, enum payloads, generic type
  arguments, `Array` elements, fixed-array elements and variadic slices (see
  [closures](expressions.md#closures)); not C function pointer types or C
  flexible array members.
- Closures capture plain scalars by copy and owned values by move; the
  environment destroys its owned captures. Shared references, `str` views
  and slices (including variadic parameters) are captured by copy, and the
  closure then holds their borrows (D-038 item 1): while it may still be
  called, the owners cannot be mutated or moved; it cannot outlive them,
  be returned past them, or cross a thread boundary (`thread.spawn`, or a
  function that passes its parameter there, also through a QZI library).
  A closure returned from a function that captured a reference parameter
  borrows the caller's argument. Aggregates holding borrows, fixed arrays
  and other `fn` values are captured like any owned value (D-038 item 8).
- A closure may capture an exclusive reference (`const p = &x!; || *p = *p +
  1`, `|v| p.push(v)`): it holds the exclusive loan, so `x` cannot be used
  until the closure's last use, and each call writes through `p`. Such a
  closure cannot lend: its result cannot hold borrows (`fn() &i32` is S10),
  and none of its parameters or captures may be a place that can store a
  borrow (`&Array[&i32]!`); otherwise a view kept from one call could
  dangle after the next call grows or replaces the referent. Rebinding a
  captured variable (`p = &y!`) and other mutable captures are rejected.
- Exclusive arguments of a call through a `fn` value are borrowed for that
  call only (`f(&s!); io.println("{s}");`): a closure can keep an argument
  only in its result or in another argument, which keep the loan.
- A closure may take and return references and views (`fn(&i32) &i32 =
  |a| a`, `fn(str, str) str`, `fn(&T!) i32`; plan item 48). Its result may
  borrow only what outlives the call: its reference and view parameters,
  what its captured references and views borrow, and the enclosing
  function's reference parameters. It may not point into the closure's
  own environment (`|| &k` with a copied `k`, `|| o.as_str()` with a moved
  `String`), into its by-value parameters (`|n| &n`) or at the slot of a
  reference parameter (`|r| &r` typed `fn(&T) &&T`); capture a view
  instead (`const v = o.as_str(); || v`). The same holds for what the
  body stores through a parameter (`|a, t| a.push(t.as_str())` with a
  by-value `t`, `|a| a.push(s.as_str())` with a moved `s`, `|a| a.push(&k)`
  are S10), while a captured view or reference may be stored there
  (`const v = s.as_str(); |a| a.push(v)`: callers keep `s` borrowed). A closure's parameter able to hold borrows may not cross a
  thread in its body (`|x| qo work(x.len())`, `|c, f| c.send(f)`,
  `|f| thread.spawn(f)`, `|p| start(p)` with a sending `start`): calls
  through `fn` values cannot check their arguments for it. A call through a `fn` value then
  borrows what its arguments and the value itself borrow, so
  `fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }` returns a
  reference that keeps `x` and `f`'s captured borrows borrowed in the
  caller. A function may return such a `fn` type
  (`fn pick() fn(&i32, &i32) &i32`).
- A `fn` owner may be moved on only one path (a branch, a loop iteration
  that breaks, a short-circuit operand or a match arm); it is destroyed at
  scope exit only where it was not moved. `match` and `if` may yield `fn`
  values (`const f: fn() i32 = if c { || 1 } else { g };`).
- A reference, slice or raw pointer to a closure only borrows it
  (`struct H { f: &fn() i32 }`, called as `(*h.f)()`); copying the closure
  out of the reference (`const g = *r;`) is S10.
- Function-valued assignments are not themselves transferable.

`@repr(C)` function-pointer aliases are non-owning raw code pointers and do
not follow these ownership rules.

## Error handling model

Quazi uses `Result[T, E]` for expected failures and `panic` for unrecoverable
bugs. Panics terminate the process; there is no unwinding or recovery.

- `expression?` unwraps `Ok`/`Some`; propagates `Err`/`None` by early return.
- Fallible public APIs return typed error enums (`FsError`, `NetError`,
  `ParseError`, `ReadError`).
- `panic(message)` terminates the process. See [panic handling](panic.md) for
  custom handlers.
