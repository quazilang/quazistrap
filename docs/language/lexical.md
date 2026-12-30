# Lexical structure

Audience: language users and implementers.

## Source encoding

Quazi source files use the `.qz` extension and are encoded in UTF-8. The
compiler rejects invalid UTF-8 byte sequences during lexing.

## Comments

Line comments begin with `//` and extend to the end of the line. Block
comments are not supported.

```quazi
// This is a line comment.
const x: i32 = 42; // Trailing comment.
```

## Identifiers

Identifiers begin with a letter or underscore, followed by letters, digits, or
underscores. Module and symbol paths use `.`, never `::`.

```quazi
const my_value: i32 = 0;
import std.io.stdout;
```

## Keywords

The following identifiers are reserved keywords:

`as`, `break`, `const`, `continue`, `else`, `enum`, `false`, `fn`, `for`,
`if`, `impl`, `import`, `match`, `platform`, `pub`, `qo`, `ret`, `struct`,
`trait`, `true`, `type`, `union`, `unsafe`, `var`.

The built-in type names `bool`, `str`, `bytes`, `void`, `isize`, `usize`,
`i8`, `i16`, `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `f16`, `f32` and `f64`
are also keywords. `any` is an ordinary identifier.
`self` and `dyn` are ordinary identifiers with a special meaning in receiver
and type positions.

## Literals

### Integer literals

Decimal integer literals consist of one or more decimal digits. Leading zeros
are permitted. Negative integers use the unary `-` operator.

```quazi
const zero: i32 = 0;
const answer: i32 = 42;
const big: u64 = 18446744073709551615;
```

Hexadecimal literals use the `0x` prefix:

```quazi
const mask: u32 = 0xFF;
const flags: u32 = 0x0F;
```

### Floating-point literals

Floating-point literals contain a decimal point, an exponent, or both:

```quazi
const pi: f64 = 3.14159;
const avogadro: f64 = 6.022e23;
const small: f64 = 1.5e-10;
```

### Boolean literals

```quazi
const yes: bool = true;
const no: bool = false;
```

### String literals

Quoted strings use double quotes and decode escape sequences:

```quazi
const greeting: str = "Hello, world!\n";
const path: str = "C:\\data\\file.txt";
```

Every quoted string is a format string ([D-020](../decisions/string-interpolation.md)):
`{expr}` interpolates a value (with an optional `:spec` such as `{x:X}`) and
the literal becomes an owned `String`; `{{` and `}}` write single braces. A
literal without placeholders stays a `str`. Braces inside a placeholder nest,
so a placeholder may hold any expression (`"{if ok { 1 } else { 2 }}"`,
`"{match o { Some(v): v, None: 0 }}"`); its `:spec` is the first `:`
outside nested brackets. A placeholder must be exactly one expression:
`"{x +}"` or `"{x y}"` is an error (S01), also in a format call's template. An unmatched brace, or an empty `{}` outside a
format call's template, is an error. Integer specs are `x`, `X`, `o` and `b`; with
`#` they print the radix prefix (`{n:#x}` is `0xff`). Float specs are `.N`.

```quazi
const name: str = "quazi";
const line = "hello {name}, answer {6 * 7}";   // String
const json: str = "{{\"a\": 1}}";             // {"a": 1}
io.println("x = {}, y = {y}", x);             // format call template
```

