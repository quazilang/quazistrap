#!/usr/bin/env python3
"""Check that an integer never lands in a type that cannot hold it (types.md,
"Conversions"). Every pair of integer types goes through each place where
values meet a type or each other: branches, elements, whole arrays, enum
payloads, range bounds. Literals at the edges of each type stand in slots and
beside operators. Only a widening pair and a fitting literal are accepted.
Shifted literals, mixed widths, aliases and generic bodies are compared with
exact arithmetic."""

import argparse
import re
import subprocess
import tempfile
from pathlib import Path

RANGES = {}
for BITS in (8, 16, 32, 64):
    RANGES[f"i{BITS}"] = (-(1 << BITS - 1), (1 << BITS - 1) - 1)
    RANGES[f"u{BITS}"] = (0, (1 << BITS) - 1)
RANGES["isize"], RANGES["usize"] = RANGES["i64"], RANGES["u64"]

HELPERS = "import std.io.println;\n" + "".join(
    f"fn v{ty}(x: {ty}) {ty} {{ ret x; }}\nfn a{ty}(x: {ty}) [{ty}; 2] {{ ret [x, x]; }}\n" for ty in RANGES
) + "fn half[T](x: T) T { ret 300 / x; }\nfn more[T](x: T) T { ret x + 300; }\n"


def widens(source, target):
    return RANGES[target][0] <= RANGES[source][0] and RANGES[source][1] <= RANGES[target][1]


def fits(value, ty):
    return RANGES[ty][0] <= value <= RANGES[ty][1]


def pairs():
    """Lines of a function body and whether each is accepted."""
    for source in RANGES:
        for target in RANGES:
            converts, joins = widens(source, target), widens(source, target) or widens(target, source)
            joined = target if converts else source
            value, other = f"v{source}(1)", f"v{target}(2)"
            yield f"const x: {target} = if c {{ {value} }} else {{ 1 }};", converts
            yield f"const x: {target} = if c {{ 1 }} else {{ {value} }};", converts
            yield f"const x: [{target}; 2] = [1, {value}];", converts
            yield f"const x: [{target}; 2] = a{source}(1);", converts
            yield f"const x: [{target}; 2] = if c {{ [1, {value}] }} else {{ [1, 2] }};", converts
            yield f"const x: Option[{target}] = Some(if c {{ {value} }} else {{ 1 }});", converts
            yield f"const x = if c {{ {value} }} else {{ {other} }};", joins
            yield f"const x = [{value}, {other}];", joins
            yield f"for var i: {value}..{other} {{ take(i as i64); }}", joins
            if joins:
                yield f"const x = if c {{ {value} }} else {{ {other} }}; const y: {joined} = x;", True
                yield f"const x = [{value}, {other}]; const y: {joined} = x[0];", True
                yield f"for var i: {value}..{other} {{ const y: {joined} = i; }}", True


def literals():
    for ty, (low, high) in RANGES.items():
        for value in sorted({low - 1, low, -1, 0, 1, high, high + 1, 300}):
            if not RANGES["i64"][0] <= value <= RANGES["u64"][1]:
                continue
            accepted = fits(value, ty)
            written = f"({value})" if value < 0 else str(value)
            yield f"const x: {ty} = {written};", accepted
            yield f"const x: {ty} = if c {{ {written} }} else {{ v{ty}(1) }};", accepted
            yield f"const x = [v{ty}(1), {written}];", accepted
            yield f"for var i: v{ty}(1)..{written} {{ take(i as i64); }}", accepted
            for operator in ("+", "-", "*", "/", "%", "&", "|", "^", "<", "<=", ">", ">=", "==", "!="):
                if value == 0 and operator in "/%":
                    continue
                yield f"const x = v{ty}(1) {operator} {written};", accepted
                yield f"const x = {written} {operator} v{ty}(1);", accepted
                yield f"const n = v{ty}(1); const r = &n; const x = {written} {operator} r;", accepted
            for operator in ("+=", "-=", "*=", "/=", "%="):
                if value != 0:
                    yield f"var x = v{ty}(1); x {operator} {written};", accepted


REJECTED = [
    "const x = 5000000000; const y: i32 = x;",
    "const x = 1 << 40; const y: i32 = x;",
    "const n = vu64(5); const r = &n; const x: i32 = 1 + r;",
    "var x = vu64(0); x += vi64(-1);",
    "var x = vu8(1); x -= vi8(1);",
    "println(\"{}\", half[u8](vu8(1)));",
    "println(\"{}\", more[u8](vu8(1)));",
    "println(\"{}\", vu8(1).max(2));",
]

ACCEPTED = [
    "const x = 5000000000; const y: i64 = x;",
    "const x = -2147483648; const y: i32 = x;",
    "const x = 18446744073709551615; const y: u64 = x;",
    "const n = vu8(4); const r = &n; const x: u8 = 1 + r;",
    "var x = vu8(1); x += 3; x *= 2; x -= 1;",
    "println(\"{} {}\", half[u16](vu16(2)), more[i64](vi64(1)));",
]

PANICS = {
    "vu8(255) + vu64(18446744073709551615)": "attempt to add with overflow",
    "vi32(4) * vi64(4611686018427387904)": "attempt to multiply with overflow",
    "vu8(1) - vu64(18446744073709551615)": "attempt to subtract with overflow",
}


