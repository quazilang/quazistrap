#!/usr/bin/env python3
"""Check match ownership (borrow audit round 2, plan C20p-C20s, C20ab): a
by-value `match` consumes every owned scrutinee (strings, structs, arrays,
parameters, fields), its bindings own their parts and may move them on; a
closure capturing a binding owns it; a struct pattern binds inline fixed-array
fields whole; a destructured struct with a `free` hook stays whole (its
bindings cannot move or be captured); guards cannot move; a struct pattern
through a reference binds only plain `Copy` fields. Programs link libc and
also run under valgrind (libc allocator) when valgrind is available."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

LONG = '"a long string that is definitely more than 32 bytes long"'

PRELUDE = f"""import std.io.println;
struct Job {{ id: i64, label: String }}
struct Owned {{ id: i64, label: String }}
impl Owned {{ pub fn free(self: Owned) void {{ println("free {{self.id}}"); }} }}
struct Q {{ id: i64, a: [String; 2] }}
struct N {{ id: i64, a: [i64; 3] }}
enum E {{ A(String, String), B }}
enum HE {{ A(String), B }}
impl HE {{ pub fn free(self: HE) void {{ println("free he"); }} }}
fn take(s: String) usize {{ ret s.len(); }}
fn job() Job {{ ret Job {{ id: 3, label: String.from({LONG}) }}; }}
"""

VALID = {
    # C20q: a closure capturing a consumed binding owns it.
    "closure_escapes_arm": (f"""fn mk(o: Option[String]) fn() usize {{
    ret match o {{ Some(x): || x.len(), None: || 0 }};
}}
fn main() i32 {{
    const f = mk(Option.Some(String.from({LONG})));
    const o: Option[String] = Option.Some(String.from({LONG}));
    const g: fn() usize = match o {{ Some(x): || x.len(), None: || 0 }};
    const e = E.A(String.from({LONG}), String.from("b"));
    const h: fn() usize = match e {{ A(x, y): || x.len() + y.len(), B: || 0 }};
    println("{{}} {{}} {{}}", f(), g(), h());
    ret 0;
}}
""", "56 56 57\n"),
    # C20r: struct, string, whole-binding, parameter and field scrutinees.
    "owned_scrutinees": (f"""struct H {{ j: Job, k: i32 }}
fn by_parameter(j: Job) usize {{ ret match j {{ Job {{ id, label }}: take(label) + id as usize }}; }}
fn whole(s: String) usize {{ ret match s {{ t: take(t) }}; }}
fn main() i32 {{
    const a = by_parameter(job());
    const j = job();
    const b = match j {{ Job {{ id, label }}: take(label) }};
    const c = match job() {{ Job {{ id, .. }}: id as usize }};
    const h = H {{ j: job(), k: 1 }};
    const d = match h.j {{ Job {{ id, label }}: take(label) }};
    const s = String.from({LONG});
    const e = match s {{ t: take(t) }};
    var keep: Array[String] = Array.new();
    const u = String.from({LONG});
    match u {{ t: keep.push(t) }};
    println("{{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}}", a, b, c, d, e, whole(String.from("xy")), keep.len(), h.k);
    ret 0;
}}
""", "59 56 3 56 56 2 1 1\n"),
    # C20r: inline fixed-array fields are bound whole.
    "inline_array_fields": (f"""fn words(q: Q) usize {{ ret match q {{ Q {{ id, a }}: a[0].len() + a[1].len() }}; }}
fn numbers(n: N) i64 {{ ret match n {{ N {{ id, a }}: a[0] + a[2] + id }}; }}
fn moved(q: Q) usize {{ ret match q {{ Q {{ id, .. }}: id as usize }}; }}
fn main() i32 {{
    println("{{}} {{}} {{}}", words(Q {{ id: 1, a: [String.from({LONG}), String.from("bb")] }}),
        numbers(N {{ id: 2, a: [10, 20, 30] }}), moved(Q {{ id: 7, a: [String.from({LONG}), String.from("c")] }}));
    ret 0;
}}
""", "58 42 7\n"),
    # C20r: a hooked struct stays whole; its bindings can be read.
    "hooked_struct_read": (f"""fn size(item: Owned) usize {{ ret match item {{ Owned {{ id, label }}: label.len() + id as usize }}; }}
