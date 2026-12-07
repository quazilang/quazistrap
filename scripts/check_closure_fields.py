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
REJECTED = {
    "borrow": ("struct C { f: fn() i32 }\nfn main() i32 { var x: i32 = 1; const r = &x; const c = C { f: || *r }; x = 2; ret (c.f)(); }\n",
               "while it is shared-borrowed"),
    "escape": ("struct C { f: fn() i32 }\nfn mk() C { const x: i32 = 1; const r = &x; ret C { f: || *r }; }\nfn main() i32 { const c = mk(); ret (c.f)(); }\n",
               "does not outlive this function"),
    "generic": ("struct C { f: Option[fn() i32] }\nfn main() i32 { ret 0; }\n",
                "can hold a Quazi function value only directly"),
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
        for name, (source, message) in REJECTED.items():
            path = project(root, name, source)
            check = subprocess.run([qz, "check", "--no-color"], cwd=path, text=True,
                                   capture_output=True, timeout=600)
            output = check.stdout + check.stderr
            assert check.returncode != 0 and message in output, (name, output)
    print(f"PASS closure fields: closures in struct fields and enum payloads destroyed exactly once; "
          f"{len(REJECTED)} unsafe or unsupported programs rejected")


if __name__ == "__main__":
    main()
