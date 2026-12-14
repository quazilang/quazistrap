#!/usr/bin/env python3
"""Check moves inside loops along paths (D-038 item 9): an owner declared
outside a loop may move inside it when every path assigns it again before
its next use, or leaves the loop (`break`); `continue` paths, the loop
condition and C-style updates join the back edge; a moved field may be
assigned again (`p.a = f(p.a)`) and every value is destroyed exactly once;
an `if`/`else` whose branches all reinitialize a moved owner makes it valid.
Moves the next iteration would repeat or read are rejected (S10), and so
is assigning a local while a loop iterates it by value."""

import argparse
import subprocess
import tempfile
from pathlib import Path

VALID = r"""import std.io.println;
struct Res { id: i32 }
impl Res { fn free(self: Res) void { println("drop {self.id}"); } }
struct Pair { a: Res, b: Res }
fn take(r: Res) i32 { const id = r.id; r.free(); ret id; }
fn make(id: i32) Res { ret Res { id: id }; }
fn reinit() void {
    var t = make(1);
    var i: i32 = 0;
    for i < 3 {
        take(t);
        t = make(10 + i);
        i += 1;
    }
    println("end reinit {t.id}");
}
fn broke() void {
    var t = make(2);
    for true {
        take(t);
        break;
    }
    println("end broke");
}
fn cstyle() void {
    var t = make(3);
    for var i = 0; i < 2; i += 1 {
        if i == 0 { take(t); t = make(30); continue; }
        println("i {i} {t.id}");
    }
    println("end cstyle {t.id}");
}
fn fields() void {
    var p = Pair { a: make(4), b: make(5) };
    var i: i32 = 0;
    for i < 2 {
        p.a = make(take(p.a) + 40);
        i += 1;
    }
    println("end fields {p.a.id} {p.b.id}");
}
fn fieldreplace() void {
    var p = Pair { a: make(6), b: make(7) };
    take(p.a);
    p.a = make(60);
    println("end fieldreplace {p.a.id}");
}
fn branchreinit(flag: bool) void {
    var t = make(8);
    take(t);
    if flag { t = make(80); } else { t = make(81); }
    println("end branch {t.id}");
}
fn main() i32 {
    reinit(); broke(); cstyle(); fields(); fieldreplace(); branchreinit(true);
    ret 0;
}
"""
VALID_EXPECTED = """drop 1
drop 10
drop 11
end reinit 12
drop 12
drop 2
end broke
drop 3
i 1 30
end cstyle 30
drop 30
drop 4
drop 44
end fields 84 5
drop 5
drop 84
drop 6
end fieldreplace 60
drop 7
drop 60
drop 8
end branch 80
drop 80
"""

# One rejected program per function; REJECTED lists the line of each
# reported use with its message.
INVALID = r"""struct Res { id: i32 }
struct Pair { a: Res, b: Res }
fn take(r: Res) i32 { ret r.id; }
fn make(id: i32) Res { ret Res { id: id }; }
fn repeat() void {
    var t = make(1);
    var i: i32 = 0;
    for i < 3 { take(t); i += 1; }
}
fn after_break() void {
    var t = make(1);
    var i: i32 = 0;
    for i < 3 { take(t); i += 1; if i == 2 { break; } t = make(2); }
    take(t);
}
fn continue_moves() void {
    var t = make(1);
    var i: i32 = 0;
    for i < 3 { i += 1; if i == 1 { take(t); continue; } t = make(3); }
}
fn field_loop() void {
    var p = Pair { a: make(1), b: make(2) };
    var i: i32 = 0;
    for i < 2 { take(p.a); i += 1; }
}
fn half_branch(flag: bool) void {
    var t = make(8);
    take(t);
    if flag { t = make(80); }
    take(t);
}
fn each_moves() void {
    var t = make(1);
    for x: 0..3 { take(t); }
}
fn reinit_at_end() void {
    var t = make(1);
    var i: i32 = 0;
    for i < 3 { take(t); i += 1; t = make(2); }
}
fn iterated_assigned() void {
    var v: Array[Res] = Array.new();
    for r : v { take(r); v = Array.new(); }
}
fn main() i32 { ret 0; }
"""
LOOP = "inside a loop, in the previous iteration: reinitialize it before the next use, or `break`"
REJECTED = [
    (8, "use of moved value 't'", LOOP),
    (14, "use of moved value 't'", "(moved at"),
    (19, "use of moved value 't'", LOOP),
    (24, "cannot move 'p.a' inside a loop: reinitialize the field before the iteration ends", ""),
    (30, "use of moved value 't'", "(moved at"),
    (34, "use of moved value 't'", LOOP),
    # Plan C20c: the loop owns `v` until it ends; assigning it in the body
    # freed the storage the loop still read.
    (43, "cannot mutate `v` while it is exclusively borrowed", ""),
]


def project(root, name, source):
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n')
    (path / "src/main.qz").write_text(source)
    return path


def errors(output):
    """(line, message) of each error in `qz check --no-color` output."""
    found = []
    lines = output.splitlines()
    for index, line in enumerate(lines):
        if line.startswith("error[") and index + 1 < len(lines):
            location = lines[index + 1].rsplit(":", 2)
            found.append((int(location[-2]), line))
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-loop-moves-") as directory:
        root = Path(directory)
        valid = project(root, "valid", VALID)
        result = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=valid,
                                text=True, capture_output=True, timeout=600)
        assert result.returncode == 0, result.stdout + result.stderr
        assert result.stdout == VALID_EXPECTED, result.stdout
        invalid = project(root, "invalid", INVALID)
        check = subprocess.run([qz, "check", "--no-color"], cwd=invalid, text=True,
                               capture_output=True, timeout=600)
        output = check.stdout + check.stderr
        assert check.returncode != 0, output
        found = errors(output)
        for line, message, detail in REJECTED:
            assert any(at == line and message in text and detail in text for at, text in found), \
                (line, message, output)
        # `reinit_at_end` reinitializes before the next iteration: accepted.
        assert len(found) == len(REJECTED), output
    print(f"PASS loop moves: reinitialized, broken and continued loop moves run with each value "
          f"destroyed once; {len(REJECTED)} unsafe moves rejected")


if __name__ == "__main__":
    main()
