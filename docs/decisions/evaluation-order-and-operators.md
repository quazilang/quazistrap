# D-049 to D-052: field order, template parameter, mixed widths, assignment

Status: D-049 to D-051 decided by the maintainers on 2026-12-29 (asks.txt
В58-В60). D-052 is a soundness fix of 2026-12-29; the maintainers are asked to
confirm its order (asks.txt В61).

## D-049: struct literal fields run as written (В58Б)

The field values of a struct literal are evaluated left to right in the order
they are written, whatever order the struct declares its fields in. Moves,
borrows, definite initialization, panics and `?` follow the same order:

```quazi
struct Entry { text: String, size: usize }

fn entry(text: String) Entry {
    ret Entry { size: text.len(), text: text };
}
fn main() void { const e = entry(String.from("abc")); }
```

Calls already work this way, named arguments included (В57А). With the
declared order, reordering the fields of a struct silently changed the effects
of every literal of it.

## D-050: the template is the parameter before the tail (В59В)

The format template of a `...args: Display` function is the `str` parameter
directly before the tail. Parameters in front of it are ordinary arguments:

```quazi
import std.io.println;

fn log(level: i32, template: str, ...args: Display) void {
    const text = format(template, ...args);
    println("[{level}] {}", text.as_str());
}
fn main() void { log(2, "x={}, y={}", 7, 8); }
```

A call keeps the template next to the values it shows, and the rule needs no
search for "some earlier `str`". A function whose parameter before the tail is
not a `str` (`fn sum(n: i64, ...xs: Display)`) has no template: it formats
nothing, and a literal passed to it is an ordinary value. A signature like
`fn log(template: str, level: i32, ...args: Display)` still compiles, but
`template` is an ordinary `str` there; move it next to the tail.

## D-051: integer operators give the wider type (В60А)

`+`, `-`, `*`, `/` and `%` of two integers of the same signedness and
different widths have the wider type, like `&`, `|` and `^`. The narrower
operand widens without loss, as in an assignment, so `a + b` and `b + a` have
the same type, value and overflow:

```quazi
fn main() void {
    const small: u8 = 200;
    const big: u32 = 100;
    const left: u32 = small + big;       // 300
    const right: u32 = big + small;      // 300
    const byte: u8 = (big - small as u32 / 4) as u8;
}
```

- The result does not narrow by itself: `const x: u8 = small + big` and
  `small += big` are S01 and need `as u8`.
- Mixed signedness (`i8 + u32`, `i32 + u32`) stays S01.
- A literal takes the type of the other operand.
- In a generic body `x + y` has the type of `x`; a specialization whose `y`
  is wider is S01.

Before this decision the result had the type of the left operand: `a + b`
panicked on a `u8` overflow where `b + a` returned 300.

## D-052: the place of an assignment is found after its value

`target = value` reads the index operands of `target` and the raw pointers it
goes through, then runs `value`, then finds the place and writes it. A compound
assignment also reads the old value before `value` runs. The receiver of a
method that takes `self: &Self!` is found after the arguments in the same way
(`self.items.push(self.next())`):

```quazi
struct Counter { n: i64, seen: [i64; 4] }
impl Counter {
    fn next(self: &Counter!) i64 { self.n += 1; ret self.n; }
    fn step(self: &Counter!, i: usize) void {
        self.seen[i] = self.next();
        self.n = self.next();
    }
}
fn main() void {
    var c = Counter { n: 0, seen: [0, 0, 0, 0] };
    c.step(1);
}
```

The place used to be found first. A value that replaced the owner of the target
(`r.s = "{renew(r)}"` of `r: &W!`) or moved it (`w.q.v = eat(w.q)`) then wrote
into freed storage, and keeping the owner locked instead refused `step` above.

- A value that moves what holds the target is S10. So is one that leaves a
  reference to what the assignment replaces, and one that rebinds the
  reference that the target goes through (`r.n = (r = &b!).n`): the write
  would silently go to `b`. The same holds for an index of the target. A call
  that rebinds it (`h.r.n = swap(&h!, &b!)`) is accepted, and the write goes
  through the new reference.
- An element at a computed index may be any element: `a[i].n = eat(a[0])` is
  S10.
- `text += value` appends in place, to the text that is there after `value`
  ran.
- An index out of bounds panics after the value ran, not before it.
- A target that calls something itself (`w.at(0).n = value`, a user `Index`)
  keeps its written order: the call gives a reference, and what it borrows
  stays borrowed while the value runs. An explicit `&place!` argument or
  receiver and the receiver of a variadic method are found in written order too.
- An operand may not assign a variable that an earlier operand of the same
  expression read, when that variable holds a reference or a view: the loan
  belongs to the variable, and the earlier operand still needs it.
