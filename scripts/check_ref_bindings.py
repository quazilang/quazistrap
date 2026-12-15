#!/usr/bin/env python3
"""Regressions of `ref` bindings in patterns (D-047, plan C5): through a
shared scrutinee a `ref` binding is `&T`, through `&E!` it is `&T!`; it borrows
the referent like any reference (conflicting uses, moves and escapes are S10)
and needs a borrowed scrutinee (S14); `ref` stays an ordinary identifier
elsewhere. Each valid program builds and prints exactly (valgrind-clean when
valgrind is available)."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

LONG = '"a long string that is definitely more than 32 bytes long"'

VALID = {
    "shared_parts": (f"""import std.io.println;
struct P {{ name: String, n: i64 }}
enum E {{ A(String), B(i64) }}
fn main() i32 {{
    const o: Option[String] = Option.Some(String.from({LONG}));
    const l = match &o {{ Some(ref v): v.len(), None: 0 }};
    const p = P {{ name: String.from("abc"), n: 2 }};
    const m = match &p {{ P {{ name: ref nm, n }}: nm.len() + n as usize }};
    const e = E.A(String.from("xyz"));
    const k = match &e {{ A(ref s): s.len(), B(x): x as usize }};
    println("{{l}} {{m}} {{k}} {{o.unwrap().len()}}");
    ret 0;
}}
""", "56 5 3 56\n"),
    "exclusive_parts": (f"""import std.io.println;
struct P {{ name: String, n: i64 }}
fn bump(v: &i32!) void {{ *v += 1; }}
fn grow(t: &String!) void {{ t.push_str("cd"); }}
fn both(nm: &String!, k: &i64!) void {{ nm.push_str("y"); *k += 5; }}
fn main() i32 {{
    var o: Option[i32] = Option.Some(4);
    match &o! {{ Some(ref v): bump(v), None: println("none") }};
    var s: Option[String] = Option.Some(String.from("ab"));
    match &s! {{ Some(ref t): grow(t), None: println("none") }};
    var p = P {{ name: String.from("x"), n: 1 }};
    match &p! {{ P {{ name: ref nm, n: ref k }}: both(nm, k) }};
    println("{{o.unwrap()}} {{s.unwrap()}} {{p.name}} {{p.n}}");
    ret 0;
}}
""", "5 abcd xy 6\n"),
    "reference_parameters": (f"""import std.io.println;
struct Pt {{ x: i64, y: i64 }}
struct P {{ name: String, at: Pt }}
enum Sh {{ Circle(Pt, i64), Named(P) }}
fn area(s: &Sh) i64 {{ ret match s {{ Circle(ref c, r): c.x + r, Named(ref p): p.name.len() as i64 + p.at.y }}; }}
fn shift(s: &Sh!) void {{ match s {{ Circle(ref c, r): c.x += 100, Named(ref p): p.at.y += p.name.len() as i64 }}; }}
fn fld(p: &P!) void {{ match p {{ P {{ name: ref n, at: ref a }}: n.push_str("!") }}; }}
fn gen[T](o: &Option[T]) bool {{ ret match o {{ Some(ref v): true, None: false }}; }}
fn main() i32 {{
    var a = Sh.Circle(Pt {{ x: 1, y: 2 }}, 3);
    var b = Sh.Named(P {{ name: String.from({LONG}), at: Pt {{ x: 0, y: 7 }} }});
    shift(&a!); shift(&b!);
    var p = P {{ name: String.from("q"), at: Pt {{ x: 0, y: 0 }} }};
    fld(&p!);
    const o: Option[String] = Option.Some(String.from("z"));
    println("{{area(&a)}} {{area(&b)}} {{gen(&o)}} {{p.name}}");
    ret 0;
}}
""", "104 119 true q!\n"),
    "returned_through_parameter": (f"""import std.io.println;
fn name(p: &Option[String], d: &String) &String {{ ret match p {{ Some(ref v): v, None: d }}; }}
fn main() i32 {{
    const d = String.from("dflt");
    const o: Option[String] = Option.Some(String.from({LONG}));
    println(name(&o, &d).as_str());
    ret 0;
}}
""", "a long string that is definitely more than 32 bytes long\n"),
    "view_part": (f"""import std.io.println;
struct W {{ s: str, n: i64 }}
fn main() i32 {{ const w = W {{ s: "hello", n: 2 }}; const l = match &w {{ W {{ s: ref v, n }}: v.len() as i64 + n }}; println("{{l}}"); ret 0; }}
""", "7\n"),
    "ref_stays_an_identifier": (f"""fn main() i32 {{ const ref: i32 = 3; ret ref - 3; }}
