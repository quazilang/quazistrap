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
    # A struct field holding a fixed array of owning elements inline (plan
    # C1): the pad destroys the struct and each element.
    "inline_array_field": (
        TOKEN + """struct Pair { id: i32, toks: [Token; 2] }
fn risky(n: i32) i32 { const p = Pair { id: n, toks: [make(200), make(201)] }; if n == 0 { panic("boom"); } ret p.id; }
fn main() i32 { const r = (qo risky(0)).join(); io.println("joined {r.is_err()}"); ret 0; }
""",
        ["free 200", "free 201", "joined true"],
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
    # A panicking qoroutine whose call moved an owned argument out of the
    # closure: the callee's pad destroys it, the runtime frees both closure
    # environments (they leaked).
    "qo_owned_argument": (
        TOKEN + """fn work(t: Token, n: i32) i32 { if n > 0 { panic("work"); } ret t.id; }
fn main() i32 { const a = (qo work(make(300), 1)).join(); const b = (qo work(make(301), 0)).join(); io.println("joined {a.is_err()} {b.unwrap()}"); ret 0; }
""",
        ["free 300", "free 301", "joined true 301"],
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
    # Plan C25: a handle dropped without `join` detaches the qoroutine; the
    # last of the handle and the finished task releases the record and an
    # untaken result. `Copy` aggregate arguments and results (`P`, `[P; 2]`)
    # no longer leak the storage the `once` closure or the task held.
    "qo_detached_and_copy": (
        TOKEN + """@derive(Copy)
struct P { a: i64, b: i64 }
fn one(p: P) P { ret P { a: p.a + 1, b: p.b }; }
fn pair(n: i64) [P; 2] { ret [P { a: n, b: 0 }, P { a: 0, b: n }]; }
fn named(n: i64) String { ret String.from("detached"); }
fn main() i32 {
    if true {
        const lost = qo named(1);
        const copy = qo one(P { a: 1, b: 2 });
    }
    const p = P { a: 4, b: 5 };
    const r = (qo one(p)).join().unwrap();
    const a = (qo pair(3)).join().unwrap();
    var spin: i64 = 0;
    for (spin < 20000000) { spin++; }
    io.println("joined {r.a} {r.b} {a[1].b} {p.a}");
    ret 0;
}
""",
        ["joined 5 5 3 4"],
    ),
    # Plan C23: values produced for a pending call in the `qo` body (a
    # temporary, a moved capture, a `Copy` aggregate capture) are destroyed
    # when a later operand panics: the body ran in the frame next to the
    # unwinding bound, which the unwinder skipped.
    # Plan C37: an array assigned and then passed, an array assigned inside
    # an argument, an array `match` result and a closure literal argument
    # are destroyed when a later operand panics. A fixed-array argument block
    # reusing an earlier element owner's registers got that element's pad
    # node and lost its other elements.
    "pending_arrays_and_closures": (
        TOKEN + """fn boom(n: i32) i32 { if n > 0 { panic("boom"); } ret n; }
fn wa(a: [Token; 2], n: i32) i32 { ret a[0].id + n; }
fn mk_arr(a: i32) [Token; 2] { ret [make(a), make(a + 1)]; }
fn wf(f: fn() i32, n: i32) i32 { ret f() + n; }
fn reassigned() i32 { var x = [make(1), make(2)]; x = [make(3), make(4)]; ret wa(x, boom(1)); }
fn in_argument() i32 { var x = [make(5), make(6)]; ret wa((x = mk_arr(7)), boom(1)); }
fn arm(c: bool) i32 { ret wa(match c { true: [make(9), make(10)], false: mk_arr(11) }, boom(1)); }
fn closure() i32 { const t = make(13); ret wf(|| t.id, boom(1)); }
fn main() i32 {
    const a = (qo reassigned()).join().is_err();
    const b = (qo in_argument()).join().is_err();
    const c = (qo arm(true)).join().is_err();
    const d = (qo closure()).join().is_err();
    io.println("failed {a} {b} {c} {d}");
    ret 0;
}
""",
        ["free 1", "free 2", "free 3", "free 4", "free 5", "free 6", "free 7", "free 8", "free 9", "free 10",
         "free 13", "failed true true true true"],
    ),
    # `qo f(args)` evaluates its arguments before the spawn (D-019, plan
    # C20h); `qo || f(args)` evaluates them in the qoroutine, where a panic
    # destroys the pending ones.
    "qo_pending_operands": (
        TOKEN + """@derive(Copy)
struct P { x: i32, y: i32 }
fn boom(n: i32) i32 { if n > 0 { panic("boom"); } ret n; }
fn work(t: Token, n: i32) i32 { ret t.id + n; }
fn takes(p: P, n: i32) i32 { ret p.x + n; }
fn through_closure() i32 { const f: fn() i32 = || work(make(4), boom(1)); ret f(); }
fn main() i32 {
    const a = (qo || work(make(2), boom(1))).join();
    const t = make(3);
    const b = (qo || work(t, boom(1))).join();
    const p = P { x: 1, y: 2 };
    const c = (qo || takes(p, boom(1))).join();
    const d = (qo boom(0)).join();
    const e = (qo through_closure()).join();
    io.println("joined {a.is_err()} {b.is_err()} {c.is_err()} {d.unwrap()} {e.is_err()} {p.y}");
    ret 0;
}
""",
        ["free 2", "free 3", "free 4", "joined true true true 0 true 2"],
    ),
    # Plan C23: a `qo` body owns every capture, also one it only reads
    # (`qo || two(t.id, u.id)` never destroyed `t`/`u`, panic or not), and a
    # pending `fn` value or trait object argument is destroyed when a
    # later operand panics.
    "qo_read_captures_and_fn_operands": (
        TOKEN + """trait Sh { fn id(self: &Self) i32; }
impl Sh for Token { fn id(self: &Token) i32 { ret self.id; } }
fn boom(n: i32) i32 { if n > 0 { panic("boom"); } ret n; }
fn two(a: i32, b: i32) i32 { ret a + b; }
fn wf(f: fn() i32, n: i32) i32 { ret f() + n; }
fn wd(d: dyn Sh, n: i32) i32 { ret d.id() + n; }
fn viafn(k: i32) i32 { const t = make(3); const f: fn() i32 = || t.id; ret wf(f, boom(k)); }
fn viadyn(k: i32) i32 { const d: dyn Sh = make(4); ret wd(d, boom(k)); }
fn main() i32 {
    const t = make(1);
    const u = make(2);
    const a = (qo || two(t.id, u.id)).join().unwrap();
    const b = (qo viafn(1)).join().is_err();
    const c = (qo viadyn(1)).join().is_err();
    io.println("joined {a} {b} {c}");
    ret 0;
}
""",
        ["free 2", "free 1", "free 3", "free 4", "joined 3 true true"],
    ),
    # Plan C35: a fixed array (a local or a literal) and a `fn` value
    # produced by a call, pending as call arguments, are destroyed when a
    # later operand panics; without a panic they move into the callee.
    "pending_arrays_and_produced_fns": (
        TOKEN + """fn boom(n: i32) i32 { if n > 0 { panic("boom"); } ret n; }
fn wa(a: [Token; 2], n: i32) i32 { ret a[0].id + n; }
fn wf(f: fn() i32, n: i32) i32 { ret f() + n; }
fn mkf(t: Token) fn() i32 { ret || t.id; }
fn local(k: i32) i32 { const a: [Token; 2] = [make(1), make(2)]; ret wa(a, boom(k)); }
fn literal(k: i32) i32 { ret wa([make(3), make(4)], boom(k)); }
fn produced(k: i32) i32 { ret wf(mkf(make(5)), boom(k)); }
fn main() i32 {
    const a = (qo local(1)).join().is_err();
    const b = (qo literal(1)).join().is_err();
    const c = (qo produced(1)).join().is_err();
    const d = (qo literal(0)).join().unwrap();
    io.println("joined {a} {b} {c} {d}");
    ret 0;
}
""",
        ["free 1", "free 2", "free 3", "free 4", "free 5", "free 3", "free 4", "joined true true true 3"],
    ),
    # Plan C36: the inputs of a cleanup pad stay live at every call it may
    # unwind, not only at its `SetPad`: register allocation reused the
    # guard of `x` and a temporary slot as call arguments, and the pad
    # destroyed `x`'s new value twice (invalid free).
    "pad_inputs_live_across_calls": (
        TOKEN + """fn boom(n: i32) i32 { if n > 0 { panic("boom"); } ret n; }
fn wt(t: Token, n: i32) i32 { ret t.id + n; }
fn assign_in_argument(k: i32) i32 { var x = make(1); ret wt((x = make(2)), boom(k)); }
fn main() i32 {
    const a = (qo assign_in_argument(1)).join().is_err();
    const b = (qo assign_in_argument(0)).join().unwrap();
    io.println("joined {a} {b}");
    ret 0;
}
""",
        ["free 1", "free 2", "free 1", "free 2", "joined true 2"],
    ),
    "no_panic_unchanged": (
        TOKEN + """fn work() i32 { const a = Token { id: 5 }; ret a.id; }
fn main() i32 { const h = qo work(); io.println("value {h.join().unwrap()}"); ret 0; }
""",
        ["free 5", "value 5"],
    ),
}

# Allocations the qoroutine runtime keeps for the whole process (worker
# threads, their alternate signal stacks, the stack arena); everything else
# must be freed, also after isolated panics.
RUNTIME_SUPPRESSIONS = """{
   qo_runtime_init
   Memcheck:Leak
   match-leak-kinds: definite,possible
   ...
   fun:qoroutine___qo_init
}
{
   qo_worker_altstack
   Memcheck:Leak
   match-leak-kinds: definite
   ...
   fun:qoroutine___qo_worker_loop
}
"""

# Under memcheck with libc's allocator: no invalid access, double free
# (a panicking `thread.spawn` closure was freed by its cleanup pad and again
# by `__thread_entry`) or leak (a panicking `qo` leaked both closure
# environments and the panic report's line number).
def check_valgrind(qz, valgrind, root, failures):
    suppressions = root / "runtime.supp"
    suppressions.write_text(RUNTIME_SUPPRESSIONS)
    for name, (source, expected) in CASES.items():
        project = root / f"vg_{name}"
        (project / "src").mkdir(parents=True)
        (project / "quazi.toml").write_text(
            f'[package]\nname="vg_{name}"\n[build]\nentry="src/main.qz"\n'
            '[target.x86_64-linux.link]\nlibc = true\n')
        (project / "src/main.qz").write_text(source)
        built = subprocess.run([qz, "build", "--silent", "--no-incremental", "-o", str(project / "native")],
                               cwd=project, capture_output=True, text=True, timeout=600)
        if built.returncode != 0:
            failures.append(f"valgrind {name}: build failed: {built.stdout}{built.stderr}")
            continue
        run = subprocess.run([str(valgrind), "-q", "--leak-check=full", "--errors-for-leak-kinds=definite",
                              f"--suppressions={suppressions}", "--error-exitcode=9", str(project / "native")],
                             capture_output=True, text=True, timeout=300)
        lines = [line for line in run.stdout.splitlines() if line]
        if run.returncode != 0 or lines != expected:
            failures.append(f"valgrind {name}: exit {run.returncode}, got {lines}\n{run.stderr[-4000:]}")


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
    parser.add_argument("--valgrind", type=Path, help="valgrind executable (memcheck run with libc)")
    args = parser.parse_args()
    qz = str(args.qz.resolve())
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
        if args.valgrind:
            check_valgrind(qz, args.valgrind, root, failures)
    assert not failures, "\n".join(failures)
    checked = ", valgrind clean" if args.valgrind else ""
    print(f"PASS isolated cleanup: {len(CASES)} programs and a QZI-linked isolation destroy "
          f"abandoned owners exactly once (D-041){checked}")


if __name__ == "__main__":
    main()
