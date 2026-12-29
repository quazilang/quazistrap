#!/usr/bin/env python3
"""Check recursive enum destruction: a value of an enum that contains
itself (List, Tree[T]) destroys every nested payload through a generated
drop function, consuming matches move nested parts out, and repeated
construction does not leak."""

import argparse
import subprocess
import tempfile
from pathlib import Path

SOURCE = 'import std.io.println;\nstruct Res { id: i32 }\nimpl Res { fn free(self: Res) void { println("drop {self.id}"); } }\nenum List { Cons(Res, List), Nil }\nenum Tree[T] { Node(Tree[T], T, Tree[T]), Leaf }\nfn head(list: List) i32 {\n    ret match list { List.Cons(r, rest): r.id, List.Nil: 0 };\n}\nfn leaf() Tree[String] { ret Tree.Leaf; }\nfn count(tree: &Tree[String]) i32 { ret match tree { Tree.Node(_, _, _): 1, Tree.Leaf: 0 }; }\nfn main() i32 {\n    const list: List = List.Cons(Res { id: 1 }, List.Cons(Res { id: 2 }, List.Nil));\n    println("head {}", head(list));\n    var total: i32 = 0;\n    var i: i32 = 0;\n    for (i < 200000) {\n        const tree: Tree[String] = Tree.Node(Tree.Node(leaf(), String.from("left-left-left"), leaf()), String.from("root-root-root"), leaf());\n        total += count(&tree);\n        i++;\n    }\n    println("trees {total}");\n    const nested: List = List.Cons(Res { id: 3 }, List.Cons(Res { id: 4 }, List.Cons(Res { id: 5 }, List.Nil)));\n    const n = match &nested { List.Cons(_, _): 1, List.Nil: 0 };\n    println("nested {n}");\n    ret 0;\n}\n'

EXPECTED = "drop 2\ndrop 1\nhead 1\ntrees 200000\nnested 1\ndrop 3\ndrop 4\ndrop 5\n"


STRUCTS = """import std.io.println;
struct Res { id: i32 }
impl Res { fn free(self: Res) void { println("drop {self.id}"); } }
struct Node { value: Res, next: Option[Node] }
struct Pair[A, B] { first: A, second: B }
fn main() i32 {
    const chain = Node { value: Res { id: 1 }, next: Some(Node { value: Res { id: 2 }, next: None }) };
    const pair: Pair[Res, String] = Pair { first: Res { id: 3 }, second: String.from("x") };
    println("{} {}", chain.value.id, pair.first.id);
    ret 0;
}
"""

STRUCTS_EXPECTED = "1 3\ndrop 3\ndrop 2\ndrop 1\n"

# A type that holds a container of itself (trees, JSON values): the compiler
# overflowed its stack. Two types whose names differ only in punctuation have
# destructors of their own.
CONTAINERS = {
    "tree": ("""import std.io;
struct Res { id: i64, s: String }
impl Res { fn free(self: Res) void { io.println("drop {self.id}"); } }
fn res(i: i64) Res { ret Res { id: i, s: "text {i}" }; }
struct N { r: Res, kids: Array[N] }
fn leaf(i: i64) N { ret N { r: res(i), kids: Array.new() }; }
fn sum(n: &N) i64 { var t = n.r.id; for i : 0..n.kids.len() { t += sum(n.kids.get_ref(i)); } ret t; }
fn main() void { var a = leaf(1); a.kids.push(leaf(2)); var b = leaf(3); b.kids.push(leaf(4)); a.kids.push(b); io.println("{sum(&a)}"); const last = a.kids.remove(0); io.println("popped"); a.kids.push(leaf(5)); }
""",
             "10\npopped\ndrop 2\ndrop 5\ndrop 4\ndrop 3\ndrop 1\n"),
    "json": ("""import std.io;
enum Json { Null, Num(i64), Str(String), List(Array[Json]), Obj(Array[Member]) }
struct Member { k: String, v: Json }
fn size(j: &Json) i64 { ret match j { Null: 1, Num(_): 1, Str(ref s): s.len() as i64, List(ref l): total(l), Obj(ref m): members(m) }; }
fn total(l: &Array[Json]) i64 { var t: i64 = 0; for i : 0..l.len() { t += size(l.get_ref(i)); } ret t; }
fn members(l: &Array[Member]) i64 { var t: i64 = 0; for i : 0..l.len() { const m = l.get_ref(i); t += size(&m.v); } ret t; }
fn main() void { var a: Array[Json] = Array.new(); a.push(Json.Num(1)); a.push(Json.Str(String.from("four"))); a.push(Json.Null); var o: Array[Member] = Array.new(); o.push(Member { k: String.from("k"), v: Json.List(a) }); o.push(Member { k: String.from("z"), v: Json.Str(String.from("twelve letter")) }); const j = Json.Obj(o); io.println("{size(&j)}"); }
""", "19\n"),
    "generic": ("""import std.io;
struct G[T] { v: T, kids: Array[G[T]] }
struct P[A] { a: A }
fn main() void { var g = G { v: String.from("root"), kids: Array.new() }; g.kids.push(G { v: String.from("kid"), kids: Array.new() }); io.println("{g.v} {g.kids.get_ref(0).v}"); const p = P { a: g }; var q: Array[P[String]] = Array.new(); q.push(P { a: String.from("s") }); const z = P { a: q }; io.println("{p.a.kids.len()} {z.a.get_ref(0).a}"); }
""", "root kid\n1 s\n"),
    "nested": ("""import std.io;
struct N { s: String, two: [Option[N]; 2], kids: Array[Array[N]] }
fn n(s: str) N { ret N { s: String.from(s), two: [None, None], kids: Array.new() }; }
fn main() void { var a = n("a"); a.two = [Some(n("l")), Some(n("r"))]; var k: Array[N] = Array.new(); k.push(n("x")); k.push(n("y")); a.kids.push(k); io.println("{a.s} {a.kids.get_ref(0).len()}"); }
""", "a 2\n"),
    "names": ("""import std.io;
struct R { id: i64 }
impl R { fn free(self: R) void { io.println("drop {self.id}"); } }
struct B { r: R }
struct A[T] { v: T, n: Option[A[T]] }
struct A_B_ { z: i64, n: Option[A_B_] }
fn main() void { const q = A_B_ { z: 3, n: Some(A_B_ { z: 4, n: None }) }; const p = A { v: B { r: R { id: 1 } }, n: Some(A { v: B { r: R { id: 2 } }, n: None }) }; io.println("{p.v.r.id} {q.z}"); }
""", "1 3\ndrop 2\ndrop 1\n"),
}