""", ""),
}

REJECTED = {
    "by_value_scrutinee": (f"""fn main() i32 {{ const o: Option[i32] = Option.Some(4); ret match o {{ Some(ref v): *v, None: 0 }}; }}
""", "S14", 'a `ref` binding needs a borrowed scrutinee'),
    "exclusive_part_and_owner": (f"""fn two(a: &i32!, b: &Option[i32]) i32 {{ ret 0; }}
fn main() i32 {{ var o: Option[i32] = Option.Some(4); ret match &o! {{ Some(ref v): two(v, &o), None: 0 }}; }}
""", "S10", 'cannot use `o` while it is exclusively borrowed'),
    "shared_part_then_exclusive": (f"""fn f(v: &String, o: &Option[String]!) usize {{ ret v.len(); }}
fn main() i32 {{ var o: Option[String] = Option.Some(String.from("ab")); ret match &o {{ Some(ref v): f(v, &o!), None: 0 }} as i32; }}
""", "S10", 'cannot exclusively borrow `o` while it is already borrowed'),
    "move_while_bound": (f"""fn take(o: Option[String]) usize {{ ret 0; }}
fn use2(a: &String, n: usize) usize {{ ret a.len() + n; }}
fn main() i32 {{ const o: Option[String] = Option.Some(String.from("ab")); const n = match &o {{ Some(ref v): use2(v, take(o)), None: 0 }}; ret n as i32; }}
""", "S10", 'cannot move `o`'),
    "stored_past_owner": (f"""import std.io.println;
fn main() i32 {{
    var arr: Array[&String] = Array.new();
    if (true) {{
        const o: Option[String] = Option.Some(String.from({LONG}));
        match &o {{ Some(ref v): arr.push(v), None: println("n") }};
    }}
    println(arr.get(0).as_str());
    ret 0;
}}
""", "S10", 'value `arr` refers to an unavailable owner `o`'),
    "view_stored_past_owner": (f"""import std.io.println;
fn main() i32 {{
    var arr: Array[str] = Array.new();
    if (true) {{
        const o: Option[String] = Option.Some(String.from({LONG}));
        match &o {{ Some(ref v): arr.push(v.as_str()), None: println("n") }};
    }}
    println(arr.get(0));
    ret 0;
}}
""", "S10", 'value `arr` refers to an unavailable owner `o`'),
    "through_local_reference": (f"""import std.io.println;
fn main() i32 {{
    var arr: Array[&String] = Array.new();
    if (true) {{
        const o: Option[String] = Option.Some(String.from({LONG}));
        const r = &o;
        match r {{ Some(ref v): arr.push(v), None: println("n") }};
    }}
    println(arr.get(0).as_str());
    ret 0;
}}
""", "S10", 'value `arr` refers to an unavailable owner `o`'),
    "through_parameter_store": (f"""import std.io.println;
fn keep(o: &Option[String], a: &Array[&String]!) void {{ match o {{ Some(ref v): a.push(v), None: println("n") }}; }}
fn main() i32 {{
    var arr: Array[&String] = Array.new();
    if (true) {{
        const o: Option[String] = Option.Some(String.from({LONG}));
        keep(&o, &arr!);
    }}
    println(arr.get(0).as_str());
    ret 0;
}}
""", "S10", 'value `arr` refers to an unavailable owner `o`'),
    "returned_past_owner": (f"""import std.io.println;