fn main() i32 {{
    println("{{}}", size(Owned {{ id: 1, label: String.from({LONG}) }}));
    const o: Option[Owned] = Option.Some(Owned {{ id: 2, label: String.from("ab") }});
    const n = match o {{ Some(Owned {{ id, label }}): label.len(), None: 0 }};
    println("{{}}", n);
    ret 0;
}}
""", "free 1\n57\nfree 2\n2\n"),
    # C20ae: a closure capturing a fat `str` pattern binding copies both
    # of its slots.
    "closure_captures_str_binding": ("""fn f(o: Option[str]) usize { ret match o { Some(x): (|| x.len())(), None: 0 }; }
fn main() i32 {
    const o: Option[str] = Option.Some("abcd");
    const h: fn() usize = match o { Some(x): || x.len(), None: || 0 };
    println("{f(o)} {h()}");
    ret 0;
}
""", "4 4\n"),
    # C20ai, C20am: a hooked enum stays whole; the hook runs once, then its
    # payload and storage are released.
    "hooked_enum_read": (f"""fn size(e: HE) usize {{ ret match e {{ A(s): s.len(), B: 0 }}; }}
fn main() i32 {{
    println("{{}}", size(HE.A(String.from({LONG}))));
    const b = HE.B;
    const c = HE.A(String.from({LONG}));
    ret 0;
}}
""", "free he\n56\nfree he\nfree he\n"),
    # C20s: a plain `Copy` binding captured by a returned closure borrows nothing.
    "copy_binding_closure": ("""enum K { A(i64), B }
struct P { a: i64, b: i64 }
fn f(e: K) fn() i64 { ret match e { A(n): || n, B: || 0 }; }
fn g(p: P) fn() i64 { ret match p { P { a, b }: || a + b }; }
fn h(j: Job) fn() usize { ret match j { Job { id, label }: || label.len() + id as usize }; }
fn main() i32 {
    const x = f(K.A(4));
    const y = g(P { a: 1, b: 2 });
    const z = h(job());
    println("{} {} {}", x(), y(), z());
    ret 0;
}
""", "4 3 59\n"),
    # C20p: a guard may borrow; the arm moves.
    "guard_borrows": (f"""fn main() i32 {{
    const o: Option[String] = Option.Some(String.from({LONG}));
    const n: usize = match o {{ Some(x) if x.len() > 3: take(x), Some(y): y.len(), None: 0 }};
    println("{{}}", n);
    ret 0;
}}
""", "56\n"),
    # Review of round 2: fresh scrutinee values (a cast, a struct literal, an
    # `if`, an array literal) are consumed too.
    "fresh_scrutinee_forms": (f"""struct P2 {{ a: String, b: String }}
fn main() i32 {{
    const c = true;
    const s = String.from({LONG});
    const u = String.from({LONG});
    const v = String.from({LONG});
    const a = match (s as String) {{ t: take(t) }};
    const b = match (P2 {{ a: String.from({LONG}), b: String.from({LONG}) }}) {{ P2 {{ a, b }}: take(a) }};
    const d = match (if (c) {{ u }} else {{ v }}) {{ t: take(t) }};
    const e = match [String.from({LONG}), String.from({LONG})] {{ x: x[0].len() }};
    println("{{a}} {{b}} {{d}} {{e}}");
    ret 0;
}}
""", "56 56 56 56\n"),
    # A closure over a `ref` binding of a borrowed scrutinee borrows it.
    "borrowed_binding_closure": (f"""fn main() i32 {{
    const s = String.from({LONG});
    const g: fn() usize = match &s {{ ref t: || t.len() }};
    println("{{}} {{}}", g(), s.len());
    ret 0;
}}
""", "56 56\n"),
    # A generic struct pattern binds fields at the instance's offsets.
    "generic_struct_pattern_offsets": (f"""struct G[T] {{ v: T, n: i64, w: T }}
fn mid[T](g: G[T]) i64 {{ ret match g {{ G {{ v: _, n, w: _ }}: n }}; }}
fn first[T](g: G[T]) T {{ ret match g {{ G {{ v, n, w }}: v }}; }}
fn main() i32 {{
    const a = mid(G {{ v: "abc", n: 8, w: "defgh" }});
    const gs = G {{ v: "abc", n: 8, w: "defgh" }};
    const b = match gs {{ G {{ v, n, w }}: v.len() + w.len() + n as usize }};
    const c = first(G {{ v: [String.from({LONG}), String.from({LONG})], n: 7, w: [String.from({LONG}), String.from({LONG})] }});
    const d = mid(G {{ v: [String.from({LONG}), String.from({LONG})], n: 7, w: [String.from({LONG}), String.from({LONG})] }});
    println("{{a}} {{b}} {{}} {{d}}", c[1].len());
    ret 0;
}}
""", "8 16 56 7\n"),
    # C20bf (audit round 3): a `?` in a guard destroys the consumed scrutinee.
    "guard_try_destroys_scrutinee": (f"""fn opt(b: bool) Option[i64] {{ if (b) {{ ret Option.Some(1); }} ret Option.None; }}