INCREMENTAL = """import ./helper;
enum List { Cons(i32, List), Nil }
fn main() i32 {
    const list: List = List.Cons(1, List.Cons(2, List.Nil));
    ret helper.calculation();
}
"""


def run_program(qz, root, name, source):
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n')
    (path / "src/main.qz").write_text(source)
    result = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=path, text=True,
                            capture_output=True, timeout=600)
    assert result.returncode == 0, result.stdout + result.stderr
    return result.stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/debug/qz"))
    qz = str(parser.parse_args().qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-recursive-enums-") as directory:
        root = Path(directory)
        (root / "src").mkdir()
        (root / "quazi.toml").write_text('[package]\nname="recursive"\n[build]\nentry="src/main.qz"\n')
        (root / "src/main.qz").write_text(SOURCE)
        build = subprocess.run([qz, "build", "--silent", "--no-incremental", "-o", str(root / "bin")],
                               cwd=root, text=True, capture_output=True, timeout=600)
        assert build.returncode == 0, build.stdout + build.stderr
        run = subprocess.run(["/usr/bin/env", "time", "-f", "%M", str(root / "bin")],
                             text=True, capture_output=True, timeout=120)
        assert run.returncode == 0, run.stdout + run.stderr
        assert run.stdout == EXPECTED, run.stdout
        assert int(run.stderr.strip().splitlines()[-1]) < 20000, run.stderr
        structs = run_program(qz, root, "structs", STRUCTS)
        assert structs == STRUCTS_EXPECTED, structs
        for name, (source, expected) in CONTAINERS.items():
            output = run_program(qz, root, name, source)
            assert output == expected, (name, output)
        incremental = root / "incremental"
        (incremental / "src").mkdir(parents=True)
        (incremental / "quazi.toml").write_text(
            '[package]\nname="incremental"\n[build]\nentry="src/main.qz"\n')
        (incremental / "src/main.qz").write_text(INCREMENTAL)
        helper = incremental / "src/helper.qz"
        binary = incremental / "app"
        for expected in [1, 2]:
            helper.write_text(f"pub fn calculation() i32 {{ ret {expected}; }}\n")
            build = subprocess.run([qz, "build", "--silent", "-o", str(binary)],
                                   cwd=incremental, text=True, capture_output=True, timeout=600)
            assert build.returncode == 0, build.stdout + build.stderr
            run = subprocess.run([str(binary)], timeout=60)
            assert run.returncode == expected, run.returncode
    print(f"PASS recursive types: nested enum and struct payloads destroyed once, consuming match, no leak, "
          f"{len(CONTAINERS)} types with containers of themselves")


if __name__ == "__main__":
    main()