# Whole programs: a literal, `1 << n` or a choice of them takes the type of
# the value beside it, and a range counts in the type of its bounds.
PROGRAMS = {
    "shifted_literal_beside_i64": ("""import std.io;
fn g[T](a: T, b: T) T { ret b; }
struct P[T] { a: T, b: T }
fn opt(n: i32) Option[i64] { ret Some(1 << n); }
fn f(x: i64, n: i32, c: bool) void {
    io.println("{x + (1 << n)} {x - (1 << n)} {x | (1 << n)} {(1 << n) + x}");
    io.println("{x & ((1 << n) - 1)} {x < (1 << n)} {(x & (1 << n)) != 0} {(1 << n) > x}");
    var m = x; m += 1 << n; m -= 1; io.println("{m}");
    const a = [x, 1 << n]; io.println("{a[1]}");
    const b = [1 << n, x]; io.println("{b[0]}");
    const d = if c { 1 << n } else { x }; io.println("{d}");
    const e = if c { x } else { 1 << n }; io.println("{e}");
    const h = g(x, 1 << n); io.println("{h}");
    const p = P { a: x, b: 1 << n }; io.println("{p.b}");
    const o = opt(n); io.println("{o.unwrap_or(0)}");
    const q: [i64; 2] = [1 << n, 2]; io.println("{q[0]}");
    const r: Option[i64] = Some(1 << n); io.println("{r.unwrap_or(0)}");
    const u = x + (if c { 1 << n } else { 3 }); io.println("{u}");
    const v = x | ((1 << n) | (1 << (n + 1))); io.println("{v}");
    const w = x + -(1 << n); io.println("{w}");
    const y = x + ((1 << n) >> 3); io.println("{y}");
}
fn main() void { f(5, 40, true); }
""", '1099511627781 -1099511627771 1099511627781 1099511627781\n5 true false true\n1099511627780\n1099511627776\n1099511627776\n1099511627776\n5\n1099511627776\n1099511627776\n1099511627776\n1099511627776\n1099511627776\n1099511627781\n3298534883333\n-1099511627771\n137438953477\n', 0),
    "shifted_literal_beside_u64": ("""import std.io;
fn f(x: u64, n: i32, c: bool) void {
    io.println("{x + (1 << n)} {x | (1 << n)} {(1 << n) + x}");
    io.println("{x & ((1 << n) - 1)} {x < (1 << n)} {(x & (1 << n)) != 0} {(1 << n) > x}");
    var m = x; m += 1 << n; m -= 1 << (n - 1); io.println("{m}");
    const a = [x, 1 << n]; io.println("{a[1]}");
    const d = if c { 1 << n } else { x }; io.println("{d}");
    const v = x | ((1 << n) | (1 << (n - 1))); io.println("{v}");
    const y = x + ((1 << n) >> 3); io.println("{y}");
}
fn main() void { f(5, 63, true); }
""", '9223372036854775813 9223372036854775813 9223372036854775813\n5 true false true\n4611686018427387909\n9223372036854775808\n9223372036854775808\n13835058055282163717\n1152921504606846981\n', 0),
    "shifted_literal_of_constants": ("""import std.io;
fn main() void {
    const x: i64 = 5; const n = 40;
    io.println("{x + (1 << n)} {(1 << n) + x} {x | (1 << n)}");
    const u: u64 = 7; const k = 63;
    io.println("{u + (1 << k)} {(1 << k) > u}");
    var arr = [x, 1 << n]; io.println("{arr[1]}");
}
""", '1099511627781 1099511627781 1099511627781\n9223372036854775815 true\n1099511627776\n', 0),
    "chosen_literals_and_generic_shifts": ("""import std.io;
fn low(x: u8, c: bool) u8 { ret (if c { 100 } else { 50 }) + x; }
fn part(total: u64, small: bool) u64 { ret (if small { 10 } else { 1000 }) / total; }
fn under(x: u64, c: bool) bool { ret (if c { 5 } else { 3 }) < x; }
fn mask(x: u64, k: i32) u64 { ret x & (match k { 0: 255, 1: 65535, _: 18446744073709551615 }); }
fn pick[T](x: T, c: bool) T { ret (if c { 100 } else { 50 }) + x; }
fn set[T](x: T, n: i32) T { ret x | (1 << n); }
fn main() void {
    io.println("{low(100, true)} {part(18446744073709551615, true)} {under(18446744073709551615, true)}");
    io.println("{mask(18446744073709551615, 0)} {mask(18446744073709551615, 2)}");
    const b: u8 = 1; const w: i64 = 1; const u: u64 = 1;
    io.println("{pick(b, false)} {pick(u, true)} {set(w, 40)} {set(u, 63)} {set(b, 7)}");
    var n = 40; const m = ((1 << n) - 1) as u64; io.println("{m}");
}
""", '200 0 true\n255 18446744073709551615\n51 101 1099511627777 9223372036854775809 129\n1099511627775\n', 0),
    "range_above_signed_maximum": ("""import std.io;
fn count(start: usize, end: usize) i64 { var n: i64 = 0; for i: start..=end { n += 1; if n == 3 { break; } } ret n; }
fn main() void {
    var k = 33; var t: i64 = 0; const top: i64 = 8589934594;
    for i: (1 << k)..top { t += 1; }
    io.println("{count(0, 18446744073709551615)} {count(18446744073709551614, 18446744073709551615)} {t}");
    const i: i32 = -2; const j: i32 = 1; const u: u64 = 1; const v: u64 = 18446744073709551615;
}
""", '3 2 2\n', 0),
    "bit_set": ("""import std.io;
fn has(set: i64, item: i32) bool { ret set & (1 << item) != 0; }
fn add(set: i64, item: i32) i64 { ret set | (1 << item); }
fn main() void {
    var set: i64 = 0;
    set = add(set, 3); set = add(set, 40);
    io.println("{has(set, 3)} {has(set, 40)} {set}");
    var total: i64 = 0; var i = 30;
    for i < 34 { total += 1 << i; i += 1; }
    io.println("{total}");
}
""", 'true true 1099511627784\n16106127360\n', 0),
    "generic_declared_shift": ("""import std.io;
fn bit[T](n: i32, like: T) T { const r: T = 1 << n; ret r; }
fn main() void { const b: i64 = 1; io.println("{bit(40, b)}"); }
""", '1099511627776\n', 0),
    "rows_of_literals": ("""import std.io;
fn show(x: i64) void { const grid = [[0, 0], [x, 0]]; io.println("{grid[1][0]} {grid[0][0]}"); }
fn pick(x: i64, c: bool) i64 { const row = if c { [x, x] } else { [0, 0] }; ret row[0]; }
fn main() void { show(5); io.println("{pick(6, true)}"); }
""", '5 0\n6\n', 0),
    "literal_that_needs_u64": ("""import std.io;
fn f(x: u64, full: bool) u64 { ret x & (if full { 0xFFFFFFFFFFFFFFFF } else { 0xFF }); }
fn main() void { io.println("{f(511, false)}"); const c = true; const m = if c { 1 } else { 0xFFFFFFFFFFFFFFFF }; io.println("{m}"); }
""", '255\n1\n', 0),
    "range_across_signed_maximum": ("""import std.io;
fn main() void { const a: u64 = 9223372036854775806; var n = 0; for i: a..(a + 4) { io.println("{i}"); n += 1; if n > 6 { break; } } io.println("{n}"); }
""", '9223372036854775806\n9223372036854775807\n9223372036854775808\n9223372036854775809\n4\n', 0),
    "chosen_literal_overflow": ("""import std.io;
fn low(x: u8, c: bool) u8 { ret (if c { 100 } else { 50 }) + x; }
fn main() void { io.println("{low(200, true)}"); }
""", 'attempt to add with overflow', 101),
    "generic_chosen_literal_overflow": ("""import std.io;
fn pick[T](x: T, c: bool) T { ret (if c { 100 } else { 50 }) + x; }
fn main() void { const b: u8 = 200; io.println("{pick(b, true)}"); }
""", 'attempt to add with overflow', 101),
    "generic_compound_choice_of_literals": ("""import std.io;
fn halve[T](x: T, c: bool) T {
    var y = x;
    y /= if c { 2 } else { 4 };
    ret y;
}
fn main() void { io.println("{halve[u64](40, true)}"); }
""", '20\n', 0),
    "generic_compound_shift": ("""import std.io;
fn bump[T](x: T, n: i32) T {
    var y = x;
    y += 1 << n;
    ret y;
}
fn main() void { io.println("{bump[u32](40, 3)} {bump[usize](40, 3)}"); }
""", '48 48\n', 0),
    "generic_field_compound_shift": ("""import std.io;
struct S[T] { v: T, a: Array[T] }
impl S[T] {
    fn bump(self: &S[T]!, n: i32) void { self.v += 1 << n; }
    fn b2(self: &S[T]!, n: i32) void { self.a[0] *= (if n > 1 { 2 } else { 3 }); }
}
fn main() void { var a: Array[u8] = Array.new(); a.push(4); var s = S { v: 40 as u8, a: a }; s.bump(3); s.b2(3); io.println("{s.v} {s.a[0]}"); }
""", '48 8\n', 0),
    "power_of_literals_beside_shift": ("""import std.io;
fn a(x: i64, n: i32) i64 { const z = x + ((1 << n) + 8); ret z; }
fn b(x: i64, n: i32) i64 { const z = x + ((1 << n) + 2 ** 3); ret z; }
fn c(x: i64, n: i32) i64 { ret x + ((1 << n) + 2 ** 3); }
fn d(x: i64, n: i32) bool { ret x < (1 << n) - 2 ** 3; }
fn main() void { io.println("{a(3, 40)} {b(3, 40)} {c(3, 40)} {d(5000, 40)}"); }
""", '1099511627787 1099511627787 1099511627787 true\n', 0),
    "power_of_literals_beside_u64": ("""import std.io;
fn b(x: u64, n: i32) u64 { ret x + ((1 << n) + 2 ** 3); }
fn b2(x: u64, n: i32) u64 { const z = x + ((1 << n) + 2 ** 3); ret z; }
fn b3(x: u64) u64 { const z = x + 2 ** 3; ret z; }
fn b4(x: u64, c: bool) u64 { const z = x + (if c { 2 ** 3 } else { 1 }); ret z; }
fn main() void { io.println("{b(3, 40)} {b2(3, 40)} {b3(1)} {b4(1, true)}"); }
""", '1099511627787 1099511627787 9 9\n', 0),
    "cast_of_shift_arithmetic": ("""import std.io;
fn a(n: i32) u32 { ret ((1 << n) - 1) as u32; }
fn b(n: i32) i32 { ret ((1 << n) - 1) as i32; }
fn c(n: i32) u8 { ret (((1 << n) >> 4) & 255) as u8; }
fn d(n: i32) u16 { ret (((1 << n) + (3 << (n - 1))) >> 2) as u16; }
fn e(n: i32) usize { ret ((1 << n) - 1) as usize; }
fn f(n: i32) f64 { ret (1 << n) as f64; }
fn g(n: i32) i8 { ret (-(1 << n)) as i8; }
fn h(n: i32) u32 { ret ((1 << n) - 1 << 2) as u32; }
fn i(n: i32) bool { ret ((1 << n) & 64) as u8 == 64; }
const W: i32 = 32;
const M: u32 = ((1 << W) - 1) as u32;
fn main() void { io.println("{a(31)} {a(32)} {a(0)} {b(31)} {b(32)} {c(9)} {c(35)} {d(9)} {e(40)} {f(20)} {g(3)} {h(4)} {i(6)} {M}"); }
""", '2147483647 4294967295 0 2147483647 -1 32 0 320 1099511627775 1048576 -8 60 true 4294967295\n', 0),
    "cast_of_shift_in_constants": ("""import std.io;
fn mask(n: i32) u8 { ret ((1 << n) - 1) as u8; }
fn dv(n: i32) u8 { ret ((1 << n) / 16) as u8; }
fn big(n: i32) u64 { ret ((1 << n) - 1) as u64; }
fn bigl(n: i32) u64 { ret (1 << n) as u64; }
fn bs(x: i64, n: i32) i64 { const z = x + (1 << n); ret z; }
fn ba(n: i32, x: i64) i64 { const z = [x, 1 << n]; ret x | (1 << n); }
fn bi(n: i32, x: i64, c: bool) i64 { const z = if c { 1 << n } else { x }; ret z; }
const A: u8 = mask(8);
const B: u8 = dv(9);
const C: u64 = big(40);
const D: u64 = bigl(40);
const E: i64 = bs(1, 40);
const F: i64 = bi(40, 1, true);
const N: i32 = 40;
const G: u64 = ((1 << N) - 1) as u64;
const H: u64 = (1 << N) as u64;
const W: i32 = 9;
const I: u8 = ((1 << W) / 16) as u8;
fn main() void { io.println("{A} {B} {C} {D} {E} {F} {G} {H} {I}"); io.println("{big(40)} {bigl(40)} {bs(1, 40)} {bi(40, 1, true)} {dv(9)}"); }
""", '255 32 1099511627775 1099511627776 1099511627777 1099511627776 1099511627775 1099511627776 32\n1099511627775 1099511627776 1099511627777 1099511627776 32\n', 0),
    "shift_beside_narrow_integer": ("""import std.io;
fn lt(x: i16, n: i32) bool { ret x < (1 << n); }
fn main() void { io.println("{lt(5, 20)}"); }
""", 'true\n', 0),
    "doubled_choice_beside_narrow_integer": ("""import std.io;
fn big(a: i8, c: bool) bool { ret a < (if c { 100 } else { 50 }) * 2; }
fn main() void { io.println("{big(100, true)}"); }
""", 'true\n', 0),
    "choice_in_usize_array": ("""import std.io;
fn a(n: i32, c: bool) usize { const z: [usize; 2] = [if c { 1 << n } else { 2 }, 1]; ret z[0]; }
fn main() void { io.println("{a(40, true)}"); }
""", '1099511627776\n', 0),
    "choice_above_i32_in_array": ("""import std.io;
fn a(c: bool) u32 { const z: [u32; 2] = [if c { 3000000000 } else { 2 }, 1]; ret z[0]; }
fn main() void { io.println("{a(true)}"); }
""", '3000000000\n', 0),
    "constant_steps_above_64_bits": ("""import std.io;
fn main() void {
    const y = 18446744073709551615 * 2 / 2; io.println("{y}");
    const a = 9223372036854775807 * 4 / 8; io.println("{a}");
    const b: u64 = 18446744073709551615 * 2 / 2; io.println("{b}");
    const c: i64 = 9223372036854775807 * 4 / 8; io.println("{c}");
    var d: i64 = 1; d = d + 9223372036854775807 * 4 / 8; io.println("{d}");
    io.println("{18446744073709551615 * 2 / 2}");
    io.println("{}", 9223372036854775807 * 4 / 8);
    const e = (4294967296 * 4294967296) >> 60; io.println("{e}");
    const f = -(9223372036854775808); io.println("{f}");
}
""", '18446744073709551615\n4611686018427387903\n18446744073709551615\n4611686018427387903\n4611686018427387904\n18446744073709551615\n4611686018427387903\n16\n-9223372036854775808\n', 0),
    "constants_above_64_bits_in_context": ("""import std.io;
const A: i64 = 9223372036854775807 * 4 / 8;
const F: f64 = 18446744073709551615 * 4;
fn f[T](x: T) T { ret x; }
fn main() void {
    io.println("{A} {F}");
    const a: f64 = 18446744073709551615 * 4; io.println("{a}");
    io.println("{(18446744073709551615 * 4) as f64}");
    io.println("{(18446744073709551615 + 6) as u8}");
    io.println("{(18446744073709551615 + 6) as u64}");
    io.println("{1.5 + 18446744073709551615 * 4}");
    const arr: [u64; 2] = [18446744073709551615 * 2 / 2, 1]; io.println("{arr[0]}");
    io.println("{f(9223372036854775807 * 4 / 8)}");
    if 9223372036854775807 * 4 / 8 == 4611686018427387903 { io.println("eq"); }
    const s: u8 = 300 - 100; io.println("{s}");
    const m = -5 / 2; const n = -5 % 3; const k = -8 >> 1; const q = 6 & 3 | 8; io.println("{m} {n} {k} {q}");
    const g = 1 << 40; io.println("{g}");
}
""", '4611686018427387903 7.378698e+19\n7.378698e+19\n7.378698e+19\n5\n5\n7.378698e+19\n18446744073709551615\n4611686018427387903\neq\n200\n-2 -2 -4 10\n1099511627776\n', 0),
    "type_parameter_named_like_bindings": ("""import std.io;
import std.stream;
struct T { n: i64 }
@derive(Copy)
struct Pt { T: i64, b: i64 }
fn ap[A, B](x: A, f: fn(A) B) B { ret f(x); }
fn idt[A](x: A) A { ret x; }
fn s2[T](x: T, p: Pt) void { io.println("{ap(p, |T| T.b)} {ap(4, |T| T + 1)}"); }
fn s3[T](x: T, p: Pt) void { const r = match p { Pt { T, b }: T + b }; io.println("{r}"); }
fn s4[T](x: T, p: Pt) void { const f: fn(T) T = |v| idt[T](v); io.println("{f(x)}"); }
fn s5[T: Copy](x: T) void { io.println("{idt[T](x)} {ap[T, T](x, |v| v)}"); }
fn s6[T: Copy](x: T, idt2: i64) void { const idt = 5; const T = 6; io.println("{T} {idt} {x}"); }
fn main() void {
    const t = T { n: 1 }; const p = Pt { T: 5, b: 6 };
    s2(1, p); s3(1, p); s4(1, p); s5(9); s6(9, 1);
    io.println("{t.n}");
}
""", '6 5\n11\n1\n9 9\n6 5 9\n1\n', 0),
    "type_parameter_named_like_variant_pattern": ("""import std.io;
struct T { n: i64 }
enum Kind { T, Other }
fn show[T](x: T, o: Option[Kind]) void {
    const r = match o { Some(T): 1, _: 0 };
    io.println("{r}");
}
fn show2[T](x: T, k: Kind, c: bool) void {
    io.println("{match k { T if c: 1, Other: 2, _: 3 }}");
}
fn main() void {
    const t = T { n: 1 };
    show(1, Some(Kind.T));
    show(1, Some(Kind.Other));
    show2(1, Kind.T, true); show2(1, Kind.T, false); show2(1, Kind.Other, true);
    io.println("{t.n}");
}
""", '1\n0\n1\n3\n2\n1\n', 0),
    "type_parameter_named_like_field": ("""import std.io;
struct T { n: i64 }
@derive(Copy)
struct Pt { T: i64, b: i64 }
fn sum[T](x: T, p: Pt) void { io.println("{match p { Pt { T, b }: T + b }}"); }
fn main() void { sum(1, Pt { T: 5, b: 6 }); const t = T { n: 5 }; io.println("{t.n}"); }
""", '11\n5\n', 0),
    "mixed_widths_narrowed_by_cast": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }

fn main() void { var b = m32(5); b += m8(250); b *= m8(2); b -= m8(10); b /= m8(2); b %= m8(200); io.println("{b}"); }
""", '50\n', 0),
    "mixed_widths_in_expressions": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }

fn main() void { const x: u32 = m8(200) + m32(100); const y = m8(200) * m32(2) + m8(1); const z: u8 = (m8(200) + m32(10)) as u8; io.println("{x} {y} {z}"); }
""", '300 401 210\n', 0),
    "mixed_widths_through_references": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }
fn f[T](x: T, y: T) T { ret x + y; }
fn g[T](x: T, y: u8) T { ret x * y; }
fn main() void { io.println("{f(m8(1), m8(2))} {g(m32(1000), 3)}"); }
""", '3 3000\n', 0),
    "mixed_widths_remainders": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }

fn main() void { const f: fn(i64) i64 = |a| a + i3(3); io.println("{f(4)} {[i6(1) + i3(2), i3(1) + i6(5)][1]}"); }
""", '7 6\n', 0),
    "mixed_widths_generic": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }
const A: u8 = 200;
const B: u32 = 100;
const N: usize = 3;
fn k(a: u8, b: u32) u32 { var s: u32 = 0; s += a; ret s + a + b; }
const C: u32 = k(A, B);
fn main() void { io.println("{C} {A + B} {B + A}"); }
""", '500 300 300\n', 0),
    "mixed_widths_compound": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }

fn main() void { var a: [u32; 2] = [1, 2]; a[1] += m8(4); const n: usize = 2; const c: u64 = 5; io.println("{a[1]} {n + c} {c + n} {m8(3) as u32 << 4}"); }
""", '6 7 7 48\n', 0),
    "mixed_widths_limits": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }

