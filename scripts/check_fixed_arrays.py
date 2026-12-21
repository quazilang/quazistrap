#!/usr/bin/env python3
"""Check fixed arrays: nested arrays are laid out flat and index correctly
(literal and dynamic indices, reads, writes, compound assignment, bounds);
owned call results move into array literals (they were destroyed as
temporaries: use after free); arrays of owned elements are destroyed with
their owner (they leaked) and once when moved; iterating a fixed array of
owned elements by value is rejected (it read freed memory); fixed arrays are stored inline in struct fields (reads,
writes through the struct and through `&S!`). Native and QZI;
with --valgrind also under memcheck with libc's allocator."""

import argparse
import subprocess
import tempfile
from pathlib import Path

NESTED = r'''import std.io.println;
fn sum(m: [[i64; 3]; 3]) i64 {
    var t: i64 = 0;
    var i: usize = 0;
    for (i < 3) { var j: usize = 0; for (j < 3) { t = t + m[i][j]; j = j + 1; } i = i + 1; }
    ret t;
}
fn main() i32 {
    var m: [[i64; 3]; 3] = [[1, 2, 3], [4, 5, 6], [7, 8, 9]];
    var i: usize = 2;
    var j: usize = 1;
    println("{} {} {}", m[2][1], m[i][j], m[1][2]);
    m[i][j] = 80;
    m[0][0] = 10;
    m[i][0] += 3;
    println("{} {}", m.len(), m[0].len());
    println("{} {} {} {}", m[2][1], m[0][0], m[2][0], sum(m));
    0
}
'''
NESTED_OUT = "8 8 6\n3 3\n80 10 10 129\n"
# Plan C20m: an element of several slots (`str`) is written whole, by
# literal and by dynamic index, also inside a nested array; a later
# overwrite releases the view of `t`.
VIEW_ELEMENTS = r'''import std.io;
fn main() i32 {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123");
    var a: [str; 3] = ["x", "y", "z"];
    a[1] = t.as_str();
    var i: usize = 2;
    a[i] = "dyn";
    i = 0;
    a[i] = a[1];
    var n: [[str; 2]; 2] = [["p", "q"], ["r", "s"]];
    n[1][0] = t.as_str();
    n[i][1] = "w";
    io.println("{a[0]} {a[1]} {a[2]} {n[0][0]} {n[0][1]} {n[1][0]} {n[1][1]}");
    var b: [str; 2] = ["x", t.as_str()];
    const o = b[0];
    b[1] = "static";
    a[0] = "s"; a[1] = "s"; n[1][0] = "s";
    t.push_str("0123456789012345678901234567890123456789");
    io.println("{o} {b[1]} {t.len()}");
    ret 0;
}
'''
# Review of plan C20m: an element of a fixed array that is not held in a
# local's registers (a struct field's nested array, an `Array` element) was
# written into a copy and the write was lost; it is a codegen error now.
NON_LOCAL_ELEMENT_WRITES = {
    "field_nested": "struct W { n: i64, m: [[i64; 2]; 2] }\nfn main() i32 { var w = W { n: 1, m: [[1, 2], [3, 4]] }; w.m[1][0] = 9; ret w.m[1][0] as i32; }\n",
    "field_nested_view": "struct W { n: i64, m: [[str; 2]; 2] }\nfn main() i32 { var w = W { n: 1, m: [[\"a\", \"b\"], [\"c\", \"d\"]] }; w.m[0][0] = \"x\"; ret w.m[0][0].len() as i32; }\n",
    "array_element": "fn main() i32 { var v: Array[[i64; 2]] = Array.new(); v.push([1, 2]); v[0][1] = 7; ret v[0][1] as i32; }\n",
}
VIEW_ELEMENTS_OUT = "abcdefghijklmnopqrstuvwxyz0123 abcdefghijklmnopqrstuvwxyz0123 dyn p w abcdefghijklmnopqrstuvwxyz0123 s\nx static 70\n"
OWNED = r'''import std.io.println;
struct R { id: i32 }
impl R { fn free(self: R) void { println("drop {self.id}"); } }
fn ms(v: str) String { String.from(v) }
fn take(a: [R; 2]) void { println("took"); }
fn main() i32 {
    const t = String.from("t");
    const s: [String; 3] = [ms("one"), String.from("p"), t];
    const filler = String.from("ZZZZZZZZ");
    println("[{}] [{}] [{}] {}", s[0], s[1], s[2], filler);
    const a: [R; 2] = [R { id: 1 }, R { id: 2 }];
    const b: [R; 2] = [R { id: 3 }, R { id: 4 }];
    take(b);
    println("{}", a[1].id);
    0
}
'''
OWNED_OUT = "[one] [p] [t] ZZZZZZZZ\ntook\ndrop 3\ndrop 4\n2\ndrop 1\ndrop 2\n"
FIELDS = r'''import std.io.println;
struct S { head: i64, pair: [i64; 2], tail: i64 }
fn make(x: i64) S { ret S { head: x, pair: [x + 1, x + 2], tail: x + 3 }; }
fn bump(s: &S!, i: usize) void { s.pair[i] += 100; s.tail = s.pair[0]; }
fn main() i32 {
    var s = make(10);
    println("{} {} {} {}", s.head, s.pair[0], s.pair[1], s.tail);
    s.pair[1] = 50;
    s.pair = [7, 8];
    var i: usize = 1;
    println("{} {}", s.pair[i], s.tail);
    bump(&s!, 1);
    bump(&s!, 0);
    const p: [i64; 2] = s.pair;
    println("{} {} {}", p[0], p[1], s.tail);
    0
}
'''
FIELDS_OUT = "10 11 12 13\n8 13\n107 108 107\n"
VARIADIC = 'import std.io.println;\nfn by_value(...pairs: [i64; 2]) i64 {\n    var t: i64 = 0;\n    for p : pairs { t = t + p[0] * 10 + p[1]; }\n    ret t;\n}\nfn by_index(...pairs: [i64; 2]) i64 {\n    var t: i64 = 0;\n    var i: usize = 0;\n    for (i < pairs.len()) { t = t + pairs[i][1]; i = i + 1; }\n    ret t;\n}\nfn main() i32 {\n    println("{} {}", by_value([1, 2], [3, 4], [5, 6]), by_index([1, 2], [3, 4], [5, 6]));\n    println("{}", by_value());\n    const m: [[i64; 2]; 2] = [[1, 2], [3, 4]];\n    for row : m { println("{} {}", row[0], row[1]); }\n    0\n}\n'
VARIADIC_OUT = "102 12\n0\n1 2\n3 4\n"
ENUMS = 'import std.io.println;\nimport std.thread;\nenum Shape { Pair([i64; 2], i64), Single(i64) }\nfn first(v: Option[[i64; 2]]) i64 {\n    match v { Some(p): p[0] + p[1], None: -1 }\n}\nfn pick(flag: bool) Result[[i64; 2], i64] {\n    if flag { ret Ok([3, 4]); }\n    ret Err(9);\n}\nfn chain(flag: bool) Result[i64, i64] {\n    const p = pick(flag)?;\n    ret Ok(p[0] * 10 + p[1]);\n}\nfn triple() [i64; 3] { ret [7, 8, 9]; }\nfn sum(p: [i64; 3], k: i64) i64 { ret p[0] + p[1] + p[2] + k; }\nfn call[T](f: fn() T) T { ret f(); }\nfn main() i32 {\n    const s = Shape.Pair([5, 6], 7);\n    match s {\n        Shape.Pair(a, b): println("{} {} {}", a[0], a[1], b),\n        Shape.Single(x): println("{}", x),\n    };\n    println("{} {}", first(Some([1, 2])), first(None));\n    println("{} {}", chain(true).unwrap(), chain(false).unwrap_err());\n    const f: fn() [i64; 3] = triple;\n    const v = f();\n    const w = call(triple);\n    const g: fn([i64; 3], i64) i64 = sum;\n    println("{} {} {} {}", v[2], w[0], g([1, 2, 3], 10), thread.spawn(triple).unwrap().join().unwrap()[1]);\n    const ch: Channel[[i64; 3]] = Channel.new(2);\n    ch.send([4, 5, 6]);\n    match ch.receive() { Some(a): println("{} {} {}", a[0], a[1], a[2]), None: println("none") };\n    0\n}\n'
ENUMS_OUT = "5 6 7\n3 -1\n34 9\n9 7 16 8\n4 5 6\n"
ITERATE = r'''struct P { x: i64, y: i64, }
fn main() i32 {
    const c: [P; 2] = [P { x: 1, y: 10 }, P { x: 2, y: 20 }];
    for p : c { const x = p.x; }
    0
}
'''


