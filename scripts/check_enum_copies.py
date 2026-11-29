#!/usr/bin/env python3
"""Check enum values that are read without moving: a borrowed enum's plain
`Copy` payloads bound in `match` (owned payloads stay rejected), and
`@derive(Copy)` enums copied by value (each copy owns its storage; enums
with owned payloads cannot be `Copy`). Native and source-removed QZI."""

import argparse
import subprocess
import tempfile
from pathlib import Path

PROGRAM = """import std.io;
enum Shape { Circle(i64), Rect(i64, i64), Named(str), Empty }
fn area(s: &Shape) i64 {
    ret match s { Circle(r) => r * r * 3, Rect(w, 0) => 0 - w, Rect(w, h) => w * h, Named(_) => 1, Empty => 0 };
}
fn label(s: &Shape) str { ret match s { Named(n) => n, _ => "?" }; }
@derive(Copy)
enum Dir { Up, Down(i32), Pair(i64, i64) }
@derive(Copy)
struct Point { x: i64, y: i64 }
@derive(Copy)
enum Step { Move(Point), Stay }
fn value(d: Dir) i64 { ret match d { Up => 0, Down(n) => n as i64, Pair(a, b) => a + b }; }
fn reach(s: Step) i64 { ret match s { Move(p) => p.x + p.y, Stay => 0 }; }
fn main() i32 {
    const a = Shape.Rect(2, 5);
    const z = Shape.Rect(4, 0);
    const c = Shape.Named("tri");
    var total: i64 = 0;
    for i : 0..1000 { total += area(&a); }
    io.println("{area(&a)} {area(&z)} {label(&c)} {total}");
    const d = Dir.Down(3);
    const e = d;
    const p = Dir.Pair(4, 5);
    const q = p;
    const s = Step.Move(Point { x: 1, y: 2 });
    const t = s;
    io.println("{value(d)} {value(e)} {value(p)} {value(q)} {value(Dir.Up)} {reach(s)} {reach(t)}");
    ret 0;
}
"""
EXPECTED = "10 -4 tri 10000\n3 3 9 9 0 3 3\n"

INVALID = {
    "owned_payload": ("enum S { Owned(String), Num(i32) }\nfn g(s: &S) i32 { ret match s { Owned(t) => 1, Num(n) => n }; }\nfn main() i32 { ret 0; }\n",
                      "a borrowed enum's payload can be bound only when it is a plain `Copy` value"),
    "copy_owned": ("@derive(Copy)\nenum Bad { A(String) }\nfn main() i32 { ret 0; }\n",
                   "`Bad` cannot be `Copy`: payload `A.0` has type `String`"),
}


def run(command, cwd, ok=True):
    result = subprocess.run(command, cwd=cwd, text=True, capture_output=True, timeout=600)
    if ok:
        assert result.returncode == 0, f"{command!r}: {result.stdout}{result.stderr}"
    return result


def project(root, name, source):
    directory = root / name
    (directory / "src").mkdir(parents=True)
    (directory / "quazi.toml").write_text(f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n')
    (directory / "src/main.qz").write_text(source)
    return directory


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    parser.add_argument("--valgrind", type=Path, help="also run under memcheck with libc's allocator")
    args = parser.parse_args()
    qz = str(args.qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-enum-copies-") as directory:
        root = Path(directory)
        app = project(root, "app", PROGRAM)
        assert run([qz, "run", "--silent", "--no-incremental"], app).stdout == EXPECTED
        artifact = root / "app.qzi"
        run([qz, "build", "-i", "--silent", "--no-incremental", "-o", str(artifact)], app)
        (app / "src/main.qz").unlink()
        portable = root / "portable"
        portable.mkdir()
        assert run([qz, "run", str(artifact), "--silent", "--no-incremental"], portable).stdout == EXPECTED
        if args.valgrind:
            checked = project(root, "memcheck", PROGRAM)
            with (checked / "quazi.toml").open("a") as manifest:
                manifest.write("[target.x86_64-linux.link]\nlibc = true\n")
            run([qz, "build", "--silent", "--no-incremental", "-o", str(checked / "app")], checked)
            run([str(args.valgrind), "--leak-check=full", "--errors-for-leak-kinds=definite",
                 "--error-exitcode=9", str(checked / "app")], checked)
        for name, (source, message) in INVALID.items():
            bad = project(root, name, source)
            result = run([qz, "check"], bad, ok=False)
            assert result.returncode != 0 and message in result.stdout + result.stderr, (name, result.stdout)
    memcheck = ", valgrind clean" if args.valgrind else ""
    print(f"PASS enum copies: borrowed plain payloads, Copy enums (also with Copy struct payloads), native and QZI{memcheck}; {len(INVALID)} invalid programs rejected")


if __name__ == "__main__":
    main()