fn main() void { const w = m8(250); io.println("{w + 5} {w - 250}"); const s = match w { 250: m8(1) + m32(2), _: 0 }; io.println("{s}"); }
""", '255 0\n3\n', 0),
    "mixed_widths_comparisons": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }

fn main() void { const p = m8(2) ** 3; const q = m32(2) ** m8(4); io.println("{p} {q}"); if m8(5) + m32(1) == 6 { io.println("eq"); } }
""", '8 16\neq\n', 0),
    "mixed_widths_beside_shift": ("""import std.io;
fn lt(x: i16, n: i32) bool { ret x < (1 << n); }
fn ltr(x: i16, n: i32) i32 { const z = x + (1 << n); ret z; }
fn md(x: i8, n: i32) i32 { ret x + ((1 << n) % 100); }
fn big(a: i8, c: bool) bool { ret a < (if c { 100 } else { 50 }) * 2; }
fn main() void { io.println("{lt(5, 20)} {ltr(5, 20)} {md(1, 9)}"); io.println("{big(100, true)}"); }
""", 'true 1048581 13\ntrue\n', 0),
    "shifts_in_choices_under_casts": ("""import std.io;
fn main() void { var n: i32 = 40; var c = true;
io.println("{((if c { 1 << n } else { 2 }) / 1024) as u32} {((if c { 1 << n } else { 2 }) + (if c { 1 } else { 1 << n })) as u64} {(7 - (if c { 1 << n } else { 2 })) as i64} {((if c { (1 << n) - 1 } else { 2 }) & 0xFFFFFFFFFF) as u64}");
io.println("{(((1 << n) - 1) >> 8) as u32} {((if c { 1 << n } else { 2 }) >> 8) as u32} {((1 << n) * (if c { -1 } else { 2 })) as u64} {(1 << (if c { n } else { 2 })) as u64}"); }
""", '1073741824 1099511627777 -1099511627769 1099511627775\n4294967295 0 18446742974197923840 1099511627776\n', 0),
    "negated_and_float_shift_casts": ("""import std.io;
fn main() void { var n: i32 = 40; var c = true;
io.println("{(if c { 1 << n } else { -1 }) as u64} {(-(1 << n)) as u64} {(-(1 << n)) as f64} {((1 << n) - 1) as f64} {(1 << n) as f32}");
io.println("{(if c { 1 << n } else { 300 }) as u8} {(if c { 1 << 3 } else { 300 }) as u8} {(!(1 << n)) as i64} {(!(1 << n)) as u64} {(!(1 << 4)) as u8}");
io.println("{(match n { 40: (1 << n) + 1, 1: 7, _: -(1 << n) }) as i64} {(match n { 41: (1 << n) + 1, 1: 7, _: -(1 << n) }) as i64}"); }
""", '1099511627776 18446742974197923840 -1099511627776 1099511627775 1099511627776\n0 8 0 0 0\n1099511627777 -1099511627776\n', 0),
    "choices_of_shifts_under_casts": ("""import std.io;
fn pick(c: bool, n: i32) u64 { ret (if c { 1 << n } else { 2 }) as u64; }
fn mask(c: bool, n: i32) u64 { ret ((1 << n) | (if c { 1 } else { 2 })) as u64; }
fn arm(n: i32) usize { ret (match n { 40: 1 << n, _: 2 }) as usize; }
fn kib(c: bool, n: i32) u32 { ret ((if c { 1 << n } else { 2 }) / 1024) as u32; }
fn main() void {
    var n: i32 = 40;
    io.println("{pick(true, n)} {mask(true, n)} {arm(n)} {kib(true, n)}");
}
""", '1099511627776 1099511627777 1099511627776 1073741824\n', 0),
    "literal_division_beyond_i64": ("""import std.io;
fn main() void { const a: i64 = 9223372036854775808 / -1; const b: u64 = 18446744073709551615 * 2 / 18446744073709551615; const c = 9223372036854775809 % -1; io.println("{a} {b} {c}"); const d = 5 / (18446744073709551615 + 1); io.println("{d} {-7 / -1} {-7 % -1} {(0 - 9223372036854775807 - 1) % -1}"); }
""", '-9223372036854775808 2 0\n0 7 0 0\n', 0),
    "dropped_operands_without_traps": ("""import std.io;
fn f(a: i64, b: i64) i64 { ret (a << b) * 0 + (a & b) * 0 + ((a * 1) - a) * 0; }
fn main() void { var a: i64 = 5; const k = 7; io.println("{f(a, 2)} {(k + 3) * 0} {k * 2 + 1}"); }
""", '0 0 15\n', 0),
    # Arithmetic that may panic runs even if the result is known.
    "dropped_subtraction_overflow": ("""import std.io;
fn f(a: u8, b: u8) u8 { ret (a - b) * 0; }
fn main() void { var a: u8 = 1; io.println("{f(a, 2)}"); }
""", 'attempt to subtract with overflow', 101),
    "dropped_negation_overflow": ("""import std.io;
fn f(a: i64) i64 { ret (-a) * 0; }
fn main() void { var a: i64 = -9223372036854775807; io.println("{f(a - 1)}"); }
""", 'attempt to negate with overflow', 101),
    "dropped_condition_overflow": ("""import std.io;
fn f(a: i32, b: i32) bool { ret (a + b > 0) && false; }
fn main() void { var a: i32 = 2147483647; io.println("{f(a, 1)}"); }
""", 'attempt to add with overflow', 101),
    # Batch 20 review: compile-time integers have the type of the expression,
    # and a shift typed only by literals still takes the type of a value.
    "literal_only_sum_beyond_i32": ("""import std.io;
const TOP: u64 = 1 + 9223372036854775807;
fn main() void {
    const a: u64 = 2 * 5000000000000000000;
    io.println("{TOP} {a}");
}
""", '9223372036854775808 10000000000000000000\n', 0),
    "literal_only_quotient_beyond_i64": ("""import std.io;
fn main() void { const a = 7 * 5000000000000000000 / 7; io.println("{a}"); }
""", '5000000000000000000\n', 0),
    "compile_time_product_type": ("""import std.io;
const K: i64 = 200;
fn f(n: i32) i64 { ret (K * n) << 20; }
const X: i64 = f(40);
fn main() void {
    var n: i32 = 40;
    io.println("{X} {f(n)}");
}
""", '8388608000 8388608000\n', 0),
    "compile_time_range_and_choice_type": ("""import std.io;
fn sum(a: u8, b: u32) u32 { var s: u32 = 0; for i: a..b { s += i << 6; } ret s; }
fn pick(x: u8, w: u32, c: bool) u32 { ret (if c { x } else { w }) << 4; }
const A: u32 = sum(2, 6);
const B: u32 = pick(200, 5, true);
fn main() void {
    var a: u8 = 2; var b: u32 = 6; var x: u8 = 200;
    io.println("{A} {sum(a, b)}");
    io.println("{B} {pick(x, b, true)}");
}
""", '896 896\n3200 3200\n', 0),
    "compile_time_sum_of_choice": ("""import std.io.println;
fn f(n: i32) i64 { const a: u32 = 7; const p = n as u8; ret (((if n > 3 { 200 } else { a }) + p) << 4) as i64; }
const X: i64 = f(40);
fn main() void { println("{X}"); var n: i32 = 40; println("{f(n)}"); const l = f(40); println("{l}"); }
""", '3840\n3840\n3840\n', 0),
    "compile_time_sum_of_cast": ("""import std.io.println;
fn f(n: i32) i64 { const p = n as u8; ret (((200 as u32) + p) << 4) as i64; }
const X: i64 = f(40);
fn main() void { println("{X}"); var n: i32 = 40; println("{f(n)}"); const l = f(40); println("{l}"); }
""", '3840\n3840\n3840\n', 0),
    "compile_time_sum_with_call": ("""import std.io.println;
fn id(x: i32) i32 { ret x; }
fn id8(x: u8) u8 { ret x; }
fn f(a: i64, b: i32) i64 { ret (a + id(b)) << 8; }
fn ty(x: &i64) void { println("i64 {*x}"); }
const A: i64 = 2147483647; const X: i64 = A + id(1);
fn main() void { const q = X; println("{q}");  }
""", '2147483648\n', 0),
    "compile_time_range_types": ("""import std.io.println;
fn f(a: u8, b: u32) u32 { var s: u32 = 0; for i: a..b { s += (i << 4); } ret s; }
fn g(a: u32, b: u8) u32 { var s: u32 = 0; for i: a..=b { s = s * 3 + (i << 4); } ret s; }
fn h(b: u32) u32 { var s: u32 = 0; for i: 250..b { s = s * 3 + (i << 6); } ret s; }
fn k(a: i8, b: i64) i64 { var s: i64 = 0; for i: a..b { s = s * 3 + (i << 6); if i > 200 { ret s; } } ret s; }
fn m(b: u8) i64 { var s: i64 = 0; for i: 250..=b { s = s * 3 + (i as i64 << 1); } ret s; }
const A: u32 = f(250, 260);
const B: u32 = g(250, 255);
const C: u32 = h(258);
const D: i64 = k(-3, 5);
const E: i64 = m(255);
fn main() void {
    var a: u8 = 250; var b: u32 = 260; println("{A} {f(a, b)}");
    var c: u32 = 250; var d: u8 = 255; println("{B} {g(c, d)}");
    println("{C} {h(b - 2)}");
    var e: i8 = -3; var j: i64 = 5; println("{D} {k(e, j)}");
    println("{E} {m(d)}");
}
""", '40720 40720\n1458864 1458864\n52584704 52584704\n-525056 -525056\n182358 182358\n', 0),
    "shift_beside_literal_beside_value": ("""import std.io;
fn f(w: u32, n: i32) u32 { ret w & ((1 << n) | 0xFFFF0000); }
fn g(u: u64, n: i32, c: bool) u64 { ret u + (if c { 1 << n } else { 5000000000 }); }
fn main() void { io.println("{f(4294967295, 3)} {g(1, 3, true)}"); }
""", '4294901768 9\n', 0),
    "shifts_typed_by_literals_and_values": ("""import std.io;
fn main() void { var n: i32 = 40; var c = true; var w: u32 = 7; var u: u64 = 1; var i: i64 = 2; var b: u8 = 3; var s: i16 = 4;
io.println("{w & ((1 << 3) | 0xFFFF0000)} {u + ((1 << n) | 5000000000)} {i + ((1 << n) | 5000000000)} {i + (if c { 1 << n } else { 5000000000 })} {s + (if c { 1 << n } else { 5000000000 })}");
const a = [1 << n, 5000000000]; const d = [1 << n, 5]; io.println("{a[0]} {d[0]}"); const k = (1 << n) | 5000000000; io.println("{k} {k + u as i64}");
io.println("{((1 << n) | 5000000000) + ((1 << 2) - u)} {u == ((1 << n) | 5000000000)}"); }
""", '0 1104511627777 1104511627778 1099511627778 1099511627780\n1099511627776 0\n1104511627776 1104511627777\n1104511627779 false\n', 0),
    "shift_elements_beside_literals": ("""import std.io;
fn main() void { var n: i32 = 3; var u: u64 = 1; const a = [1 << n, 5000000000]; const b = [u, (if u == 1 { 1 << n } else { 5000000000 })]; var g: [[u64; 2]; 2] = [[u, 2], [1 << n, 5000000000]]; io.println("{a[1]} {b[1]} {g[1][0]} {g[1][1]}"); }
""", '5000000000 8 8 5000000000\n', 0),
    "literal_power_in_exact_arithmetic": ("""import std.io;
const G: u64 = 18446744073709551615 * 2 / (2 ** 1);
fn main() void {
    const c: u64 = 18446744073709551615 * 2 / (2 ** 1);
    const d: u64 = 18446744073709551615 * 2 / 2;
    const e: u64 = 18446744073709551615 * 2 / (1 << 65);
    const z = 9223372036854775807 * (2 ** 1);
    const y = 9223372036854775807 * 2;
    io.println("{G} {c} {d} {e} {z} {y}");
}
""", '18446744073709551615 18446744073709551615 18446744073709551615 18446744073709551615 18446744073709551614 18446744073709551614\n', 0),
    "literals_compared_exactly": ("""import std.io;
const L: bool = 1 < 18446744073709551615;
fn g() bool { ret 1 < 18446744073709551615; }
const M: bool = g();
fn main() void {
    const big: u64 = 18446744073709551615;
    io.println("{L} {M} {g()} {1 < 18446744073709551615} {1 < big} {-1 == 18446744073709551615} {4294967295 >= 9223372036854775808} {2 ** 3 != 8}");
    const n = if 1 < 18446744073709551615 { 1 } else { 2 };
    io.println("{n}");
}
""", 'true true true true true false false false\n1\n', 0),
    "shift_beside_diverging_arm": ("""import std.io;
fn f(c: bool, n: i32) u64 { ret (if c { 1 << n } else { panic("no") }) as u64; }
fn g(n: i32) u32 { ret (match n { 3: (1 << (n + 40)) >> 40, _: panic("no") }) as u32; }
fn h(n: i32) f64 { ret (match n { 3: 1 << (n + 40), _: panic("no") }) as f64; }
fn main() void { io.println("{f(true, 40)} {g(3)} {h(3)}"); }
""", '1099511627776 8 8796093022208\n', 0),
    "dropped_cast_subtraction_overflow": ("""import std.io;
fn f(a: u32, b: u32) i64 { ret ((a - b) as i64) * 0; }
fn main() void { io.println("{f(5, 9)}"); }
""", 'attempt to subtract with overflow', 101),
    "dropped_cast_addition_overflow": ("""import std.io;
fn f(i: i32, j: i32) i64 { ret 0 * ((i + j) as i64); }
fn main() void { var a: i32 = 2147483647; io.println("{f(1, 2)}"); io.println("{f(a, 2)}"); }
""", 'attempt to add with overflow', 101),
}
REJECTED_PROGRAMS = {
    "mixed_widths_narrow_result": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }

fn main() void { const x: u8 = m8(1) + m32(2); io.println("{x}"); }
""", "S01", 'expected `u8`, found `u32`'),
    "mixed_widths_compound_target": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }

fn main() void { var b = m8(1); b += m32(2); io.println("{b}"); }
""", "S01", 'type mismatch in compound assignment: the result is a `u32`, which does not fit the `u8` target'),
    "mixed_signs": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }

fn main() void { const x = m8(1) + i3(2); io.println("{x}"); }
""", "S01", 'mixed signedness: u8 and i32'),
    "mixed_widths_narrow_return": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }
fn t(x: u8) void { io.println("{x}"); }
fn main() void { t(m8(1) + m32(2)); }
""", "S01", 'expected `u8`, found `u32`'),
    "mixed_widths_generic_result": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }
fn g[T](x: T, y: u32) T { ret x + y; }
fn main() void { io.println("{g(m8(1), 3)}"); }
""", "S01", 'convert the right operand explicitly with `as`'),
    "mixed_widths_compound_field": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }

fn main() void { var a: [u8; 2] = [1, 2]; a[1] *= m32(4); io.println("{a[1]}"); }
""", "S01", 'type mismatch in compound assignment: the result is a `u32`, which does not fit the `u8` target'),
    "mixed_widths_compound_element": ("""import std.io;
fn m8(n: u8) u8 { ret n; }
fn m32(n: u32) u32 { ret n; }
fn i3(n: i32) i32 { ret n; }
fn i6(n: i64) i64 { ret n; }

fn main() void { var b = m8(1); const r = &b!; *r += m32(3); io.println("{*r}"); }
""", "S01", 'type mismatch in compound assignment: the result is a `u32`, which does not fit the `u8` target'),
    "constant_product_above_every_type": ("""import std.io;
fn main() void { const b = 18446744073709551615 * 18446744073709551615; io.println("{b}"); }
""", "S06", 'integer constant does not fit in any integer type'),
    "compared_constant_above_every_type": ("""import std.io;
const A: i64 = 18446744073709551615 - 18446744073709551614;
fn main() void {
    const x: u64 = 18446744073709551615 + 1 - 1; const y = 18446744073709551615 * 2 / 2; const z: i64 = -(9223372036854775807 + 1); io.println("{x} {y} {z} {A}");
    if x > 18446744073709551615 + 1 { io.println("big"); }
}
""", "S06", 'integer literal 18446744073709551616 does not fit in `u64` (range 0..=18446744073709551615)'),
    "declared_constant_above_its_type": ("""import std.io;
fn main() void { const a: u64 = 18446744073709551615 + 1; const c: i64 = -9223372036854775808 - 1; io.println("{a} {c}"); }
""", "S06", 'integer literal 18446744073709551616 does not fit in `u64` (range 0..=18446744073709551615)'),
    "generic_mixed_signs": ("""import std.io;
fn below[T](x: T, limit: i64) bool { ret x < limit; }
fn less[A, B](a: A, b: B) bool { ret a < b; }
fn scale[T](x: T, by: i64) T { ret x * by; }
fn main() void {
    const n: u32 = 1; const u: u64 = 1; const m: i64 = -1;
    io.println("{below(n, -1)} {less(u, m)} {scale(u, -1)}");
}
""", "S06", '< not valid for u32 and i64'),
    "generic_mixed_product": ("""import std.io;
fn scale[T](x: T, by: i64) T { ret x * by; }
fn main() void { const n: u64 = 1; io.println("{scale(n, -1)}"); }
""", "S01", '* not valid for u64 and i64'),
    "generic_mixed_sum": ("""import std.io;
fn moved[T](x: T, by: i64) T { ret x + by; }
fn main() void { const n: u32 = 5; io.println("{moved(n, -1)}"); }
""", "S01", '+ not valid for u32 and i64'),
    "constant_product": ("""import std.io;
fn main() void {
    const v: u64 = 18446744073709551614;
    const c = v * v;
    io.println("{c}");
}
""", "S06", 'this arithmetic operation will overflow: `*` gives a larger value, outside `u64` (0..=18446744073709551615)'),
    "literal_pattern": ("""import std.io;
fn name(x: i64) i64 { ret match x { 18446744073709551615: 1, _: 2 }; }
fn byte(x: u8) i64 { ret match x { 256: 1, _: 2 }; }
fn main() void { io.println("{name(-1)} {byte(0)}"); }
""", "S06", 'integer literal 18446744073709551615 does not fit in `i64` (range -9223372036854775808..=9223372036854775807): this pattern never matches'),
    "shifted_literal_out_of_range": ("""import std.io;
fn main() void { const x: u8 = 1; const n = 3; io.println("{x + (300 << n)}"); }
""", "S06", 'integer literal 300 does not fit in `u8` (range 0..=255)'),
    "shifted_literal_of_float": ("""import std.io;
fn f[T](x: T) T { ret x + (1 << 3); }
fn g[T](x: T, n: i32) T { ret x + (1 << n); }
fn main() void { io.println("{g(1.5, 2)}"); }
""", "S01", 'an integer literal is not a `f64`'),
}


