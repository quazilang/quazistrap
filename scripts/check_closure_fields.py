#!/usr/bin/env python3
"""Check plan item 39: struct fields and enum payloads hold closures. The
aggregate owns the closure and destroys its captures exactly once (scope
end, reassignment, by-value parameters, moves out, `free` hooks, consumed
enum payloads); a field callee `(c.f)()` borrows the field. A closure field
capturing a borrow keeps the referent borrowed and cannot escape it, and
closures inside generic containers stay rejected."""

import argparse
import subprocess
import tempfile
from pathlib import Path

VALID = r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
struct C { f: fn() i32 }
struct G[T] { v: T }
struct H { f: fn() i32 }
impl H { fn free(self: H) void { println("hook {(self.f)()}"); } }
enum E { F(fn() i32), N }
fn make(t: Tok) fn() i32 { ret || t.id; }
fn mkc(id: i32) C { ret C { f: make(Tok { id: id }) }; }
fn use_c(c: C) i32 { ret (c.f)(); }
fn main() i32 {
    println("a");
    println("b");
    println("use {use_c(mkc(3))}");
    println("c");
    if true { const c = mkc(4); var d = c; d.f = make(Tok { id: 5 }); println("d {(d.f)()}"); }
    println("d");
    if true { var c = mkc(6); const g = c.f; c.f = make(Tok { id: 7 }); println("moved {g()} {(c.f)()}"); }
    println("e");
    if true { const h = H { f: make(Tok { id: 8 }) }; }
    println("f");
    if true { const e = E.F(make(Tok { id: 9 })); match e { E.F(g): println("e {g()}"), E.N: println("n") }; }
    println("g");
    if true { const c = C { f: make(Tok { id: 10 }) }; println("call {(c.f)()}"); println("again {(c.f)()}"); }
    println("h");
    ret 0;
}
"""
EXPECTED = """a
b
drop 3
use 3
c
drop 4
d 5
drop 5
d
moved 6 7
drop 6
drop 7
e
hook 8
drop 8
f
e 9
drop 9
g
call 10
again 10
drop 10
h
"""
GENERIC = r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
struct G[T] { v: T }
fn make(t: Tok) fn() i32 { ret || t.id; }
fn main() i32 {
    if true { const o: Option[fn() i32] = Some(make(Tok { id: 1 })); println("opt"); }
    println("a");
    if true { const o: Option[fn() i32] = Some(make(Tok { id: 2 })); match o { Some(f): println("m {f()}"), None: println("n") }; }
    println("b");
    if true { const g = G { v: make(Tok { id: 3 }) }; println("g {(g.v)()}"); }
    println("c");
    println("d");
    println("e");
    ret 0;
}
"""
GENERIC_EXPECTED = "opt\ndrop 1\na\nm 2\ndrop 2\nb\ng 3\ndrop 3\nc\nd\ne\n"
VEC = r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn make(t: Tok) fn() i32 { ret || t.id; }
fn main() i32 {
    if true { var a: Array[fn() i32] = Array.new(); a.push(make(Tok { id: 1 })); a.push(make(Tok { id: 2 })); println("len {a.len()}"); }
    println("a");
    if true { var a: Array[fn() i32] = Array.new(); a.push(make(Tok { id: 3 })); a.push(make(Tok { id: 4 })); const f = a.remove(0); println("rm {f()} {a.len()}"); a.push(make(Tok { id: 5 })); println("len {a.len()}"); }
    println("b");
    ret 0;
}
"""
VEC_EXPECTED = "len 2\ndrop 2\ndrop 1\na\nrm 3 1\nlen 2\ndrop 3\ndrop 5\ndrop 4\nb\n"
THROUGH = r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn make(t: Tok) fn() i32 { ret || t.id; }
fn call(f: &fn() i32) i32 { ret (*f)(); }
fn main() i32 {
    if true { const f = make(Tok { id: 1 }); const r = &f; println("a {(*r)()} {(*r)()} {call(&f)}"); }
    println("x");
    if true { var a: Array[fn() i32] = Array.new(); a.push(make(Tok { id: 2 })); const r = a.get_ref(0); println("b {(*r)()}"); println("len {a.len()}"); }
    println("y");
    ret 0;
}
"""
THROUGH_EXPECTED = "a 1 1 1\ndrop 1\nx\nb 2\nlen 1\ndrop 2\ny\n"
FIXED = r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn make(t: Tok) fn() i32 { ret || t.id; }
fn main() i32 {
    if true { const a: [fn() i32; 2] = [make(Tok { id: 1 }), make(Tok { id: 2 })]; println("a {(a[0])()} {(a[1])()}"); }
    println("x");
    println("y");
    if true { var a: [fn() i32; 2] = [make(Tok { id: 3 }), make(Tok { id: 4 })]; a[0] = make(Tok { id: 5 }); println("r {(a[0])()}"); }
    println("z");
    ret 0;
}
"""
FIXED_EXPECTED = "a 1 2\ndrop 1\ndrop 2\nx\ny\ndrop 3\nr 5\ndrop 5\ndrop 4\nz\n"
# `a[i] = value` destroys the replaced element (it leaked before).
REPLACE = r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn set(a: &[Tok; 2]!, i: usize, id: i32) void { a[i] = Tok { id: id }; }
fn main() i32 {
    if true { var a: [Tok; 2] = [Tok { id: 1 }, Tok { id: 2 }]; var i: usize = 1; a[i] = Tok { id: 3 }; println("dyn"); set(&a!, 0, 4); println("param"); }
    println("end");
    if true { var s: [String; 2] = [String.from("a"), String.from("b")]; var k: i32 = 0; for k < 1000 { s[1] = String.from("xyzxyzxyzxyzxyzxyzxyzxyzxyzxyz"); k += 1; } println("{s[0]} {s[1]}"); }
    ret 0;
}
"""
REPLACE_EXPECTED = "drop 2\ndyn\ndrop 1\nparam\ndrop 4\ndrop 3\nend\na xyzxyzxyzxyzxyzxyzxyzxyzxyzxyz\n"
# `*p = value` through `&T!` destroys the replaced value (it leaked before).
DEREF = r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
struct H { t: Tok }
fn set(p: &Tok!, id: i32) void { *p = Tok { id: id }; }
fn setf(h: &H!, id: i32) void { h.t = Tok { id: id }; }
fn main() i32 {
    if true { var t = Tok { id: 1 }; set(&t!, 2); println("set {t.id}"); }
    println("a");
    if true { var h = H { t: Tok { id: 3 } }; setf(&h!, 4); println("setf {h.t.id}"); }
    println("b");
    if true { var s = String.from("x"); const p = &s!; var k: i32 = 0; for k < 1000 { *p = String.from("yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy"); k += 1; } println("{s.len()}"); }
    ret 0;
}
"""
DEREF_EXPECTED = "drop 1\nset 2\ndrop 2\na\ndrop 3\nsetf 4\ndrop 4\nb\n42\n"
# `remove` moves out any owned element (a struct holding a closure, an
# `Option[fn]`), borrowing what the elements borrow, not the container.
REMOVE = r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn make(t: Tok) fn() i32 { ret || t.id; }
struct C { f: fn() i32 }
fn main() i32 {
    var a: Array[C] = Array.new(); a.push(C { f: make(Tok { id: 1 }) }); const c = a.remove(0); println("c {(c.f)()} {a.len()}");
    var o: Array[Option[fn() i32]] = Array.new(); o.push(Some(make(Tok { id: 2 }))); const x = o.remove(0); println("o {o.len()}");
    ret 0;
}
"""
REMOVE_EXPECTED = "c 1 0\no 0\ndrop 2\ndrop 1\n"
# Indexing a fixed-array temporary destroys the other elements (plan item
# 43); the selected one moves out or is destroyed when discarded or called.
TEMPARRAY = r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn make(t: Tok) fn() i32 { ret || t.id; }
fn mkarr() [fn() i32; 3] { ret [make(Tok { id: 1 }), make(Tok { id: 2 }), make(Tok { id: 3 })]; }
fn mkt() [Tok; 3] { ret [Tok { id: 4 }, Tok { id: 5 }, Tok { id: 6 }]; }
fn mks() [String; 3] { ret [String.from("aa"), String.from("bbb"), String.from("c")]; }
fn take(t: Tok) i32 { ret t.id; }
fn main() i32 {
    mkarr()[0];
    println("a");
    println("{mkarr()[1]()}");
    println("b");
    var i: usize = 2;
    const t = mkt()[i].id;
    println("t {t}");
    mkt()[1];
    println("c");
    const x = mkt()[0];
    println("x {x.id} {take(mkt()[i])}");
    println("{mks()[i]} {mks()[1].len()}");
    println("end");
    ret 0;
}
"""
TEMPARRAY_EXPECTED = ("drop 2\ndrop 3\ndrop 1\na\ndrop 1\ndrop 3\ndrop 2\n2\nb\ndrop 4\ndrop 5\ndrop 6\nt 6\n"
                      "drop 4\ndrop 6\ndrop 5\nc\ndrop 5\ndrop 6\ndrop 4\ndrop 5\ndrop 6\nx 4 6\nc 3\nend\ndrop 4\n")
PASSED = r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn make(t: Tok) fn() i32 { ret || t.id; }
fn mk(id: i32) Option[fn() i32] { ret Some(make(Tok { id: id })); }
fn run(o: Option[fn() i32]) i32 { ret match o { Some(f): f(), None: 0 }; }
fn ident[T](v: T) T { ret v; }
fn main() i32 { println("run {run(mk(1))}"); const f = ident(make(Tok { id: 2 })); println("id {f()}"); ret 0; }
"""
PASSED_EXPECTED = "drop 1\nrun 1\nid 2\ndrop 2\n"
# Review of 2026-12-07: fields reached through references and temporaries
# are destroyed by their owner only; fields of fixed-array elements are
# replaced like any field.
REVIEW = {
    "callee_through_accessor": (r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn make(t: Tok) fn() i32 { ret || t.id; }
struct C { f: fn() i32, g: fn() i32 }
fn mc(i: i32) C { ret C { f: make(Tok { id: i }), g: make(Tok { id: i + 100 }) }; }
fn main() void {
  var a: Array[C] = Array.new();
  a.push(mc(1));
  println("{(a.get_ref(0).g)()}");
  println("{(a.get_ref(0).g)()}");
  const r = a.get_ref(0);
  println("{(r.f)()}");
  println("{(r.f)()}");
  const c = mc(5);
  const rc = &c;
  println("{(rc.f)()}");
  println("end");
}
""", '101\n101\n1\n1\n5\nend\ndrop 105\ndrop 5\ndrop 101\ndrop 1\n'),
    "callee_through_reference_result": (r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn make(t: Tok) fn() i32 { ret || t.id; }
struct C { f: fn() i32, g: fn() i32 }
fn get(c: &C) &C { ret c; }
fn main() void {
  const c = C { f: make(Tok { id: 1 }), g: make(Tok { id: 2 }) };
  println("{(get(&c).f)()}");
  println("mid");
  get(&c).g;
  println("end");
}
""", '1\nmid\nend\ndrop 2\ndrop 1\n'),
    "discarded_temporary_field": (r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn make(t: Tok) fn() i32 { ret || t.id; }
struct C { f: fn() i32, g: fn() i32 }
struct T2 { a: Tok, b: Tok }
fn mkc() C { ret C { f: make(Tok { id: 1 }), g: make(Tok { id: 2 }) }; }
fn mk2() T2 { ret T2 { a: Tok { id: 3 }, b: Tok { id: 4 } }; }
fn main() void {
  mkc().f;
  println("a");
  // Plan C20i: `b` moves out; the projection destroys `a` first.
  mk2().b;
  println("b");
}
""", 'drop 2\ndrop 1\na\ndrop 3\ndrop 4\nb\n'),
    "temporary_field_callee": (r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn make(t: Tok) fn() i32 { ret || t.id; }
struct C { f: fn() i32, g: fn() i32 }
struct G[T] { v: T }
fn mkc() C { ret C { f: make(Tok { id: 1 }), g: make(Tok { id: 2 }) }; }
fn mko() Option[fn() i32] { ret Some(make(Tok { id: 5 })); }
fn mkg() G[fn() i32] { ret G { v: make(Tok { id: 6 }) }; }
fn main() void {
  println("{(mkc().f)()}");
  println("a");
  (mkg().v)();
  println("b");
  mkg().v;
  println("c");
}
""", '1\ndrop 2\ndrop 1\na\ndrop 6\nb\ndrop 6\nc\n'),
    "element_field_replace": (r"""import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
fn make(t: Tok) fn() i32 { ret || t.id; }
struct C { f: fn() i32, g: fn() i32 }
struct T2 { t: Tok }
fn main() void {
  var x: [C; 1] = [C { f: make(Tok { id: 5 }), g: make(Tok { id: 6 }) }];
  x[0].f = make(Tok { id: 7 });
  println("mid");
  var y: [T2; 1] = [T2 { t: Tok { id: 1 } }];
  y[0].t = Tok { id: 2 };
  println("end");
}
""", 'drop 5\nmid\ndrop 1\nend\ndrop 2\ndrop 6\ndrop 7\n'),
}
REJECTED = {
    "borrow": ("struct C { f: fn() i32 }\nfn main() i32 { var x: i32 = 1; const r = &x; const c = C { f: || *r }; x = 2; ret (c.f)(); }\n",
               "while it is shared-borrowed"),
    "generic_borrow": ("fn main() i32 { var x: i32 = 1; const r = &x; const o: Option[fn() i32] = Some(|| *r); x = 2; ret match o { Some(f): f(), None: 0 }; }\n",
                       "while it is shared-borrowed"),
    "through_removed": ("fn one() i32 { ret 1; }\nfn main() i32 { var a: Array[fn() i32] = Array.new(); a.push(one); const r = a.get_ref(0); const g = a.remove(0); ret (*r)(); }\n",
                        "while it is shared-borrowed"),
    "through_materialize": ("fn main() i32 { const f = || 3; const r = &f; const g = *r; ret g(); }\n",
                            "cannot copy `fn() i32` out of a reference"),
    "removed_view": ("struct H { v: str }\nfn main() i32 { var s = String.from(\"hello\"); var a: Array[H] = Array.new(); a.push(H { v: s.as_str() }); const h = a.remove(0); s.push_str(\"zz\"); ret h.v.len() as i32; }\n",
                     "while it is shared-borrowed"),
    "escape": ("struct C { f: fn() i32 }\nfn mk() C { const x: i32 = 1; const r = &x; ret C { f: || *r }; }\nfn main() i32 { const c = mk(); ret (c.f)(); }\n",
               "does not outlive this function"),
    # A `&fn() i32` field borrows the closure (D-038 item 8, 2026-12-09).
    "ref_field": ("struct C { f: &fn() i32 }\nfn main() i32 { const z: fn() i32 = || 0; var c = C { f: &z }; if true { const g: fn() i32 = || 3; c = C { f: &g }; } ret (*c.f)(); }\n",
                  "would outlive its owner `g`"),
    "vec_borrow": ("fn main() i32 { var x: i32 = 1; var a: Array[fn() i32] = Array.new(); if true { const r = &x; a.push(|| *r); } const f = a.remove(0); x = 3; ret f(); }\n",
                   "while it is shared-borrowed"),
    "vec_index": ("fn one() i32 { ret 1; }\nfn main() i32 { var a: Array[fn() i32] = Array.new(); a.push(one); const f = a[0]; ret f(); }\n",
                  "cannot read an owned contiguous-container element by value"),
}


