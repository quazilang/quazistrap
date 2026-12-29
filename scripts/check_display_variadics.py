#!/usr/bin/env python3
"""Check Display variadics (D-024, maintainer answer В11В): formatting
functions are ordinary Quazi functions taking `...args: Display`, values of
any displayable type are passed as their text, `...args` forwards a variadic
parameter, and the removed `@format` attribute is rejected."""

import argparse
import subprocess
import tempfile
from pathlib import Path

VALID = """import std.io;
import std.io.println;
fn shout(template: str, ...args: Display) String { ret format(template, ...args); }
fn sum(first: i32, ...rest: i32) i32 { var total = first; for value : rest { total += value; } ret total; }
fn total(...values: i32) i32 { ret sum(0, ...values); }
fn count(...values: Display) usize { ret values.len(); }
struct Point { x: i32, y: i32 }
impl Display for Point { fn to_string(self: &Point) String { ret "({self.x}, {self.y})"; } }
fn main() i32 {
    const p = Point { x: 1, y: 2 };
    println("point {} {p} {}", p, p.x);
    const n: i32 = 42;
    const s = String.from("abc");
    const pi: f64 = 3.14159;
    println("plain");
    println("{} and {} ({})", n, s, true);
    println("named {n} {s} {pi:.2} {n:X}");
    println("braces {{}} {}", 7);
    const text = shout("<{}|{}>", "x", n);
    println(text.as_str());
    const raw = String.from("verbatim {{}} {{");
    println(raw.as_str());
    io.stdout().writelnf("method {} {}", 1, 2);
    println("{} {} {}", total(1, 2, 3), total(), count(n, s, pi, false));
    ret 0;
}
"""

EXPECTED = """point (1, 2) (1, 2) 1
plain
42 and abc (true)
named 42 abc 3.14 2A
braces {} 7
<x|42>
verbatim {} {
method 1 2
6 0 4
"""

INVALID = [
    ("@format\nfn old(template: str, ...args: any) void {}\nfn main() i32 { ret 0; }\n",
     "`@format` is removed"),
    ("fn first(...values: i32) i32 { ret 0; }\nfn main() i32 { const x: i32 = 1; ret first(...x); }\n",
     "`...` forwards only a variadic parameter"),
    ("struct Opaque { value: i32 }\nfn show(...args: Display) void {}\n"
     "fn main() i32 { show(Opaque { value: 1 }); ret 0; }\n",
     "format requires a numeric value"),
]