# A generic function in another file than a type with the name of its parameter.
MODULES = {
    "constant_named_like_parameter": ("""import std.io;
import ./a;
struct N { n: i64 }
fn main() void { const t = N { n: 1 }; a.show(1); a.show2(1); io.println("{a.plain(1)} {t.n}"); }
""", """import std.io;
const N: i64 = 5;
pub fn show[N](x: N) void { io.println("{N}"); }
pub fn show2[N](x: N) void { io.println("{N + 1}"); }
pub fn plain[N](x: N) i64 { ret N; }
""", '5\n6\n5 1\n'),
    "returned_constant_named_like_parameter": ("""import std.io;
import ./a;
struct N { n: i64 }
fn main() void { const t = N { n: 1 }; io.println("{a.plain(1)} {t.n}"); }
""", """const N: i64 = 5;
pub fn plain[N](x: N) i64 { ret N; }
""", '5 1\n'),
    "printed_constant_named_like_parameter": ("""import std.io;
import ./a;
struct N { n: i64 }
fn main() void { const t = N { n: 1 }; io.println("{a.plain(1)} {t.n}"); }
""", """import std.io;
const N: i64 = 5;
pub fn plain[N](x: N) i64 { io.println("{N}"); ret 5; }
""", '5\n5 1\n'),
    "function_named_like_parameter": ("""import std.io;
import ./a;
struct N { n: i64 }
fn main() void { const t = N { n: 1 }; io.println("{a.plain(1)} {t.n}"); }
""", """import std.io;
fn N() i64 { ret 4; }
pub fn plain[N](x: N) i64 { io.println("{N()}"); ret N(); }
""", '4\n4 1\n'),
}


