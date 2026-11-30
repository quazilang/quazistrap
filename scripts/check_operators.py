#!/usr/bin/env python3
"""Check D-035: `+` on text returns an owned `String` (str + str, String + str,
String + String, str + String, `s += x`), two compile-time constants stay a
constant `str`, module `str` constants may be computed from `String` text,
and user types overload `+ - * / %` (and compound assignment) through the
prelude `Add`/`Sub`/`Mul`/`Div`/`Rem` traits. Native and source-removed QZI;
with --valgrind also under memcheck (the results are freed)."""

import argparse
import subprocess
import tempfile
from pathlib import Path

PROGRAM = """import std.io;
@derive(Copy)
struct V { x: i32, y: i32 }
impl Add[V] for V { fn add(self: V, rhs: V) V { ret V { x: self.x + rhs.x, y: self.y + rhs.y }; } }
impl Sub[V] for V { fn sub(self: V, rhs: V) V { ret V { x: self.x - rhs.x, y: self.y - rhs.y }; } }
impl Mul[V] for V { fn mul(self: V, k: V) V { ret V { x: self.x * k.x, y: self.y * k.y }; } }
const GREETING: str = "hello" + ", ";
fn tag(text: str) String { ret "<" + text + ">"; }
const TAGGED: str = tag("lib");
fn main() i32 {
    var who: str = "world";
    const a = GREETING + who;
    const b = a + "!";
    const c = String.from("[") + b + String.from("]");
    const d = "<" + c;
    var s = String.from("x");
    s += "y";
    s += String.from("z");
    for i : 0..3 { s += "."; }
    const n = d.bytes_len();
    io.println("{d} {n} {s} {TAGGED}");
    var v = V { x: 1, y: 2 } + V { x: 3, y: 4 };
    v -= V { x: 1, y: 1 };
    const w = v * V { x: 10, y: 10 };
    io.println("{v.x} {v.y} {w.x} {w.y}");
    ret 0;
}
"""
EXPECTED = "<[hello, world!] 16 xyz... <lib>\n3 5 30 50\n"

# Review regressions: a String-returning function called with constant
# arguments stays a run-time value; `str + str` inside a placeholder; `+=` on
# a `String` field appends in place; a bounded generic uses the trait.
EXTRA = """import std.io;
@derive(Copy)
struct V { x: i32 }
impl Add[V] for V { fn add(self: V, rhs: V) V { ret V { x: self.x + rhs.x }; } }
struct Holder { s: String }
fn join(a: str, b: str) String { ret a + b; }
fn sum[T: Add[T]](a: T, b: T) T { ret a + b; }
fn main() i32 {
    const j = join("x", "y");
    var a: str = "A";
    var b: str = "B";
    var h = Holder { s: String.from("h") };
    h.s += "i";
    h.s += String.from("!");
    const v = sum(V { x: 2 }, V { x: 5 });
    io.println("{j} {a + b} {h.s} {v.x}");
    ret 0;
}
"""
EXTRA_EXPECTED = "xy AB hi! 7\n"

REJECTED = {
    # Only an `impl Add` overloads `+`, not any method named `add`.
    "no_trait": ("struct Bag { n: i32 }\nimpl Bag { fn add(self: Bag, k: i32) i32 { ret self.n + k; } }\n"
                 "fn main() i32 { ret Bag { n: 1 } + 5; }\n", "S01"),
    # An unbounded generic `+` on text would not return `T`.
    "generic_text": ('fn twice[T](a: T, b: T) T { ret a + b; }\nfn main() i32 { var s: str = "q"; const t = twice(s, "w"); ret 0; }\n', "S06"),
    # A lowered operator inside a placeholder needs a binding.
    "placeholder": ('import std.io;\nfn main() i32 { const u = String.from("u"); var b: str = "b"; io.println("{u + b}"); ret 0; }\n', "S06"),
    # A compound operator-trait assignment on a place other than a local.
    "trait_place": ("@derive(Copy)\nstruct V { x: i32 }\nimpl Add[V] for V { fn add(self: V, rhs: V) V { ret V { x: self.x + rhs.x }; } }\n"
                    "struct W { v: V }\nfn main() i32 { var w = W { v: V { x: 1 } }; w.v += V { x: 2 }; ret w.v.x; }\n", "S06"),
    # The result is owned: it is not a `str`.
    "view_result": ('fn main() i32 { var a: str = "a"; const b: str = a + "b"; ret 0; }\n', "S01"),
    # A `str` variable cannot hold the owned result of `+=`.
    "view_compound": ('fn main() i32 { var t: str = "x"; t += "y"; ret 0; }\n', "S06"),
    # Without an operator method the operator stays invalid.
    "no_method": ("struct P { x: i32 }\nfn main() i32 { const p = P { x: 1 } + P { x: 2 }; ret 0; }\n", "S06"),
}


def run(command, cwd, ok=True):
    result = subprocess.run(command, cwd=cwd, text=True, capture_output=True, timeout=600)
    if ok:
        assert result.returncode == 0, f"{command!r}: {result.stdout}{result.stderr}"
    return result


def project(root, name, source, libc=False):
    app = root / name
    (app / "src").mkdir(parents=True)
    manifest = f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n'
    if libc:
        manifest += "[target.x86_64-linux.link]\nlibc = true\n"
    (app / "quazi.toml").write_text(manifest)
    (app / "src/main.qz").write_text(source)
    return app


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    parser.add_argument("--valgrind", type=Path, help="also run under memcheck")
    args = parser.parse_args()
    qz = str(args.qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-operators-") as directory:
        root = Path(directory)
        app = project(root, "app", PROGRAM)
        output = run([qz, "run", "--silent", "--no-incremental"], app).stdout
        assert output == EXPECTED, output
        artifact = root / "app.qzi"
        run([qz, "build", "-i", "--silent", "--no-incremental", "-o", str(artifact)], app)
        portable = root / "portable"
        portable.mkdir()
        output = run([qz, "run", str(artifact), "--silent", "--no-incremental"], portable).stdout
        assert output == EXPECTED, output
        extra = project(root, "extra", EXTRA)
        output = run([qz, "run", "--silent", "--no-incremental"], extra).stdout
        assert output == EXTRA_EXPECTED, output
        for name, (source, code) in REJECTED.items():
            bad = project(root, name, source)
            result = run([qz, "check"], bad, ok=False)
            text = result.stdout + result.stderr
            assert result.returncode != 0 and f"error[{code}]" in text, (name, text)
        if args.valgrind:
            checked = project(root, "memcheck", PROGRAM, libc=True)
            run([qz, "build", "--silent", "--no-incremental", "-o", str(checked / "app")], checked)
            run([str(args.valgrind), "--leak-check=full", "--errors-for-leak-kinds=definite",
                 "--error-exitcode=9", str(checked / "app")], checked)
    memcheck = ", valgrind clean" if args.valgrind else ""
    print(f"PASS operators: owned text concatenation, compile-time text constants, operator traits; "
          f"{len(REJECTED)} invalid uses rejected; native and QZI{memcheck}")


if __name__ == "__main__":
    main()