# D-050: the template is the parameter directly before the tail.
TEMPLATES = [
    ("""import std.io;
struct W { s: String }
fn mt(n: i64) W { ret W { s: "w{n}" }; }
fn p(n: i64) i64 { io.println("p{n}"); ret n; }
fn log(level: str, template: str, ...args: Display) void { const t = format(template, ...args); io.println("[{level}] {t}"); }
fn main() void { const n = 5; log("info", "x={}", 7); log("info", "n={n} x={} {n + 1}", 7); log("a{{b", "plain"); const t = "dyn {{}}"; log("w", t, 9); }
""", '[info] x=7\n[info] n=5 x=7 6\n[a{b] plain\n[w] dyn 9\n'),
    ("""import std.io;
struct W { s: String }
fn mt(n: i64) W { ret W { s: "w{n}" }; }
fn p(n: i64) i64 { io.println("p{n}"); ret n; }
fn lg(level: i32, template: str, ...args: Display) String { ret format(template, ...args) + "{level}"; }
fn main() void { const s = lg(3, "v={} {}", 1, "two"); io.println("{s}"); }
""", 'v=1 two3\n'),
    ("""import std.io;
struct W { s: String }
fn mt(n: i64) W { ret W { s: "w{n}" }; }
fn p(n: i64) i64 { io.println("p{n}"); ret n; }
fn gv[T: Display](x: T, t: str, ...xs: Display) String { const b = format(t, ...xs); ret "{x}:{b}"; }
fn main() void { const s = gv(4, "k={}", 2.5); const w = gv("q", "{}{}", 1, true); io.println("{s} {w}"); }
""", '4:k=2.5 q:1true\n'),
    ("""import std.io;
struct W { s: String }
fn mt(n: i64) W { ret W { s: "w{n}" }; }
fn p(n: i64) i64 { io.println("p{n}"); ret n; }
struct L { n: i64 }
impl L { fn log(self: &L, k: i64, t: str, ...xs: Display) void { const b = format(t, ...xs); io.println("{self.n} {k} {b}"); } fn mk(k: i64, t: str, ...xs: Display) String { ret format(t, ...xs); } }
fn main() void { const l = L { n: 1 }; const v = 8; l.log(2, "x={} {v}", 3); const t = "t={{}}"; l.log(2, t, 3); const s = L.mk(1, "mk {}", 4); io.println("{s}"); L.log(&l, 5, "st {}", 6); }
""", '1 2 x=3 8\n1 2 t=3\nmk 4\n1 5 st 6\n'),
    ("""import std.io;
struct W { s: String }
fn mt(n: i64) W { ret W { s: "w{n}" }; }
fn p(n: i64) i64 { io.println("p{n}"); ret n; }
struct G[T] { v: T }
impl G[T] { fn say(self: &G[T], k: T, t: str, ...xs: Display) void { const b = format(t, ...xs); io.println("{b}"); } }
fn main() void { const g = G { v: 1 as i64 }; g.say(2, "x={}", 3); const t = "t={{}}"; g.say(2, t, 3); const h = G { v: mt(1) }; h.say(mt(2), "y={}", mt(3).s); }
""", 'x=3\nt=3\ny=w3\n'),
    ("""import std.io;
struct W { s: String }
fn mt(n: i64) W { ret W { s: "w{n}" }; }
fn p(n: i64) i64 { io.println("p{n}"); ret n; }
fn sum(n: i64, ...xs: Display) i64 { for x : xs { io.println("<{x}>"); } ret n; }
fn all(...xs: Display) void { for x : xs { io.println("({x})"); } }
fn main() void { const k = 3; const r = sum(1, "a{k}", 2); io.println("{r}"); all("b{k}", 4); }
""", '<a3>\n<2>\n1\n(b3)\n(4)\n'),
    ("""import std.io;
struct W { s: String }
fn mt(n: i64) W { ret W { s: "w{n}" }; }
fn p(n: i64) i64 { io.println("p{n}"); ret n; }
fn lg(a: i64, w: W, t: str, ...xs: Display) void { const b = format(t, ...xs); io.println("{a} {w.s} {b}"); }
fn main() void { lg(p(1), mt(p(2)), "{p(3)} {}", p(4)); const w = mt(9); lg(p(5), w, "{} {p(6)}", p(7)); }
""", 'p1\np2\np3\np4\n1 w2 3 4\np5\np6\np7\n5 w9 7 6\n'),
    ("""import std.io;
struct W { s: String }
fn mt(n: i64) W { ret W { s: "w{n}" }; }
fn p(n: i64) i64 { io.println("p{n}"); ret n; }
fn old(template: str, level: i32, ...args: Display) void { for x : args { io.println("{template} {x}"); } }
fn main() void { const n = 1; old("t", 2, 7); }
""", 't 7\n'),
    ("""import std.io;
struct W { s: String }
fn mt(n: i64) W { ret W { s: "w{n}" }; }
fn p(n: i64) i64 { io.println("p{n}"); ret n; }
fn two(t: str, sep: str, ...xs: Display) String { const b = format(sep, ...xs); ret "{t}|{b}"; }
fn main() void { const s = two("a", "{}-{}", 1, 2); io.println("{s}"); }
""", 'a|1-2\n'),
    # The template type may be an alias of `str`.
    ("""import std.io;
type Text = str;
fn say(template: Text, ...args: Display) void { const s = format(template, ...args); io.println("{}", s.as_str()); }
fn main() void { say("x={}", 7); }
""", 'x=7\n'),
    ("""import std.io;
type Text = str;
type Tag = Text;
struct L { n: i64 }
impl L { fn say(self: &L, k: i64, t: Tag, ...xs: Display) void { const b = format(t, ...xs); io.println("{self.n} {k} {b}"); } }
fn main() void { const l = L { n: 1 }; const v = 8; l.say(2, "x={} {v}", 3); }
""", '1 2 x=3 8\n'),
]


def project(root: Path, name: str, source: str) -> Path:
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n')
    (path / "src/main.qz").write_text(source)
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/debug/qz"))
    qz = str(parser.parse_args().qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-display-variadics-") as directory:
        root = Path(directory)
        valid = project(root, "valid", VALID)
        result = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=valid,
                                text=True, capture_output=True, timeout=600)
        assert result.returncode == 0, result.stdout + result.stderr
        assert result.stdout == EXPECTED, result.stdout
        windows = subprocess.run([qz, "build", "--silent", "--no-incremental", "--target",
                                  "x86_64-windows"], cwd=valid, text=True, capture_output=True,
                                 timeout=600)
        assert windows.returncode == 0, windows.stdout + windows.stderr
        for index, (source, expected) in enumerate(TEMPLATES):
            template = project(root, f"template{index}", source)
            result = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=template,
                                    text=True, capture_output=True, timeout=600)
            assert result.returncode == 0 and result.stdout == expected, (source, result.stdout + result.stderr)
        for index, (source, message) in enumerate(INVALID):
            invalid = project(root, f"invalid{index}", source)
            result = subprocess.run([qz, "check"], cwd=invalid, text=True,
                                    capture_output=True, timeout=600)
            output = result.stdout + result.stderr
            assert result.returncode != 0 and message in output, (source, output)
    print(f"PASS display variadics: formatting, forwarding, Windows build; "
          f"{len(TEMPLATES)} template positions; {len(INVALID)} invalid uses rejected")


if __name__ == "__main__":
    main()
