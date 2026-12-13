#!/usr/bin/env python3
"""Check D-038 item 9: binding an exclusive reference read from a `&T!`
variable or field (`const q = p`, `const p = self.pmm`) reborrows it, as a
holder storing it does. The source is usable again once the binding is no
longer used; while the binding is used, the source and the root that holds
it can be neither used nor borrowed again (`err_*` must fail with S10, `ok_*`
must build and exit with the given status). Also an explicit receiver
borrow `(&x!).m()` (C3), and calls on a bounded `T` through a trait method
taking `self: &Self!`."""

import argparse
import subprocess
import tempfile
from pathlib import Path

PRELUDE = """struct Pmm { free: u64, next: u64 }
fn take(p: &Pmm!) u64 { p.free -= 1; p.next += 1; p.next }
fn peek(p: &Pmm) u64 { p.free }
struct Vmm { pmm: &Pmm!, mapped: u64 }
struct Hold { p: &Pmm! }
impl Pmm { fn allocate(self: &Pmm!) u64 { take(self) } fn next_mut(self: &Pmm!) &u64! { &self.next! } }
trait Counter { fn bump(self: &Self!) u64; fn peek(self: &Self) u64; fn get(self: &Self) &u64; fn put(self: &Self!, other: &Self) u64; }
impl Counter for Pmm {
    fn bump(self: &Pmm!) u64 { self.next += 1; self.next }
    fn peek(self: &Pmm) u64 { self.next }
    fn get(self: &Pmm) &u64 { &self.next }
    fn put(self: &Pmm!, other: &Pmm) u64 { self.next = 5; other.next }
}
"""

MAIN = """fn main() i32 {
    var pmm = Pmm { free: 100, next: 0 };
    var total: u64 = 0;
    if true { var v = Vmm { pmm: &pmm!, mapped: 0 }; total += f(&v!); }
    total += pmm.next;
    (total % 251) as i32
}
"""

