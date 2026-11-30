# A quick tour of Quazi

Audience: programmers who know another C-like language and want to see what
Quazi code looks like in ten minutes. Every example is a complete program:
save it as `src/main.qz` in a project made by `qz new tour` and run `qz run`.
The [tutorial](tutorial/README.md) goes slower and deeper; the
[language reference](language/README.md) has every rule.

## 1. Hello

A program starts at `main`, which returns the exit code. `ret` returns a
value; `io.println` prints a line and comes from the standard library.

```quazi
import std.io;

fn main() i32 {
    io.println("Hello, Quazi!");
    ret 0;
}
```

## 2. Values and variables

`const` binds a value once, `var` makes a variable you can change. Types
are inferred unless you write them after `:`. `{...}` inside a string
inserts a value.

```quazi
import std.io;

fn main() i32 {
    const name = "Ada";          // immutable, type inferred (str)
    var count: i32 = 0;          // mutable, explicit type
    count += 3;
    const half = count / 2;      // integer division: 1
    io.println("{name} has {count} items, half is {half}");
    ret 0;
}
```

Prints `Ada has 3 items, half is 1`.

## 3. Functions

Parameters and the result have types; the result type follows the
parameter list, without an arrow.

```quazi
import std.io;

fn square(x: i64) i64 {
    ret x * x;
}

// The last expression of a block is its value.
fn cube(x: i64) i64 { square(x) * x }

fn main() i32 {
    io.println("{square(4)} {cube(3)}");
    ret 0;
}
```

## 4. Loops and conditions

`for i : a..b` counts from `a` up to `b` (`..=` includes `b`). `if` is also
an expression that gives a value.

```quazi
import std.io;

fn main() i32 {
    var total = 0;
    for i : 1..=10 {             // 1, 2, ..., 10
        if i % 2 == 0 { continue; }
        total += i;
    }
    const size = if total > 20 { "big" } else { "small" };
    io.println("{total} is {size}");
    ret 0;
}
```

Prints `25 is big` (1 + 3 + 5 + 7 + 9).

## 5. Structs and methods

Methods live in an `impl` block. The type of `self` says what the method
may do: `&Point` reads, `&Point!` (an exclusive borrow) may change the
point, and plain `Point` takes it over.

```quazi
import std.io;

struct Point { x: i64, y: i64 }

impl Point {
    // `self: &Point` borrows the point; the caller keeps it.
    fn length2(self: &Point) i64 { self.x * self.x + self.y * self.y }

    // `self: &Point!` borrows it exclusively, so the method may change it.
    fn shift(self: &Point!, dx: i64) void { self.x = self.x + dx; }
}

fn main() i32 {
    var p = Point { x: 3, y: 4 };
    io.println("{p.length2()}");
    p.shift(1);
    io.println("{p.x} {p.y}");
    ret 0;
}
```

## 6. Enums and `match`

An enum variant can carry data; `match` takes it apart and must cover every
variant.

```quazi
import std.io;

enum Shape {
    Circle(f64),
    Rect(f64, f64),
}

fn area(shape: Shape) f64 {
    ret match shape {
        Circle(r) => 3.14 * r * r,
        Rect(w, h) => w * h,
    };
}

fn main() i32 {
    io.println("{area(Shape.Rect(2.0, 3.0))} {area(Shape.Circle(1.0))}");
    ret 0;
}
```

## 7. Errors are values

There are no exceptions. A function that can fail returns `Result`, and `?`
passes an error up to the caller.

```quazi
import std.io;

// A failure is a value: `Result[T, E]` is `Ok(value)` or `Err(error)`.
fn parse_port(text: str) Result[u16, ParseError] {
    const port = text.parse_u16()?;      // `?` returns the Err early
    ret Ok(port);
}

fn describe(text: str) str {
    ret match parse_port(text) {
        Ok(_) => "a port",
        Err(_) => "not a port",
    };
}

fn main() i32 {
    const first = describe("8080");
    const second = describe("http");
    io.println("8080 is {first}, http is {second}");
    ret 0;
}
```

## 8. Ownership without a garbage collector

Every owned value (a `String`, an `Array`, a struct holding them) has one
owner and is freed when the owner goes away. Passing it to a function
*moves* it; `&value` lends it instead. The compiler checks this, without
lifetime annotations.

```quazi
import std.io;

fn shout(text: String) String {     // takes ownership of `text`
    ret text + "!";
}

fn count(text: &String) usize {     // only borrows it
    ret text.len();
}

fn main() i32 {
    const greeting = String.from("hi");
    const n = count(&greeting);       // `greeting` is still ours
    const loud = shout(greeting);     // moved: `greeting` is gone now
    io.println("{n} {loud}");
    ret 0;                            // `loud` is freed automatically
}
```

`+` on text makes a new `String`, so nothing leaks.

## 9. Traits, generics and operators

A trait names behaviour; a generic function accepts every type that has it.
Operators are traits as well.

```quazi
import std.io;

trait Describe {
    fn describe(self: &Self) String;
}

struct Cat { name: str }

impl Describe for Cat {
    fn describe(self: &Cat) String { ret "cat " + self.name; }
}

// Works for any `T` that implements `Describe`.
fn introduce[T: Describe](item: &T) void {
    const text = item.describe();
    io.println("this is a {text}");
}

// Operators are traits too: `+` on `Money` calls `add`.
@derive(Copy)
struct Money { cents: i64 }

impl Add[Money] for Money {
    fn add(self: Money, other: Money) Money { ret Money { cents: self.cents + other.cents }; }
}

fn main() i32 {
    const tom = Cat { name: "Tom" };
    introduce(&tom);
    const total = Money { cents: 250 } + Money { cents: 199 };
    io.println("{total.cents}");
    ret 0;
}
```

## 10. Closures

A closure `|x| ...` can use the variables around it and is passed like any
function value.

```quazi
import std.io;

fn apply_twice(f: fn(i32) i32, x: i32) i32 {
    ret f(f(x));
}

fn main() i32 {
    const step = 5;
    const add_step: fn(i32) i32 = |x| x + step;   // captures `step`
    io.println("{apply_twice(add_step, 1)}");
    ret 0;
}
```

## 11. Modules and libraries

Each file is a module: `src/geometry.qz` is imported with `import geometry;`
and its `pub` items are used as `geometry.area(...)`.

A library builds into a **QZI** file: Quazi's portable format. One `.qzi`
holds compiled code plus its typed interface, so it is at once a program
you can run (`qz run app.qzi`), a library other projects depend on without
its source, and the compiler's intermediate form, from which `qz` makes
native code for each target.

```bash
qz new geometry --lib && cd geometry
qz build -o ../geometry.qzi        # the library as one QZI file
cd ../app
qz add ../geometry.qzi             # depend on it; no source needed
qz build -i -o app.qzi             # the application itself as a QZI
qz run app.qzi                     # runs wherever qz runs
```

More in [libraries and QZI](LIBRARIES.md) and [projects](PROJECTS.md).

## Where next

- [Tutorial](tutorial/README.md): the language step by step.
- [Examples](../examples/README.md): small complete programs.
- [Standard library](https://github.com/quazilang/std): files, processes,
  networking, time, JSON and more.