fn name(p: &Option[String], d: &String) &String {{ ret match p {{ Some(ref v): v, None: d }}; }}
fn main() i32 {{
    const d = String.from("dflt");
    var r = &d;
    if (true) {{
        const o: Option[String] = Option.Some(String.from({LONG}));
        r = name(&o, &d);
    }}
    println(r.as_str());
    ret 0;
}}
""", "S10", 'reference `r` refers to an unavailable owner `o`'),
    "closure_escape": (f"""fn mk() fn() usize {{
    const o: Option[String] = Option.Some(String.from("ab"));
    ret match &o {{ Some(ref v): || v.len(), None: || 0 as usize }};
}}
fn main() i32 {{ ret mk()() as i32; }}
""", "S10", 'it borrows `o`, which does not outlive this function'),
}


# The form plan C5 asked for: a `match` yielding a `ref` binding or another
# reference initializes a reference local.
VALID["reference_local_from_match"] = (f"""import std.io.println;
fn main() i32 {{
    const d = String.from("dflt");
    var o: Option[String] = Option.Some(String.from({LONG}));
    const r = match &o {{ Some(ref v): v, None: &d }};
    println("{{r.len()}}");
    o = Option.None;
    const q = match &o {{ Some(ref v): v, None: &d }};
    println(q.as_str());
    var n: Option[i32] = Option.Some(1);
    var z: i32 = 0;
    const m = match &n! {{ Some(ref v): v, None: &z! }};
    *m += 41;
    println("{{n.unwrap()}}");
    ret 0;
}}
""", "56\ndflt\n42\n")
REJECTED["owner_changed_while_bound"] = (f"""import std.io.println;
fn main() i32 {{ var o: Option[String] = Option.Some(String.from("ab")); var d = String.from("d"); const r = match &o {{ Some(ref v): v, None: &d }}; o = Option.None; println(r.as_str()); ret 0; }}
""", "S10", "cannot mutate `o` while it is shared-borrowed")
REJECTED["owner_used_while_exclusive"] = (f"""import std.io.println;
fn main() i32 {{ var o: Option[i32] = Option.Some(4); var z: i32 = 0; const r = match &o! {{ Some(ref v): v, None: &z! }}; println("{{o.unwrap()}}"); *r += 1; ret 0; }}
""", "S10", "cannot use `o` while it is exclusively borrowed")


# Review of C5: `*v` copies the inner reference or view out of a `ref`
# binding (also `*q` of `q = &w.s` without `ref`) and keeps its owner; a
# whole-scrutinee `ref` on a borrowed enum is a read.
REJECTED["copied_inner_reference"] = (f"""import std.io.println;
fn main() i32 {{
    var keep: Array[&String] = Array.new();
    if (true) {{
        const own = String.from({LONG});
        const o: Option[&String] = Option.Some(&own);
        match &o {{ Some(ref v): keep.push(*v), None: println("n") }};
    }}
    for x : &keep {{ println(x.as_str()); }}
    ret 0;
}}
""", "S10", "value `keep` refers to an unavailable owner `own`")
REJECTED["copied_inner_view"] = (f"""import std.io.println;
fn main() i32 {{
    var keep: Array[str] = Array.new();
    if (true) {{
        const own = String.from({LONG});
        const o: Option[str] = Option.Some(own.as_str());
        match &o {{ Some(ref v): keep.push(*v), None: println("n") }};
    }}
    println(keep.get(0));
    ret 0;
}}
""", "S10", "value `keep` refers to an unavailable owner `own`")
REJECTED["copied_view_field_reference"] = (f"""import std.io.println;
struct W {{ s: str, n: i64 }}
fn main() i32 {{
    var keep: Array[str] = Array.new();
    if (true) {{
        const own = String.from({LONG});
        const w = W {{ s: own.as_str(), n: 1 }};
        const q = &w.s; keep.push(*q);
    }}
    println(keep.get(0));
    ret 0;
}}
""", "S10", "value `keep` refers to an unavailable owner `own`")
VALID["whole_borrowed_enum"] = (f"""fn f(x: &Option[i32]) i32 {{ ret 1; }}
fn main() i32 {{ var o: Option[i32] = Option.Some(3); ret match &o {{ ref y: f(y) - 1 }}; }}
""", "")


def build(qz, root, name, source):
    # Linking libc gives programs libc's allocator, which valgrind tracks.
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n\n[build]\nentry="src/main.qz"\n'
                                     '\n[target.x86_64-linux.link]\nlibc = true\n')
    (path / "src/main.qz").write_text(source)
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
    with tempfile.TemporaryDirectory(prefix="quazi-ref-bindings-") as directory:
        root = Path(directory)
        for name, (source, code, message) in REJECTED.items():
            built, _ = build(qz, root, f"rejected_{name}", source)
            text = built.stdout + built.stderr
            if built.returncode == 0 or f"error[{code}]" not in text or message not in text:
                failures.append(f"rejected {name}: expected {code} {message!r}, got {text[-300:]!r}")
        for name, (source, expected) in VALID.items():
            built, binary = build(qz, root, name, source)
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
    assert not failures, "\n".join(failures)
    print(f"PASS ref bindings: {len(VALID)} programs exact, {len(REJECTED)} rejected "
          f"(valgrind: {'yes' if valgrind else 'no'})")


if __name__ == "__main__":
    main()