CASES = {
    # take(q)=1, take(p)=2; then main adds next=2.
    "ok_param_binding": ("fn f(v: &Vmm!) u64 { const p = v.pmm; const q = p; const a = take(q); a + take(p) }", 5),
    "ok_field_binding": ("fn f(v: &Vmm!) u64 { const p = v.pmm; const a = take(p) + take(p); v.mapped += 1; a + take(v.pmm) }", 9),
    "ok_var_binding": ("fn f(v: &Vmm!) u64 { var p = v.pmm; const a = take(p); a + v.pmm.allocate() }", 5),
    "ok_sequential": ("fn f(v: &Vmm!) u64 { const q = v.pmm; const a = take(q); const r = v.pmm; const b = take(r); a + b + take(v.pmm) }", 9),
    "ok_loop": ("fn f(v: &Vmm!) u64 { var t: u64 = 0; var i: u64 = 0; for i < 3 { const q = v.pmm; t += take(q); i += 1; } t + take(v.pmm) }", 14),
    "ok_method": ("""impl Vmm { fn grab(self: &Vmm!) u64 { const p = self.pmm; take(p) + p.allocate() } }
fn f(v: &Vmm!) u64 { v.grab() + v.grab() }""", 14),
    "err_source_while_live": ("fn f(v: &Vmm!) u64 { const p = v.pmm; const q = p; const a = take(p); a + take(q) }", None),
    "err_two_bindings": ("fn f(v: &Vmm!) u64 { const p = v.pmm; const a = p; const b = p; take(a) + take(b) }", None),
    "err_read_while_live": ("fn f(v: &Vmm!) u64 { const p = v.pmm; const q = p; const a = peek(p); a + take(q) }", None),
    "err_owner_field_while_live": ("fn f(v: &Vmm!) u64 { const p = v.pmm; v.mapped += 1; take(p) }", None),
    "err_owner_whole_while_live": ("fn g(v: &Vmm) u64 { v.mapped }\nfn f(v: &Vmm!) u64 { const p = v.pmm; const m = g(v); m + take(p) }", None),
    # A reborrow stored into an outer holder from an inner block or loop
    # keeps its source frozen after that block ends (review, 2026-12-06).
    "err_escapes_inner_block": ("""fn f(v: &Vmm!) u64 {
    var x = Pmm { free: 1, next: 0 };
    const p = v.pmm; var h = Hold { p: &x! };
    if true { const q = p; h.p = q; }
    const a = take(p); a + take(h.p) }""", None),
    "err_local_owner_field_escapes": ("""fn f(v: &Vmm!) u64 {
    var x = Pmm { free: 1, next: 0 }; var h = Hold { p: &x! };
    var w = Vmm { pmm: v.pmm, mapped: 0 };
    if true { const q = w.pmm; h.p = q; }
    take(w.pmm) + take(h.p) }""", None),
    "err_escapes_loop_body": ("""fn f(v: &Vmm!) u64 {
    const p = v.pmm; var x = Pmm { free: 1, next: 0 }; var h = Hold { p: &x! }; var i: u64 = 0;
    for i < 2 { const q = p; h.p = q; i += 1; }
    take(p) + take(h.p) }""", None),
    "ok_inner_block_ends": ("""fn f(v: &Vmm!) u64 {
    const p = v.pmm; var t: u64 = 0;
    if true { const q = p; t = take(q); }
    t + take(p) }""", 5),
    # A loan ends inside a statement after its holders' last use.
    "ok_same_statement": ("fn f(v: &Vmm!) u64 { const p = v.pmm; const q = p; const a = take(q) + take(p); a }", 5),
    "err_holder_pending": ("fn f(v: &Vmm!) u64 { const p = v.pmm; const q = p; take(p) + take(q) }", None),
    # A view taken by a pending operand keeps `x` borrowed after `r` is dead.
    "err_view_pending": ("""fn sv(a: str, b: u64) u64 { a.len() as u64 + b }
fn rl(s: &String) u64 { 1 }
fn eat(s: String) u64 { 1 }
fn f(v: &Vmm!) u64 { var x = String.from("heap string"); const r: &String = &x; const n = sv(x.as_str(), rl(r) + eat(x)); n }""", None),
    # An explicit receiver borrow `(&x!).m()` is the automatic one of
    # `x.m()` (C3): accepted, and the result keeps `x` exclusively borrowed.
    "ok_explicit_receiver": ("fn f(v: &Vmm!) u64 { var x = Pmm { free: 5, next: 0 }; const r = (&x!).next_mut(); *r = 7; x.next + (&x!).allocate() }", 15),
    "err_explicit_receiver_result_live": ("fn f(v: &Vmm!) u64 { var x = Pmm { free: 5, next: 0 }; const r = (&x!).next_mut(); x.next = 1; *r = 7; *r }", None),
    "err_explicit_receiver_twice": ("fn f(v: &Vmm!) u64 { var x = Pmm { free: 5, next: 0 }; const r = (&x!).next_mut(); const s = (&x!).next_mut(); *r = 1; *s = 2; 0 }", None),
    # A bounded `T` whose trait method takes `self: &Self!` borrows the
    # receiver exclusively for the call, after the arguments (review
    # 2026-12-13: live shared borrows saw the mutation).
    "ok_bounded_receiver": ("fn g[T: Counter](t: T) u64 { var u = t; const a = u.bump(); const b = (&u!).bump(); a + b + (&u).peek() + u.peek() }\nfn f(v: &Vmm!) u64 { g(Pmm { free: 0, next: 0 }) }", 7),
    "err_bounded_receiver_shared_live": ("fn g[T: Counter](t: T) u64 { var u = t; const r = &u; u.bump(); r.peek() }\nfn f(v: &Vmm!) u64 { g(Pmm { free: 0, next: 0 }) }", None),
    "err_bounded_receiver_result_live": ("fn g[T: Counter](t: T) u64 { var u = t; const a = u.get(); u.bump(); *a }\nfn f(v: &Vmm!) u64 { g(Pmm { free: 0, next: 0 }) }", None),
    "err_bounded_receiver_explicit": ("fn g[T: Counter](t: T) u64 { var u = t; const a = (&u).get(); (&u!).bump(); *a }\nfn f(v: &Vmm!) u64 { g(Pmm { free: 0, next: 0 }) }", None),
    "err_bounded_receiver_argument_alias": ("fn g[T: Counter](t: T) u64 { var u = t; u.put(&u) }\nfn f(v: &Vmm!) u64 { g(Pmm { free: 0, next: 0 }) }", None),
    "err_field_twice": ("fn f(v: &Vmm!) u64 { const p = v.pmm; const q = v.pmm; take(p) + take(q) }", None),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    failures = []
    with tempfile.TemporaryDirectory(prefix="quazi-exclusive-reborrows-") as directory:
        root = Path(directory)
        for name, (function, status) in CASES.items():
            path = root / f"{name}.qz"
            path.write_text(PRELUDE + function + "\n" + MAIN)
            built = subprocess.run([qz, "build", "--silent", "--no-incremental", "--no-color", str(path),
                                    "-o", str(root / name)], capture_output=True, text=True, timeout=600)
            text = built.stdout + built.stderr
            if status is None:
                if built.returncode == 0 or "error[S10]" not in text:
                    failures.append(f"{name}: expected S10, got {text[-300:]}")
                continue
            if built.returncode != 0:
                failures.append(f"{name}: build failed: {text[-400:]}")
                continue
            run = subprocess.run([str(root / name)], capture_output=True, timeout=60)
            if run.returncode != status:
                failures.append(f"{name}: exit {run.returncode}, expected {status}")
    assert not failures, "\n".join(failures)
    accepted = sum(status is not None for _, status in CASES.values())
    print(f"PASS exclusive reborrows: {accepted} reborrowing bindings accepted, "
          f"{len(CASES) - accepted} conflicting uses rejected with S10")


if __name__ == "__main__":
    main()
