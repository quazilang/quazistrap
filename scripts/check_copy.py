#!/usr/bin/env python3
"""Check `Copy` (D-025): generic parameters move unless `T: Copy`;
`@derive(Copy)` structs (also generic and nested) are duplicated wherever a
place is consumed, so copies stay independent and every shell is released;
non-Copy fields, `free` hooks and non-Copy bound arguments are rejected."""

import argparse
import subprocess
import tempfile
from pathlib import Path

VALID = r"""import std.io.println;
@derive(Copy)
struct Point { x: i32, y: i32, }
@derive(Copy)
struct Line { a: Point, b: Point, }
@derive(Copy)
struct Pair[T] { first: T, second: T, }
fn bump(p: Point) Point { var q = p; q.x = q.x + 100; ret q; }
fn twice[T: Copy](value: T) Pair[T] { ret Pair { first: value, second: value }; }
fn main() i32 {
    var p = Point { x: 1, y: 2 };
    var q = p;
    q.x = 10;
    const r = bump(p);
    println("{} {} {}", p.x, q.x, r.x);
    var line = Line { a: p, b: p };
    line.a.x = 50;
    var other = line;
    other.b.y = 70;
    println("{} {} {} {}", p.x, line.a.x, line.b.y, other.b.y);
    const pair = twice(p);
    println("{} {}", pair.first.x, pair.second.y);
    var total: i64 = 0;
    var i: i32 = 0;
    for (i < 300000) {
        var c = line;
        c.a.x = i;
        const d = c;
        total = total + d.a.x as i64 + line.a.x as i64;
        i++;
    }
    println("{}", total);
    ret 0;
}
"""
EXPECTED = "1 10 101\n1 50 2 70\n1 2\n45014850000\n"
INVALID = r"""@derive(Copy)
struct Named { name: String, }
struct Res { id: i32 }
impl Res { fn free(self: Res) void {} }
impl Copy for Res {}
@derive(Copy)
struct Pair[T] { first: T, }
fn twice[T: Copy](value: T) T { ret value; }
fn take(p: Pair[String]) void {}
fn main() i32 {
    const s = twice(String.from("x"));
    const p = Pair { first: String.from("y") };
    take(p);
    take(p);
    ret 0;
}
"""
MESSAGES = [
    "`Res` has a `free` hook, so it cannot be `Copy`",
    "`Named` cannot be `Copy`: field `name` has type `String`",
    "`String` is not `Copy`, required by `T` of `twice`",
    "use of moved value 'p'",
]
GENERIC = """fn take(value: String) void {}
fn twice[T](value: T) void { take2(value); take2(value); }
fn take2[T](value: T) void {}
fn main() i32 { twice(String.from("x")); ret 0; }
"""


def project(root, name, source):
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n')
    (path / "src/main.qz").write_text(source)
    return path


# `*r` copies a `Copy` value out of a reference (D-038 item 8, 2026-12-09):
# derived structs and enums, `Option[i32]`, fixed arrays of plain `Copy` words
# (whether `[i32; N]` is `Copy` itself is asks В49); owning values stay S10.
DEREF = r"""import std.io;
@derive(Copy)
struct In { v: i32 }
@derive(Copy)
struct Out { a: In, b: In }
@derive(Copy)
enum Shape { Dot(In), Line(In, In), None }
fn get(r: &Out) Out { ret *r; }
fn sum(a: [i32; 2]) i32 { ret a[0] + a[1]; }
fn main() i32 {
    const o = Out { a: In { v: 1 }, b: In { v: 2 } };
    const r = &o;
    var c = *r;
    c.a.v = 9;
    const g = get(&o);
    const s = Shape.Line(In { v: 4 }, In { v: 5 });
    const rs = &s;
    const t = *rs;
    const opt: Option[i32] = Some(7);
    const ro = &opt;
    const u = *ro;
    const arr: [i32; 2] = [3, 4];
    const ra = &arr;
    const arr2 = *ra;
    io.println("{o.a.v} {c.a.v} {g.b.v} {match t { Shape.Line(x, y): x.v + y.v, _: 0 }} {u.unwrap()} {sum(arr2)} {sum(arr)}");
    ret 0;
}
"""
DEREF_EXPECTED = "1 9 2 9 7 7 7\n"
# A bare `None`/`Some` of a `Copy` `Option` is a fresh value, not a place to
# copy: the copy leaked the original 16-byte shell per evaluation (review
# 2026-12-09). A million calls must stay within a small resident set.
NONE_LOOP = r"""import std.io;
fn maybe(c: bool) Option[i32] { if c { ret Some(1); } ret None; }
fn main() i32 {
    var i: i32 = 0;
    var n: i32 = 0;
    for i < 1000000 {
        const o = maybe(i % 2 == 0);
        const p: Option[i32] = None;
        if o.is_some() { n += 1; }
        i += 1;
    }
    io.println("{n}");
    ret 0;
}
"""
DEREF_INVALID = r"""fn main() i32 {
    const s = String.from("a");
    const r = &s;
    const t = *r;
    const a: [String; 1] = [String.from("x")];
    const b = a;
    const c = a;
    ret 0;
}
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/debug/qz"))
    qz = str(parser.parse_args().qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-copy-") as directory:
        root = Path(directory)
        valid = project(root, "valid", VALID)
        build = subprocess.run([qz, "build", "--silent", "--no-incremental", "-o", str(root / "bin")],
                               cwd=valid, text=True, capture_output=True, timeout=600)
        assert build.returncode == 0, build.stdout + build.stderr
        run = subprocess.run(["/usr/bin/env", "time", "-f", "%M", str(root / "bin")], text=True,
                             capture_output=True, timeout=120)
        assert run.stdout == EXPECTED, run.stdout + run.stderr
        assert int(run.stderr.strip().splitlines()[-1]) < 20000, run.stderr
        deref = project(root, "deref", DEREF)
        build = subprocess.run([qz, "build", "--silent", "--no-incremental", "-o", str(root / "deref-bin")],
                               cwd=deref, text=True, capture_output=True, timeout=600)
        assert build.returncode == 0, build.stdout + build.stderr
        output = subprocess.run([str(root / "deref-bin")], text=True, capture_output=True, timeout=120).stdout
        assert output == DEREF_EXPECTED, output
        none_loop = project(root, "none_loop", NONE_LOOP)
        build = subprocess.run([qz, "build", "--silent", "--no-incremental", "-o", str(root / "none-bin")],
                               cwd=none_loop, text=True, capture_output=True, timeout=600)
        assert build.returncode == 0, build.stdout + build.stderr
        run = subprocess.run(["/usr/bin/env", "time", "-f", "%M", str(root / "none-bin")], text=True,
                             capture_output=True, timeout=120)
        assert run.stdout == "500000\n", run.stdout + run.stderr
        assert int(run.stderr.strip().splitlines()[-1]) < 20000, run.stderr
        for name, source, messages in [("invalid", INVALID, MESSAGES),
                                       ("generic", GENERIC, ["use of moved value 'value'"]),
                                       ("deref_invalid", DEREF_INVALID,
                                        ["cannot copy `String` out of a reference", "use of moved value 'a'"])]:
            path = project(root, name, source)
            check = subprocess.run([qz, "check"], cwd=path, text=True, capture_output=True, timeout=600)
            output = check.stdout + check.stderr
            assert check.returncode != 0, output
            for message in messages:
                assert message in output, (message, output)
    print("PASS copy: generic values move without T: Copy; derived Copy structs (generic, nested) "
          "copy independently without leaks; `*r` copies Copy values (structs, enums, Option, fixed arrays); misuse rejected")


if __name__ == "__main__":
    main()