def wrapped(value, ty):
    bits = 8 * {"i8": 1, "u8": 1, "i16": 2, "u16": 2, "i32": 4, "u32": 4}.get(ty, 8)
    value &= (1 << bits) - 1
    return value - (1 << bits) if ty[0] == "i" and value >> bits - 1 else value


def exact():
    """Statements that print a value, and that value."""
    for ty in RANGES:
        for count in (0, 1, 7, 8, 15, 31, 32, 63):
            yield f"if true {{ const x: {ty} = 1 << vi32({count}); println(\"{{}}\", x); }}", wrapped(1 << count, ty)
            yield f"println(\"{{}}\", (1 << vi32({count})) as {ty});", wrapped(1 << count, ty)
        high = RANGES[ty][1]
        yield f"if true {{ const x: {ty} = {high} >> vi32(3); println(\"{{}}\", x); }}", high >> 3
        yield f"println(\"{{}}\", {high} / v{ty}(3));", high // 3
    # D-051: the wider type of two widths holds the result.
    for left in RANGES:
        for right in RANGES:
            if left[0] != right[0] or RANGES[left] == RANGES[right] and left != right:
                continue
            wide = right if widens(left, right) else left
            for a in RANGES[left]:
                for b in (*RANGES[right], 3):
                    values = {"+": a + b, "-": a - b, "*": a * b}
                    if b:
                        quotient = abs(a) // abs(b) * (1 if (a < 0) == (b < 0) else -1)
                        values |= {"/": quotient, "%": a - b * quotient}
                    for operator, value in values.items():
                        # `MIN % -1` panics like `MIN / -1`.
                        if fits(value, wide) and not (operator == "%" and b == -1):
                            yield f"println(\"{{}}\", v{left}({a}) {operator} v{right}({b}));", value
    yield "println(\"{}\", 1 << vi32(33));", 0
    yield "println(\"{}\", 5000000000 >> vi32(1));", 2500000000
    maximum = RANGES["u64"][1]
    for operator, value in (("/ 2", maximum // 2), ("% 10", maximum % 10), (">> 1", maximum >> 1)):
        yield f"println(\"{{}}\", LIMIT {operator});", value
        yield f"if true {{ const x: Wide = {maximum}; println(\"{{}}\", x {operator}); }}", value


def project(root, body, declarations=""):
    (root / "src/main.qz").write_text(HELPERS + declarations + body)


def rejected_lines(qz, root):
    result = subprocess.run([str(qz), "check", "--no-color"], cwd=root, text=True, capture_output=True, timeout=300)
    output = result.stdout + result.stderr
    # The first location after each error is its own.
    lines = {int(line) for line in re.findall(r"error\[S0[146]\][^\n]*\n\s*--> [^\n]*main\.qz:(\d+):", output)}
    assert (result.returncode != 0) == bool(lines), output[-2000:]
    return lines, output


def check_lines(qz, root, cases):
    """Each case in its own function: one error does not hide another."""
    start = (HELPERS + "fn take(n: i64) void { }\n").count("\n") + 1
    functions = "".join(f"pub fn case{index}(c: bool) void {{ {body} }}\n" for index, (body, _) in enumerate(cases))
    project(root, functions + "fn main() void { }\n", "fn take(n: i64) void { }\n")
    lines, _ = rejected_lines(qz, root)
    wrong = [(body, "rejected" if start + index in lines else "accepted")
             for index, (body, accepted) in enumerate(cases) if (start + index in lines) == accepted]
    assert not wrong, f"{len(wrong)} of {len(cases)} wrong: {wrong[:12]}"


def run(qz, root, body, declarations="", code=0):
    project(root, body, declarations)
    return run_project(qz, root, code)


def run_source(qz, root, source, code):
    (root / "src/main.qz").write_text(source)
    return run_project(qz, root, code)


def run_project(qz, root, code):
    binary = root / "program"
    built = subprocess.run([str(qz), "build", "--no-incremental", "--no-color", "--silent", "-o", str(binary)],
                           cwd=root, text=True, capture_output=True, timeout=300)
    assert built.returncode == 0, built.stdout + built.stderr
    result = subprocess.run([str(binary)], text=True, capture_output=True, timeout=60)
    assert result.returncode == code, result.stdout + result.stderr
    return result.stdout + result.stderr


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = parser.parse_args().qz.resolve()
    with tempfile.TemporaryDirectory(prefix="quazi-integers-") as directory:
        root = Path(directory)
        (root / "src").mkdir()
        (root / "quazi.toml").write_text('[package]\nname="integers"\n[build]\nentry="src/main.qz"\n')
        cases = [*pairs(), *literals()]
        for first in range(0, len(cases), 400):
            check_lines(qz, root, cases[first:first + 400])
        # Generic calls are checked per specialization, at the generic body.
        for body in REJECTED:
            project(root, f"fn main() void {{ {body} }}\n")
            assert rejected_lines(qz, root)[0], f"accepted: {body}"
        for body in ACCEPTED:
            project(root, f"fn main() void {{ {body} }}\n")
            lines, output = rejected_lines(qz, root)
            assert not lines, f"rejected: {body}\n{output[-600:]}"
        statements = list(exact())
        declarations = f"type Wide = u64;\nconst LIMIT: Wide = {RANGES['u64'][1]};\n"
        output = run(qz, root, "fn main() void {\n" + "\n".join(body for body, _ in statements) + "\n}\n", declarations)
        wrong = [(body, value, got) for (body, value), got in zip(statements, output.splitlines(), strict=True)
                 if str(value) != got]
        assert not wrong, wrong[:12]
        for expression, message in PANICS.items():
            output = run(qz, root, f"fn main() void {{ println(\"{{}}\", {expression}); }}\n", code=101)
            assert message in output, (expression, output)
        for name, (source, expected, code) in PROGRAMS.items():
            output = run_source(qz, root, source, code)
            assert expected in output if code else expected == output, (name, output)
        for name, (source, module, expected) in MODULES.items():
            (root / "src/a.qz").write_text(module)
            output = run_source(qz, root, source, 0)
            assert expected == output, (name, output)
        for name, (source, code, message) in REJECTED_PROGRAMS.items():
            (root / "src/main.qz").write_text(source)
            built = subprocess.run([str(qz), "check"], cwd=root, text=True, capture_output=True, timeout=120)
            output = built.stdout + built.stderr
            assert built.returncode != 0 and code in output and message in output, (name, output[-600:])
    print(f"PASS integer types: {len(cases) + len(REJECTED) + len(ACCEPTED)} conversions, "
          f"{len(statements)} exact values, {len(PANICS)} panics, "
          f"{len(PROGRAMS) + len(MODULES)} programs, {len(REJECTED_PROGRAMS)} rejected")


if __name__ == "__main__":
    main()
