#!/usr/bin/env python3
"""Check D-041: a panic that ends only a qoroutine or an isolated thread
destroys the owners live in the frames it abandons (cleanup pads), innermost
first and exactly once: initialized locals, produced temporaries, values in
loops and nested scopes; moved and already destroyed values are skipped."""

import argparse
import subprocess
import tempfile
from pathlib import Path

TOKEN = """import std.io;
import std.thread;
struct Token { id: i32 }
impl Token { fn free(self: Token) void { io.println("free {self.id}"); } }
fn make(id: i32) Token { ret Token { id: id }; }
fn consume(t: Token) void { io.println("consumed {t.id}"); }
"""

CASES = {
    # A fixed array of owning elements: the pad destroys every element (its
    # scratch registers overwrote the second one, plan item 44).
    "fixed_array": (
        TOKEN + """fn risky(n: i32) i32 { const fa: [Token; 3] = [make(100), make(101), make(102)]; if n == 0 { panic("boom"); } ret fa[0].id; }
fn main() i32 { const r = (qo risky(0)).join(); io.println("joined {r.is_err()}"); ret 0; }
""",
        ["free 100", "free 101", "free 102", "joined true"],
    ),
    "qoroutine": (
        TOKEN + """fn inner(n: i32) i32 { const t = Token { id: n + 100 }; if n > 0 { panic("boom"); } ret t.id; }
fn work(n: i32) i32 {
    const a = Token { id: n };
    const moved = Token { id: 7 };
    const k = Token { id: 8 };
    consume(moved);
    ret inner(n) + a.id + k.id;
}
fn main() i32 { const h = qo work(1); const r = h.join(); io.println("joined {r.is_err()}"); ret 0; }
""",
        ["consumed 7", "free 7", "free 101", "free 8", "free 1", "joined true"],
    ),
    "thread_loop_temporaries": (
        TOKEN + """fn boom(t: &Token, n: i32) i32 { if n > 2 { panic("boom {t.id}"); } ret n; }
fn body() i32 {
    const outer = Token { id: 1 };
    if true { const done = Token { id: 2 }; io.println("scope {done.id}"); }
    var i: i32 = 0;
    for i < 5 {
        const step = Token { id: 10 + i };
        boom(&step, i + make(100 + i).id - 100 - i);
        i += 1;
    }
    ret outer.id;
}
fn main() i32 { const r = thread.spawn(|| body()); const j = r.unwrap().join(); io.println("joined {j.is_err()}"); ret 0; }
""",
        ["scope 2", "free 2", "free 100", "free 10", "free 101", "free 11", "free 102", "free 12",
         "free 103", "free 13", "free 1", "joined true"],
    ),
    "owned_collections": (
        TOKEN + """fn fill() i32 {
    var items: Array[Token] = Array.new();
    items.push(Token { id: 1 });
    items.push(Token { id: 2 });
    const name = String.from("kept");
    if items.len() == 2 { panic("full {name}"); }
    ret 0;
}
fn main() i32 { const h = qo fill(); io.println("joined {h.join().is_err()}"); ret 0; }
""",
        ["free 2", "free 1", "joined true"],
    ),
    "no_panic_unchanged": (
        TOKEN + """fn work() i32 { const a = Token { id: 5 }; ret a.id; }
fn main() i32 { const h = qo work(); io.println("value {h.join().unwrap()}"); ret 0; }
""",
        ["free 5", "value 5"],
    ),
}

# The isolating `thread.spawn` lives in a QZI library; the program itself
# starts no thread, so only the linked whole may decide to drop its pads.
LIBRARY = """import std.thread;
pub fn isolated(f: fn() i32) bool { ret thread.spawn(f).unwrap().join().is_err(); }
"""
CONSUMER = """import std.io;
import runner;
struct Token { id: i32 }
impl Token { fn free(self: Token) void { io.println("free {self.id}"); } }
fn body() i32 { const t = Token { id: 3 }; if t.id == 3 { panic("boom"); } ret t.id; }
fn main() i32 { io.println("failed {runner.isolated(|| body())}"); ret 0; }
"""


def check_qzi_isolation(qz, root, failures):
    library = root / "runner"
    (library / "src").mkdir(parents=True)
    (library / "quazi.toml").write_text('[package]\nname="runner"\n\n[lib]\npath="src/lib.qz"\n')
    (library / "src/lib.qz").write_text(LIBRARY)
    artifact = root / "runner.qzi"
    built = subprocess.run([qz, "build", "--silent", "--no-incremental", "-o", str(artifact)],
                           cwd=library, capture_output=True, text=True, timeout=600)
    if built.returncode != 0:
        failures.append(f"qzi library: build failed: {built.stdout}{built.stderr}")
        return
    app = root / "app"
    (app / "src").mkdir(parents=True)
    (app / "quazi.toml").write_text(
        f'[package]\nname="app"\n\n[dependencies]\nrunner = {{ path = "{artifact}", type = "qzi" }}\n\n'
        '[build]\nentry="src/main.qz"\n')
    (app / "src/main.qz").write_text(CONSUMER)
    run = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=app,
                         capture_output=True, text=True, timeout=600)
    lines = [line for line in run.stdout.splitlines() if line]
    if run.returncode != 0 or lines != ["free 3", "failed true"]:
        failures.append(f"qzi isolation: exit {run.returncode}, got {lines}: {run.stderr[-400:]}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    failures = []
    with tempfile.TemporaryDirectory(prefix="quazi-isolated-cleanup-") as directory:
        root = Path(directory)
        for name, (source, expected) in CASES.items():
            path = root / f"{name}.qz"
            path.write_text(source)
            built = subprocess.run([qz, "build", "--silent", "--no-incremental", str(path), "-o", str(root / name)],
                                   capture_output=True, text=True, timeout=600)
            if built.returncode != 0:
                failures.append(f"{name}: build failed: {built.stdout}{built.stderr}")
                continue
            run = subprocess.run([str(root / name)], capture_output=True, text=True, timeout=60)
            lines = [line for line in run.stdout.splitlines() if line]
            if run.returncode != 0 or lines != expected:
                failures.append(f"{name}: exit {run.returncode}, got {lines}, expected {expected}")
        check_qzi_isolation(qz, root, failures)
    assert not failures, "\n".join(failures)
    print(f"PASS isolated cleanup: {len(CASES)} programs and a QZI-linked isolation destroy "
          "abandoned owners exactly once (D-041)")


if __name__ == "__main__":
    main()