In a call of a `...args: Display` function (`println`, `format`, ...) the text
directly before the values is the template (D-050): `{}` and `{:spec}` there
consume the explicit arguments in order
([D-024](../decisions/display-variadics.md)).
Values are evaluated in the order they are written: the template's
`{expr}` placeholders first, then the explicit arguments, and each goes to its
slot: `println("{p(10)} {} {p(20)}", p(1))` runs `p(10)`, `p(20)`, `p(1)`.
An explicit argument that no `{}` takes is still evaluated, and its text is
not printed (as with a template known only at run time). A placeholder shows
what `{}` shows: a number, `bool`, string or `Display` type; an array or a
function value is S06. A type named in a placeholder must be visible in the
module (`"{n as Foo}"` of an unknown `Foo` is S04). A placeholder's text
stays in use until the call returns, so `println("{s} {}", take(s))` moves `s`
while it is borrowed (S10).
A `qo` call is the exception: its explicit arguments are evaluated when the
qoroutine is started and its template is formatted in the qoroutine
([expressions](expressions.md)).
A value shown through its type's `Display.to_string` becomes its text before
the next value runs, so `println("{} {}", v, bump(&v!))` shows `v` as it was
when written.
Inside a closure (and a `qo` call) a placeholder cannot change a captured
variable (`|| "{(s = mk())}"`, `|| "{bump(&x!)}"`, `|| "{v.push(1)}"` are
S07), and neither can a closure written inside a placeholder
(`"{(|| bump(&x!))()}"`): template text is not lowered to the borrow a
closure body gets (D-044), so change the variable outside the template
(a captured parameter: copy it into a local `var` first).
Writing through a captured reference (`|| "{p.f += 1}"` with `p: &S!`)
changes the referent and is allowed.

A spec (`{value:spec}` or `{:spec}`) is one of `x`, `X`, `o`, `b` (hex,
upper-case hex, octal, binary; `#` before it adds the `0x`/`0o`/`0b`
prefix) for integers, or `.N` with `N` from 0 to 9 (fixed notation with `N`
fractional digits) for floats. Any other spec, such as width or alignment
(`{:>5}`), is error S01.

Raw backtick strings preserve contents exactly, with no escape decoding and no
interpolation (braces are literal). They may span multiple lines and must be
terminated:

```quazi
const raw: str = `C:\data\file.txt`;
const multi: str = `line one
line two`;
```

### Byte string literals

`b"..."` decodes byte escapes into an immutable `bytes` value. `br"..."` is
the raw byte-string form that preserves contents exactly:

```quazi
const header: bytes = b"PNG\x0D\x0A";
const raw_bytes: bytes = br"\x00 is text here";
```

## Escape sequences

Quoted strings (not raw strings) decode the following escape sequences:

| Escape | Meaning |
| --- | --- |
| `\0` | Null byte |
| `\a` | Bell (BEL) |
| `\b` | Backspace |
| `\e` | ANSI escape (ESC, 0x1B) |
| `\f` | Form feed |
| `\n` | Line feed |
| `\r` | Carriage return |
| `\t` | Horizontal tab |
| `\v` | Vertical tab |
| `\\` | Backslash |
| `\"` | Double quote |
| `\'` | Single quote |
| `\xNN` | Hexadecimal ASCII byte (two hex digits) |
| `\NNN` | Octal byte (one to three octal digits) |
| `\uNNNN` | C-style Unicode scalar (exactly four hex digits) |
| `\UNNNNNNNN` | C-style Unicode scalar (exactly eight hex digits) |
| `\u{H...}` | Rust-style Unicode scalar (one to six hex digits) |
| `\` + newline | Line continuation (newline is consumed) |

Invalid escape sequences produce a lexer error. Surrogate codepoints and
values above U+10FFFF are rejected in Unicode escapes.

## Separators and punctuation

Statements end with `;`. Braces `{}` delimit blocks. Parentheses `()` group
expressions and parameter lists. Brackets `[]` delimit generic arguments,
array types, and index expressions. Commas `,` separate items in lists.
Colons `:` separate identifiers from types, loop variables from iterables, and
match arms from results. The arrow `:` separates match patterns from bodies.
The double-dot `..` and `..=` form range expressions.

## Operator tokens

Arithmetic: `+`, `-`, `*`, `/`, `%`, `**`.
Assignment: `=`, `+=`, `-=`, `*=`, `/=`, `%=`.
Increment/decrement: `++`, `--`.
Comparison: `==`, `!=`, `<`, `<=`, `>`, `>=`.
Logical: `&&`, `||`, `!`.
Bitwise: `&`, `|`, `^`, `<<`, `>>`.
Reference/dereference: `&` (address-of), `*` (dereference).
Cast: `as`.
Error propagation: `?`.
