#!/usr/bin/env python3
"""Check D-031 effect-driven loans: a temporary `&x`/`&x!` argument ends
after a call whose effects are fully described, also when the callee (or a
function it calls) uses statically dispatched methods, module paths or a QZI
dependency with a complete certificate; a returned reference still keeps
its source borrowed."""

import argparse
import subprocess
import tempfile
from pathlib import Path

LIBRARY = "pub fn bump(v: &i32!) void { *v = *v + 1; }\npub fn pick(v: &i32) &i32 { ret v; }\n"

ACCEPTED = """import std.io;
import counters;
struct Acc { n: i32 }
impl Acc {
    fn add(self: &Acc!, v: i32) void { self.n = self.n + v; }
}
fn helper(v: &i32!, acc: &Acc!) void {
    acc.add(*v);
    counters.bump(v);
}
fn main() i32 {
    var x: i32 = 5;
    var acc = Acc { n: 0 };
    helper(&x!, &acc!);
    x = x + 10;
    acc.n = acc.n + 1;
    counters.bump(&x!);
    x = x * 2;
    io.println("{x} {acc.n}");
    ret 0;
}
"""

RETURNED = """import counters;
fn main() i32 {
    var x: i32 = 5;
    const r = counters.pick(&x);
    x = 6;
    ret *r;
}
"""

# A call (here a method) can store a view argument through an exclusive
# reference argument (`h`, not only `&x!`): storing a view of a local through
# a parameter is rejected, as it is for `h.push(view)` in place.
STORED_VIEW = """import std.io;
struct S { n: i32 }
impl S {
    fn keep(self: &S, h: &Array[str]!, o: str) void { h.push(o); }
}
fn fill(h: &Array[str]!) void {
    const s = S { n: 1 };
    const o = String.from("hello-world-dangling");
    s.keep(h, o.as_str());
}
fn main() i32 {
    var h: Array[str] = Array.new();
    fill(&h!);
    io.println("{}", h[0]);
    ret 0;
}
"""

# The same through a `&String` argument the callee derives the view from,
# passed on through a relay: the caller applies the callee's summary.
STORED_THROUGH_RELAY = """fn keep(h: &Array[str]!, o: &String) void { h.push(o.as_str()); }
fn relay(h: &Array[str]!, o: &String) void { keep(h, o); }
fn fill(h: &Array[str]!) void {
    const o = String.from("hello-world-dangling");
    relay(h, &o);
}
fn main() i32 {
    var h: Array[str] = Array.new();
    fill(&h!);
    ret 0;
}
"""

# A local container may keep views of a longer-lived local owner; mutating
# the owner while the container lives is rejected.
LOCAL_OWNER = """import std.io;
fn keep(h: &Array[str]!, o: &String) void { h.push(o.as_str()); }
fn main() i32 {
    var o = String.from("hello");
    var h: Array[str] = Array.new();
    keep(&h!, &o);
    o.push_str("!");
    io.println("{}", h[0]);
    ret 0;
}
"""


# The same by assignment through a field of the reference argument.
STORED_BY_FIELD = """struct H { v: str }
fn keep(h: &H!, o: &String) void { h.v = o.as_str(); }
fn fill(h: &H!) void {
    const o = String.from("hello-world-dangling");
    keep(h, &o);
}
fn main() i32 {
    var h = H { v: "init" };
    fill(&h!);
    ret 0;
}
"""


def run(command, cwd, ok=True):
    result = subprocess.run(command, cwd=cwd, text=True, capture_output=True, timeout=600)
    if ok:
        assert result.returncode == 0, f"{command!r}: {result.stdout}{result.stderr}"
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-effect-loans-") as directory:
        root = Path(directory)
        library = root / "counters"
        (library / "src").mkdir(parents=True)
        (library / "quazi.toml").write_text('[package]\nname="counters"\n\n[lib]\npath="src/lib.qz"\n')
        (library / "src/lib.qz").write_text(LIBRARY)
        artifact = root / "counters.qzi"
        run([qz, "build", "--silent", "--no-incremental", "-o", str(artifact)], library)
        for name, source, mode in [("source", ACCEPTED, "source"), ("qzi", ACCEPTED, "qzi"), ("returned", RETURNED, "qzi"), ("stored", STORED_VIEW, "source"),
                                   ("relay", STORED_THROUGH_RELAY, "source"), ("field", STORED_BY_FIELD, "source"), ("local", LOCAL_OWNER, "source")]:
            app = root / name
            (app / "src").mkdir(parents=True)
            dependency = (f'counters = {{ path = "{artifact}", type = "qzi" }}' if mode == "qzi"
                          else f'counters = {{ path = "{library}" }}')
            (app / "quazi.toml").write_text(
                f'[package]\nname="{name}"\n\n[dependencies]\n{dependency}\n\n[build]\nentry="src/main.qz"\n')
            (app / "src/main.qz").write_text(source)
            if name == "local":
                result = run([qz, "check"], app, ok=False)
                text = result.stdout + result.stderr
                assert result.returncode != 0 and "cannot mutate `o` while it is shared-borrowed" in text, text
                (app / "src/main.qz").write_text(source.replace('    o.push_str("!");\n', ""))
                assert run([qz, "run", "--silent", "--no-incremental"], app).stdout == "hello\n"
            elif name in ("returned", "stored", "relay", "field"):
                result = run([qz, "check"], app, ok=False)
                text = result.stdout + result.stderr
                expected = ("cannot mutate `x` while it is shared-borrowed" if name == "returned"
                            else "cannot store a view of `o` through `h`: it would outlive this call")
                assert result.returncode != 0 and expected in text, text
            else:
                output = run([qz, "run", "--silent", "--no-incremental"], app).stdout
                assert output == "34 6\n", (name, output)
    print("PASS effect loans: methods, module paths and source/QZI dependencies end temporary loans; "
          "a returned reference and a view stored by a method keep their owners borrowed")


if __name__ == "__main__":
    main()