fn g(b: bool) Option[usize] {{
    const o: Option[String] = Option.Some(String.from({LONG}));
    const n = match o {{ Some(s) if opt(b)? > 0: s.len(), _: 0 }};
    ret Option.Some(n);
}}
fn h(b: bool) Option[usize] {{
    const w = Owned {{ id: 5, label: String.from({LONG}) }};
    const n = match w {{ Owned {{ id, label }} if opt(b)? > 0: label.len() + id as usize, _: 0 }};
    ret Option.Some(n);
}}
fn main() i32 {{
    const a = g(false);
    const b = g(true);
    const c = h(false);
    const d = h(true);
    println("{{}} {{}}", b.unwrap(), d.unwrap());
    ret 0;
}}
""", "free 5\nfree 5\n56 61\n"),
}

REJECTED = {
    # Review of round 2: a hooked value's part stays whole, also through a
    # field of a binding and through `?`.
    "hooked_binding_field_moved": (f"""struct HJ {{ j: Job, n: i64 }}
impl HJ {{ pub fn free(self: HJ) void {{ println("free hj"); }} }}
fn main() i32 {{
    const o: Option[HJ] = Option.Some(HJ {{ j: job(), n: 2 }});
    const n = match o {{ Some(HJ {{ j, n }}): take(j.label), None: 0 }};
    ret n as i32;
}}
""", "S10", "cannot move `j.label` out of `HJ`, which has a `free` hook"),
    "hooked_payload_try": (f"""enum HR2 {{ A(Result[String, i64]), B }}
impl HR2 {{ pub fn free(self: HR2) void {{ println("free hr2"); }} }}
fn q(e: HR2) Result[usize, i64] {{ const n = match e {{ A(r): r?.len(), B: 0 }}; ret Ok(n); }}
fn main() i32 {{ ret q(HR2.A(Ok(String.from({LONG})))).unwrap() as i32; }}
""", "S10", "cannot move `r` out of `HR2`, which has a `free` hook"),
    # `r?` moves `r` whatever uses the result.
    "try_moves_operand": (f"""fn f(r: Result[String, i64]) Result[usize, i64] {{ const n = r?.len(); const m = r?.len(); ret Ok(n + m); }}
fn main() i32 {{ ret f(Ok(String.from({LONG}))).unwrap() as i32; }}
""", "S10", "use of moved value 'r'"),
    "guard_moves_binding": (f"""fn consume(s: String) bool {{ ret s.len() > 100; }}
fn main() i32 {{
    const o: Option[String] = Option.Some(String.from({LONG}));
    const n: usize = match o {{ Some(x) if consume(x): 1, Some(y): y.len(), None: 0 }};
    ret n as i32;
}}
""", "S10", "cannot move `x` in a match guard"),
    "guard_moves_outer": (f"""fn consume(s: String) bool {{ ret s.len() > 100; }}
fn main() i32 {{
    const t = String.from({LONG});
    const k: i32 = 5;
    const n: usize = match k {{ 5 if consume(t): 1, _: t.len() }};
    ret n as i32;
}}
""", "S10", "cannot move `t` in a match guard"),
    "guard_captures_binding": (f"""fn main() i32 {{
    const o: Option[String] = Option.Some(String.from({LONG}));
    const n: usize = match o {{ Some(x) if (|| x.len() > 3)(): 1, Some(y): y.len(), None: 0 }};
    ret n as i32;
}}
""", "S10", "cannot move `x` in a match guard"),
    "guard_moves_field": (f"""struct P2 {{ a: String, b: String }}
fn consume(s: String) bool {{ ret s.len() > 100; }}
fn main() i32 {{
    const p = P2 {{ a: String.from({LONG}), b: String.from({LONG}) }};
    const k: i32 = 5;
    const n: usize = match k {{ 5 if consume(p.a): 1, _: p.a.len() }};
    ret n as i32;
}}
""", "S10", "cannot move `p.a` in a match guard"),
    "hooked_binding_moved": (f"""fn f(j: Owned) usize {{ ret match j {{ Owned {{ id, label }}: take(label) }}; }}