def project(root, name, source):
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n')
    (path / "src/main.qz").write_text(source)
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-closure-fields-") as directory:
        root = Path(directory)
        valid = project(root, "valid", VALID)
        result = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=valid,
                                text=True, capture_output=True, timeout=600)
        assert result.returncode == 0, result.stdout + result.stderr
        assert result.stdout == EXPECTED, result.stdout
        # Plan item 41: generic holders (`Option[fn() T]`, `G[fn() T]`),
        # parameters, results and generic type arguments own closures.
        for name, source, expected in (("generic", GENERIC, GENERIC_EXPECTED), ("passed", PASSED, PASSED_EXPECTED), ("vec", VEC, VEC_EXPECTED), ("through", THROUGH, THROUGH_EXPECTED),
                                       ("fixed", FIXED, FIXED_EXPECTED), ("replace", REPLACE, REPLACE_EXPECTED), ("deref", DEREF, DEREF_EXPECTED), ("remove", REMOVE, REMOVE_EXPECTED), ("temporary_array", TEMPARRAY, TEMPARRAY_EXPECTED)):
            path = project(root, name, source)
            result = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=path,
                                    text=True, capture_output=True, timeout=600)
            assert result.returncode == 0 and result.stdout == expected, (name, result.stdout + result.stderr)
        for name, (source, expected) in REVIEW.items():
            path = project(root, name, source)
            result = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=path,
                                    text=True, capture_output=True, timeout=600)
            assert result.returncode == 0 and result.stdout == expected, (name, result.stdout + result.stderr)
        # A whole row of a nested fixed array cannot be assigned yet (it
        # was miscompiled into the wrong slots).
        row = project(root, "row", "fn main() i32 { var a: [[i32; 2]; 2] = [[1, 2], [3, 4]]; a[1] = [6, 7]; ret a[1][0]; }\n")
        build = subprocess.run([qz, "build", "--silent", "--no-incremental"], cwd=row, text=True,
                               capture_output=True, timeout=600)
        assert build.returncode != 0 and "nested fixed-array row" in build.stdout + build.stderr, build.stdout + build.stderr
        for name, (source, message) in REJECTED.items():
            path = project(root, name, source)
            check = subprocess.run([qz, "check", "--no-color"], cwd=path, text=True,
                                   capture_output=True, timeout=600)
            output = check.stdout + check.stderr
            assert check.returncode != 0 and message in output, (name, output)
    print(f"PASS closure fields: closures in struct fields, enum payloads and generic holders, Array and fixed arrays destroyed exactly once; "
          f"{len(REJECTED)} unsafe or unsupported programs rejected")


if __name__ == "__main__":
    main()