# Plan item 43: a fixed array returned by value is a temporary of the full
# expression; indexing it destroys the other elements, the selected one is
# destroyed after the statement or moves out; nested and `?` producers too.
TEMPORARIES = r"""import std.io.println;
struct Tok { id: i32 }
impl Tok {
    fn free(self: Tok) void { println("drop {self.id}"); }
    fn get(self: &Tok) i32 { ret self.id; }
}
fn mkt() [Tok; 3] { ret [Tok { id: 1 }, Tok { id: 2 }, Tok { id: 3 }]; }
fn mkn() [[Tok; 2]; 2] { ret [[Tok { id: 4 }, Tok { id: 5 }], [Tok { id: 6 }, Tok { id: 7 }]]; }
fn mkr() Result[[Tok; 3], i32] { ret Ok(mkt()); }
fn mks() [String; 2] { ret [String.from("aa"), String.from("bbb")]; }
fn take(t: Tok) i32 { ret t.id; }
fn row(r: [Tok; 2]) i32 { ret r[1].id; }
fn tried() Result[i32, i32] { var i: usize = 2; println("r {mkr()?[i].id}"); ret Ok(0); }
fn main() i32 {
    var i: usize = 1;
    println("a {mkt()[i].id} {mkt()[2].get()}");
    const x = mkt()[0];
    println("b {x.id} {take(mkt()[i])}");
    println("c {mkn()[i][0].id}");
    mkn()[0];
    println("d {row(mkn()[i])}");
    const q = mkn()[0];
    println("e {q[1].id} {mks()[i]}");
    const t = tried();
    println("end");
    ret 0;
}
"""
TEMPORARIES_OUT = 'drop 1\ndrop 3\ndrop 1\ndrop 2\na 2 3\ndrop 3\ndrop 2\ndrop 2\ndrop 3\ndrop 1\ndrop 3\ndrop 2\nb 1 2\ndrop 4\ndrop 5\ndrop 7\nc 6\ndrop 6\ndrop 6\ndrop 7\ndrop 4\ndrop 5\ndrop 4\ndrop 5\ndrop 6\ndrop 7\nd 7\ndrop 6\ndrop 7\ne 5 bbb\ndrop 1\ndrop 2\nr 3\ndrop 3\nend\ndrop 4\ndrop 5\ndrop 1\n'
# A call returning a reference to an array does not own its elements.
# `&a[i]` of a fixed array (plan item 53, 2026-12-09): register blocks,
# arrays inline in struct fields (tagged ascending words), nested arrays,
# `str` elements (a shared `&str` is the view), through `&[T; N]`/`&[T; N]!`.
ELEMENT_REFS = r"""import std.io;
struct H { arr: [i32; 3], names: [str; 2], grid: [[i32; 2]; 2] }
fn show(r: &i32) i32 { ret *r; }
fn showv(r: &str) usize { ret r.len(); }
fn shows(r: &String) usize { ret r.len(); }
fn bump(r: &i32!) void { *r = *r + 10; }
fn setv(r: &str!) void { *r = "replaced value"; }
fn via(a: &[i32; 3], i: usize) i32 { ret show(&a[i]); }
fn set(a: &[i32; 3]!, i: usize) void { bump(&a[i]!); }
fn row(g: &[i32; 2]) i32 { ret g[0] + g[1]; }
fn main() i32 {
    var a: [i32; 3] = [1, 2, 3];
    var i: usize = 2;
    io.println("{show(&a[0])} {show(&a[i])}");
    bump(&a[1]!);
    const s = String.from("hello world, owned string");
    var views: [str; 2] = [s.as_str(), "xy"];
    setv(&views[1]!);
    const strs: [String; 2] = [String.from("abc"), String.from("defgh")];
    var h = H { arr: [7, 8, 9], names: ["n1", "name2"], grid: [[1, 2], [3, 4]] };
    bump(&h.arr[0]!);
    setv(&h.names[0]!);
    set(&a!, 0);
    const grid: [[i32; 2]; 2] = [[1, 2], [3, 4]];
    io.println("{a[0]} {a[1]} {showv(&views[0])} {views[1]}");
    io.println("{shows(&strs[1])} {show(&h.arr[2])} {h.arr[0]} {h.names[0]}");
    io.println("{showv(&h.names[1])} {via(&a, 2)} {show(&grid[1][0])}");
    io.println("{row(&grid[1])} {show(&h.grid[1][1])} {row(&h.grid[0])}");
    const r = &a[2];
    io.println("{*r}");
    ret 0;
}
"""
ELEMENT_REFS_OUT = "1 3\n11 12 25 replaced value\n5 9 17 replaced value\n5 3 3\n7 4 3\n3\n"
# Struct fields holding fixed arrays of owning elements inline (plan C1):
# drops, element and whole-field replacement, field moves, nested and enum
# payload arrays, containers, closures, conditional moves.
OWNED_FIELDS = r"""import std.io.println;
struct Names { id: i32, names: [String; 2], tail: i32 }
fn make(a: str, b: str) Names { ret Names { id: 1, names: [a.to_string(), b.to_string()], tail: 9 }; }
fn consume(n: Names) i32 { ret n.id + n.tail; }
fn main() i32 {
    const n = make("a", "b");
    println("{} {} {} {}", n.id, n.names[0], n.names[1], n.tail);
    var m = make("c", "d");
    m.names[0] = "x".to_string();
    m.names = ["y".to_string(), "z".to_string()];
    println("{} {}", m.names[0], m.names[1]);
    const moved = m;
    println("{}", consume(moved));
    const k = make("p", "q");
    const arr = k.names;
    println("{}", arr[1]);
    0
}
"""
OWNED_FIELDS_OUT = "1 a b 9\ny z\n10\nq\n"
OWNED_FIELDS_WIDE = r"""import std.io.println;
struct Names { id: i32, names: [String; 2] }
struct Outer { tag: String, inner: Names, more: [Names; 2] }
enum E { Two([String; 2]), None2 }
impl Names {
    fn first(self: &Names) str { ret self.names[0].as_str(); }
    fn shout(self: &Names!) { self.names[1].push_str("!"); }
}
fn mk(a: str) Names { ret Names { id: 1, names: [a.to_string(), "z".to_string()] }; }
fn pick(c: bool) i32 {
    const n = mk("c");
    if c { const t = n; ret t.id; }
    ret 0;
}
fn main() i32 {
    var n = mk("a");
    n.shout();
    println("{} {}", n.first(), n.names[1]);
    const o = Outer { tag: "t".to_string(), inner: mk("i"), more: [mk("m0"), mk("m1")] };
    println("{} {} {}", o.tag, o.inner.names[0], o.more[1].names[0]);
    const e = E.Two(["p".to_string(), "q".to_string()]);
    match e { E.Two(a): println("{}", a[1]), E.None2: println("none") };
    const opt: Option[Names] = Some(mk("o"));
    match opt { Some(v): println("{}", v.names[0]), None: println("-") };
    var arr: Array[Names] = Array.new();
    arr.push(mk("x"));
    arr.push(mk("y"));
    println("{}", arr.len());
    const f = || n.names[0].len();
    println("{}", f());
    println("{} {}", pick(true), pick(false));
    const r = &o.more[0];
    println("{}", r.names[1]);
    0
}
"""
OWNED_FIELDS_WIDE_OUT = "a z!\nt i m1\nq\no\n2\n1\n1 0\nz\n"
OWNED_FIELD_ERRORS = {
    "cannot move this element out of a fixed array": "const s = n.names[0];",
    "use of moved field `n.names`": "const a = n.names;\n    println(\"{}\", n.names[0]);",
    "cannot move `n` while it is shared-borrowed": "const r = &n.names[0];\n    const m = n;\n    println(\"{}\", r.len());",
}
OWNED_FIELD_ERROR_TEMPLATE = """import std.io.println;
struct Names { id: i32, names: [String; 2] }
fn main() i32 {
    const n = Names { id: 1, names: ["a".to_string(), "b".to_string()] };
    BODY
    0
}
"""
# Loans of distinct constant-index elements of a local fixed array are
# disjoint (plan C2): `&a[0]!` with `&a[1]!`, writes to other elements,
# element fields of struct fields, nested rows, closures holding one element.
ELEMENT_LOANS = r"""import std.io.println;
fn bump(a: &i32!, b: &i32!) { *a = *a + 1; *b = *b + 2; }
fn main() i32 {
    var a: [i32; 3] = [1, 2, 3];
    const p = &a[0]!;
    const q = &a[1]!;
    *p = 10;
    *q = 20;
    bump(&a[0]!, &a[2]!);
    a[1] = a[1] + 1;
    const r = &a[0]!;
    a[2] = 5;
    *r = *r + 1;
    println("{} {} {}", a[0], a[1], a[2]);
    0
}
"""
ELEMENT_LOANS_OUT = "12 21 5\n"
ELEMENT_LOANS_MORE = r"""import std.io.println;
struct S { arr: [i32; 2], n: i32 }
fn main() i32 {
    var s = S { arr: [1, 2], n: 3 };
    const p = &s.arr[0]!;
    s.n = 4;
    *p = 7;
    var names: [String; 3] = ["a".to_string(), "b".to_string(), "c".to_string()];
    const r = &names[0];
    names[1].push_str("!");
    names[2] = "z".to_string();
    println("{} {} {} {} {}", s.arr[0], s.n, r, names[1], names[2]);
    var m: [[i32; 2]; 2] = [[1, 2], [3, 4]];
    const q = &m[0][1]!;
    m[1][0] = 30;
    *q = 20;
    println("{} {}", m[0][1], m[1][0]);
    0
}
"""
ELEMENT_LOANS_MORE_OUT = "7 4 a b! z\n20 30\n"
ELEMENT_LOANS_CLOSURE = r"""import std.io.println;
fn main() i32 {
    var a: [i32; 2] = [1, 2];
    const p = &a[0]!;
    const f = || *p + 1;
    a[1] = 5;
    println("{} {}", f(), a[1]);
    const r = &a[1];
    a[0] = 9;
    println("{} {}", *r, a[0]);
    0
}
"""
ELEMENT_LOANS_CLOSURE_OUT = "2 5\n5 9\n"
# The same element, a computed index, the whole array, or another element
# of the same struct field or row still conflict.
ELEMENT_LOAN_ERRORS = {
    "same_index": ("const p = &a[0]!; const q = &a[0]!; *p = 1; *q = 2;", "cannot exclusively borrow `a` while it is already borrowed"),
    "computed_index": ("const p = &a[0]!; const q = &a[i]!; *p = 1; *q = 2;", "cannot exclusively borrow `a` while it is already borrowed"),
    "write_same": ("const p = &a[0]!; a[0] = 5; *p = 1;", "cannot mutate `a` while it is exclusively borrowed"),
    "move_whole": ("const p = &a[0]!; const b = take(a); *p = b;", "cannot use `a` while it is exclusively borrowed"),
    "shared_write": ("const s = &a[2]; a[2] = 7; const x = *s; i = x as usize;", "cannot mutate `a` while it is shared-borrowed"),
    "element_then_whole": ("const p = &a[0]!; const q = &a!; *p = 1; q[1] = 2;", "cannot exclusively borrow `a` while it is already borrowed"),
    "same_row": ("var m: [[i32; 2]; 2] = [[1, 2], [3, 4]]; const p = &m[0][0]!; const q = &m[0][1]!; *p = 9; *q = 8;", "cannot exclusively borrow `m` while it is already borrowed"),
}
ELEMENT_LOAN_ERROR_TEMPLATE = "fn take(a: [i32; 3]) i32 { ret a[0]; }\nfn main() i32 {\n    var a: [i32; 3] = [1, 2, 3];\n    var i: usize = 1;\n    BODY\n    0\n}\n"
REF_RESULT = r"""struct Tok { id: i32 }
fn pick(a: &[Tok; 2]) &[Tok; 2] { ret a; }
fn take(t: Tok) i32 { ret t.id; }
fn main() i32 { const arr = [Tok { id: 1 }, Tok { id: 2 }]; ret take(pick(&arr)[0]); }
"""
# Plan C29 (2026-12-14): elements of a fixed array reached through a
# reference. `(*r)[i] = v` and nested `r[i][j] = v` wrote a register copy,
# nested reads indexed the wrong slots, and multi-word elements (`str`,
# rows) were read and written one word at the wrong place (a SIGSEGV).
REFERENCED = r"""import std.io.println;
struct T { k: i64, s: [str; 2], m: [[i32; 2]; 2] }
fn set(c: &[[i32; 3]; 2]!, i: usize) void { c[i][2] += 10; (*c)[0][i]++; }
fn put(c: &[str; 2]!) void { c[1] = "new"; }
fn rows(c: &[[i32; 2]; 2]!) void { c[0] = [8, 9]; (*c)[1][1] = 40; }
fn read(c: &[[i32; 2]; 2]) i32 { ret c[1][0] * 10 + (*c)[0][1]; }
fn via(r: &[&[i32; 2]; 2]) i32 { ret r[1][0]; }
fn write(r: &[&[i32; 2]!; 2]!) void { r[1][0] = 55; }
fn id(c: &[Array[i32]; 2], n: &i64!) &[Array[i32]; 2] { *n = *n + 1; ret c; }
// Plan C31: a loop over a reference walks the referent (it crashed or ran
// no iterations).
fn walk(a: &[i64; 2], s: &[str; 2], m: &[[i32; 2]; 2]) i64 {
    var t: i64 = 0;
    for i, x : a { t += x * (i as i64 + 1); }
    for w : s { t += w.len() as i64 * 100; }
    for row : m { t += (row[0] + row[1]) as i64 * 1000; }
    ret t;
}
fn main() i32 {
    var a: [i32; 2] = [1, 2];
    const c = &a!;
    (*c)[1] = 7;
    (*c)[0] += 4;
    println("{} {}", a[0], a[1]);
    var m: [[i32; 3]; 2] = [[1, 2, 3], [4, 5, 6]];
    set(&m!, 1);
    println("{} {}", m[1][2], m[0][1]);
    const n: [[i32; 2]; 2] = [[1, 2], [3, 4]];
    const r = &n;
    var i: usize = 1;
    const row = r[1];
    println("{} {} {} {} {}", r[1][0], r[i][i], (*r)[i][0], row[0], row[1]);
    const ss: [[str; 2]; 2] = [["a", "b"], ["c", "d"]];
    const rs = &ss;
    println("{} {}", rs[1][0], (*rs)[0][1]);
    var t = T { k: 5, s: ["x", "y"], m: [[1, 2], [3, 4]] };
    put(&t.s!);
    rows(&t.m!);
    println("{} {} {} {} {} {}", t.s[1], t.s[0], t.k, t.m[0][1], t.m[1][1], read(&t.m));
    // Review: a chain stops at an element that is itself a reference, and
    // the root is evaluated once.
    var p: [i32; 2] = [1, 2];
    var q: [i32; 2] = [3, 4];
    const refs = [&p, &q];
    println("{} {}", via(&refs), refs[1][1]);
    var muts = [&p!, &q!];
    write(&muts!);
    println("{}", (*muts[1])[0]);
    const xs: Array[i32] = Array.new();
    var ys: Array[i32] = Array.new();
    ys.push(20);
    const arrs = [xs, ys];
    var calls: i64 = 0;
    const v = id(&arrs, &calls!)[1][0];
    println("{} {}", v, calls);
    const nums: [i64; 2] = [1, 3];
    const local = &nums;
    var sum: i64 = 0;
    for x : local { sum += x; }
    println("{} {}", walk(&nums, &t.s, &t.m), sum);
    0
}
"""
REFERENCED_OUT = "5 7\n16 3\n3 4 3 3 4\nc b\nnew x 5 9 40 39\n3 4\n55\n20 1\n60407 4\n"
# Plan C32: zero-length fixed arrays (`[]` has no slots; they failed with
# "cannot resolve the value layout" or a QZI `Lea` without block metadata).
EMPTY = r"""import std.io.println;
@derive(Copy)
struct P { a: i64, b: i64 }
struct S { a: [i64; 0], k: i64 }
fn count(a: [P; 0]) usize { ret a.len(); }
fn walk(a: &[i64; 0]) usize { var n: usize = 0; for x : a { n += 1; } ret n; }
fn view(s: [i64]) usize { ret s.len(); }
fn make() [i64; 0] { ret []; }
fn main() i32 {
    const a: [i64; 0] = [];
    const ps: [P; 0] = [];
    const copy = ps;
    const s = S { a: [], k: 2 };
    const rows: [[i64; 0]; 3] = [[], [], []];
    const o: Option[[i64; 0]] = Some([]);
    for x : a { println("{}", x); }
    for r : rows { println("{}", r.len()); }
    println("{} {} {} {} {} {}", a.len(), count(ps), count(copy), s.k, walk(&a), view(&a));
    println("{} {} {}", make().len(), a[0:0].len(), match o { Some(e): e.len(), None: 9 });
    0
}
"""
EMPTY_OUT = "0\n0\n0\n0 0 0 2 0 0\n0 0 0\n"
# Plan C24: elements whose destructor is a generic `free` specialization
# (`Box[String]`) were released with the unspecialized template, leaking the
# strings (locals, inline fields, nested arrays, parameters).
BOXES = r"""import std.io.println;
struct H { k: i64, bs: [Box[String]; 2] }
fn take(a: [Box[String]; 2]) usize { ret a.len(); }
fn main() i32 {
    const a: [Box[String]; 2] = [Box.new(String.from("x")), Box.new(String.from("y"))];
    const h = H { k: 1, bs: [Box.new(String.from("p")), Box.new(String.from("q"))] };
    const n: [[Box[String]; 1]; 2] = [[Box.new(String.from("r"))], [Box.new(String.from("s"))]];
    println("{} {} {} {}", a.len(), h.k, n.len(), take([Box.new(String.from("t")), Box.new(String.from("u"))]));
    0
}
"""
BOXES_OUT = "2 1 2 2\n"
# A view of the selected element of a fixed-array temporary would outlive
# it (review 2026-12-08: use after free once the element was destroyed).
TEMP_VIEWS = {
    "bind": "fn mks() [String; 2] { ret [String.from(\"aa\"), String.from(\"bb\")]; }\nfn main() i32 { const t: str = mks()[1].as_str(); ret t.len() as i32; }\n",
    "nested": "fn mkn() [[String; 1]; 2] { ret [[String.from(\"a\")], [String.from(\"b\")]]; }\nfn main() i32 { var i: usize = 1; const t: str = mkn()[i][0].as_str(); ret t.len() as i32; }\n",
    "push": "fn mks() [String; 2] { ret [String.from(\"aa\"), String.from(\"bb\")]; }\nfn main() i32 { var a: Array[str] = Array.new(); a.push(mks()[1].as_str()); ret a.len() as i32; }\n",
    "field": "struct W { s: str }\nfn mks() [String; 2] { ret [String.from(\"aa\"), String.from(\"bb\")]; }\nfn main() i32 { var i: usize = 0; const w = W { s: mks()[i].as_str() }; ret w.s.len() as i32; }\n",
}