fn main() i32 {{ ret f(Owned {{ id: 3, label: String.from({LONG}) }}) as i32; }}
""", "S10", "cannot move `label` out of `Owned`, which has a `free` hook"),
    "hooked_binding_captured": (f"""fn f(j: Owned) fn() usize {{ ret match j {{ Owned {{ id, label }}: || label.len() }}; }}
fn main() i32 {{ const g = f(Owned {{ id: 3, label: String.from({LONG}) }}); ret g() as i32; }}
""", "S10", "a closure cannot capture `label`"),
    "hooked_enum_payload_moved": (f"""fn f(e: HE) usize {{ ret match e {{ A(s): take(s), B: 0 }}; }}
fn main() i32 {{ ret f(HE.A(String.from({LONG}))) as i32; }}
""", "S10", "cannot move `s` out of `HE`, which has a `free` hook"),
    "borrowed_struct_field": (f"""fn steal(p: &Job) String {{ ret match p {{ Job {{ id, label }}: label }}; }}
fn main() i32 {{ const j = job(); const s = steal(&j); ret s.len() as i32; }}
""", "S10", "a borrowed struct's field can be bound only when it is a plain `Copy` value"),
    "borrowed_struct_field_exclusive": (f"""fn main() i32 {{
    var j = job();
    const n = match &j! {{ Job {{ id, label }}: take(label) }};
    ret n as i32;
}}
""", "S10", "a borrowed struct's field can be bound only when it is a plain `Copy` value"),
    "use_after_struct_match": ("""fn main() i32 {
    const j = job();
    const n = match j { Job { id, label }: take(label) };
    ret (n as i64 + j.id) as i32;
}
""", "S10", "use of moved value 'j'"),
    "borrowed_bare_binding_non_copy": (f"""fn bad() fn() usize {{
    const s = String.from({LONG});
    ret match &s {{ t: || t.len() }};
}}
fn main() i32 {{ const g = bad(); ret g() as i32; }}
""", "S10", "can be bound by value only when it is `Copy`"),
}


def build(qz, root, name, body):
    # Linking libc gives programs libc's allocator, which valgrind tracks.
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n\n[build]\nentry="src/main.qz"\n'
                                     '\n[target.x86_64-linux.link]\nlibc = true\n')
    (path / "src/main.qz").write_text(PRELUDE + body)
    binary = root / f"{name}.bin"
    result = subprocess.run([qz, "build", "--silent", "--no-incremental", "--no-color", "-o", str(binary)],
                            cwd=path, text=True, capture_output=True, timeout=600)
    return result, binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    valgrind = shutil.which("valgrind")
    failures = []
    with tempfile.TemporaryDirectory(prefix="quazi-match-ownership-") as directory:
        root = Path(directory)
        for name, (body, expected) in VALID.items():
            built, binary = build(qz, root, name, body)
            if built.returncode != 0:
                failures.append(f"{name}: build failed {(built.stdout + built.stderr)[-400:]!r}")
                continue
            run = subprocess.run([str(binary)], text=True, capture_output=True, timeout=60)
            if run.returncode != 0 or run.stdout != expected:
                failures.append(f"{name}: expected {expected!r}, got {(run.stdout + run.stderr)[-300:]!r}")
            if valgrind:
                checked = subprocess.run([valgrind, "-q", "--leak-check=full", "--error-exitcode=9", str(binary)],
                                         text=True, capture_output=True, timeout=300)
                if checked.returncode != 0:
                    failures.append(f"{name}: valgrind {checked.stderr[-300:]!r}")
        for name, (body, code, message) in REJECTED.items():
            built, _ = build(qz, root, f"rejected_{name}", body)
            text = built.stdout + built.stderr
            if built.returncode == 0 or f"error[{code}]" not in text or message not in text:
                failures.append(f"rejected {name}: expected {code} {message!r}, got {text[-300:]!r}")
    assert not failures, "\n".join(failures)
    print(f"PASS match ownership: {len(VALID)} consuming/capturing programs exact "
          f"(valgrind: {'yes' if valgrind else 'no'}), {len(REJECTED)} unsafe matches rejected")


if __name__ == "__main__":
    main()