def run(command, cwd, expected=0):
    result = subprocess.run(command, cwd=cwd, text=True, capture_output=True, timeout=600)
    assert result.returncode == expected, (command, result.stdout + result.stderr)
    return result.stdout + result.stderr


def project(root, name, source, libc):
    path = root / name
    (path / "src").mkdir(parents=True)
    manifest = f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n'
    if libc:
        manifest += '[target.x86_64-linux.link]\nlibc = true\n'
    (path / "quazi.toml").write_text(manifest)
    (path / "src/main.qz").write_text(source)
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/debug/qz"))
    parser.add_argument("--valgrind", type=Path, help="valgrind executable (memcheck run)")
    args = parser.parse_args()
    qz = str(args.qz.resolve())
    common = ["--no-incremental", "--no-color", "--silent"]
    with tempfile.TemporaryDirectory(prefix="quazi-fixed-arrays-") as directory:
        root = Path(directory)
        for name, source, expected in (("nested", NESTED, NESTED_OUT), ("view_elements", VIEW_ELEMENTS, VIEW_ELEMENTS_OUT), ("owned", OWNED, OWNED_OUT),
                                       ("fields", FIELDS, FIELDS_OUT),
                                       ("variadic", VARIADIC, VARIADIC_OUT),
                                       ("enums", ENUMS, ENUMS_OUT),
                                       ("temporaries", TEMPORARIES, TEMPORARIES_OUT),
                                       ("element_refs", ELEMENT_REFS, ELEMENT_REFS_OUT),
                                       ("owned_fields", OWNED_FIELDS, OWNED_FIELDS_OUT),
                                       ("owned_fields_wide", OWNED_FIELDS_WIDE, OWNED_FIELDS_WIDE_OUT),
                                       ("element_loans", ELEMENT_LOANS, ELEMENT_LOANS_OUT),
                                       ("element_loans_more", ELEMENT_LOANS_MORE, ELEMENT_LOANS_MORE_OUT),
                                       ("element_loans_closure", ELEMENT_LOANS_CLOSURE, ELEMENT_LOANS_CLOSURE_OUT),
                                       ("referenced", REFERENCED, REFERENCED_OUT),
                                       ("empty", EMPTY, EMPTY_OUT),
                                       ("boxes", BOXES, BOXES_OUT)):
            path = project(root, name, source, bool(args.valgrind))
            run([qz, "build", *common, "-o", str(path / "native")], path)
            assert run([str(path / "native")], path) == expected, name
            run([qz, "build", *common, "-i", "-o", str(path / "program.qzi")], path)
            run([qz, "build", str(path / "program.qzi"), *common, "-o", str(path / "portable")], path)
            assert run([str(path / "portable")], path) == expected, name
            if args.valgrind:
                run([str(args.valgrind), "--leak-check=full", "--errors-for-leak-kinds=definite",
                     "--error-exitcode=9", str(path / "native")], path)
        for index, (message, body) in enumerate(OWNED_FIELD_ERRORS.items()):
            path = project(root, f"owned_field_error_{index}", OWNED_FIELD_ERROR_TEMPLATE.replace("BODY", body), False)
            output = run([qz, "check"], path, expected=1)
            assert message in output, (message, output)
        for name, (body, message) in ELEMENT_LOAN_ERRORS.items():
            path = project(root, f"element_loan_{name}", ELEMENT_LOAN_ERROR_TEMPLATE.replace("BODY", body), False)
            output = run([qz, "check"], path, expected=1)
            assert message in output, (name, output)
        path = project(root, "ref_result", REF_RESULT, False)
        output = run([qz, "check"], path, expected=1)
        assert "cannot move an element out of a" in output, output
        for name, source in NON_LOCAL_ELEMENT_WRITES.items():
            path = project(root, f"non_local_{name}", source, False)
            output = run([qz, "build", "--silent", "--no-incremental", "-o", str(path / "a.out")], path, expected=1)
            assert "not a local variable" in output, (name, output)
        for name, source in TEMP_VIEWS.items():
            path = project(root, f"temp_view_{name}", source, False)
            output = run([qz, "check"], path, expected=1)
            assert "temporary owner" in output, (name, output)
        path = project(root, "iterate", ITERATE, False)
        output = run([qz, "check"], path, expected=1)
        assert "cannot iterate over a fixed array of `P` by value" in output, output
        # A local array lives in a register block, not laid out in memory.
        path = project(root, "raw", "fn main() i32 { var z: [i32; 4] = [1, 2, 3, 4]; const q: *[i32; 4] = &z; ret 0; }\n", False)
        output = run([qz, "check"], path, expected=1)
        assert "a raw pointer cannot point at a local `[i32; 4]`" in output, output
    checked = ", valgrind clean" if args.valgrind else ""
    print("PASS fixed arrays: nested layout and indexing, owned literal elements, "
          f"destruction, owning by-value iteration rejected, temporaries (nested, `?`, moved-out elements; reference results and views of the selected element rejected), inline array fields (also of owning elements), disjoint loans of constant-index elements, multi-slot variadics and loops, elements through references (nested, `(*r)[i]`, multi-word), zero-length arrays, elements with specialized `free` (`Box[String]`), enum payloads, fn-value calls, raw derefs, `len()`, raw pointers to local arrays rejected; native and QZI{checked}")


if __name__ == "__main__":
    main()
