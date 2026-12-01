#!/usr/bin/env python3
"""Check D-037 item 3: aggregates holding borrows (`str` views, `&T`, `&T!`,
`Option[&T]`, enum payloads) stay correctly borrowed when they are moved,
assigned, stored in other aggregates or arrays, passed through and returned
from functions and methods, produced by `if`/`match`, swapped, or assigned in
an inner scope. Every `err_*` program then touches the owner while the
transferred holder is still used and must be rejected with S10; the same
program without that access (`ok_*`) must build and run."""

import argparse
import subprocess
import tempfile
from pathlib import Path

KINDS = {
    "view": dict(decl="struct H { v: str }", owner='var o = String.from("abc"); var z = String.from("zz");',
                 make=lambda o: f"H {{ v: {o}.as_str() }}", touch='o.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz");',
                 use=lambda h: f"{h}.v.len() as i32", ty="H"),
    "ref": dict(decl="struct H { r: &i32 }", owner="var o: i32 = 1; var z: i32 = 0;",
                make=lambda o: f"H {{ r: &{o} }}", touch="o = 2;", use=lambda h: f"*{h}.r", ty="H"),
    "excl": dict(decl="struct H { r: &i32! }", owner="var o: i32 = 1; var z: i32 = 0;",
                 make=lambda o: f"H {{ r: &{o}! }}", touch="const t = o;", use=lambda h: f"*{h}.r", ty="H"),
    "opt": dict(decl="", owner="var o: i32 = 1; var z: i32 = 0;",
                make=lambda o: f"Some(&{o})", touch="o = 2;",
                use=lambda h: f"match {h} {{ Some(r) => *r, None => 0 }}", ty="Option[&i32]"),
    "enum": dict(decl="enum H { Has(&i32), No }", owner="var o: i32 = 1; var z: i32 = 0;",
                 make=lambda o: f"H.Has(&{o})", touch="o = 2;",
                 use=lambda h: f"match {h} {{ Has(r) => *r, No => 0 }}", ty="H"),
}

def ops(k):
    ty, make, use, touch = k["ty"], k["make"], k["use"], k["touch"]
    return {
        "move": ("", f"const h = {make('o')}; const h2 = h; TOUCH ret {use('h2')};"),
        "assign": ("", f"const h = {make('o')}; var h2: {ty} = {make('z')}; h2 = h; TOUCH ret {use('h2')};"),
        "store": (f"struct W {{ h: {ty} }}", f"const h = {make('o')}; const w = W {{ h: h }}; TOUCH ret {use('w.h')};"),
        "store_literal": (f"struct W {{ h: {ty} }}", f"const w = W {{ h: {make('o')} }}; TOUCH ret {use('w.h')};"),
        "push": ("", f"var a: Array[{ty}] = Array.new(); a.push({make('o')}); TOUCH ret a.len() as i32;"),
        "return": (f"fn pass(h: {ty}) {ty} {{ ret h; }}", f"const h2 = pass({make('o')}); TOUCH ret {use('h2')};"),
        "param_store": (f"struct W {{ h: {ty} }}\nfn put(dst: &W!, h: {ty}) void {{ dst.h = h; }}",
                        f"var w = W {{ h: {make('z')} }}; put(&w!, {make('o')}); TOUCH ret {use('w.h')};"),
        "wrap_return": (f"struct W {{ h: {ty} }}\nfn wrap(h: {ty}) W {{ ret W {{ h: h }}; }}",
                        f"const w = wrap({make('o')}); TOUCH ret {use('w.h')};"),
        "unwrap_return": (f"struct W {{ h: {ty} }}\nfn unwrap(w: W) {ty} {{ ret w.h; }}",
                          f"const h = unwrap(W {{ h: {make('o')} }}); TOUCH ret {use('h')};"),
        "generic_id": (f"fn id[T](v: T) T {{ ret v; }}", f"const h2 = id({make('o')}); TOUCH ret {use('h2')};"),
        "if_expr": ("", f"const c = true; const h2 = if c {{ {make('o')} }} else {{ {make('z')} }}; TOUCH ret {use('h2')};"),
        "match_move": ("", f"const m: Option[{ty}] = Some({make('o')}); const h2 = match m {{ Some(v) => v, None => {make('z')} }}; TOUCH ret {use('h2')};"),
        "swap": ("", f"var a1: {ty} = {make('z')}; var a2: {ty} = {make('o')}; const t = a1; a1 = a2; a2 = t; TOUCH ret {use('a1')};"),
        "method_take": (f"struct W {{ h: {ty} }}\nimpl W {{ fn take(self: W) {ty} {{ ret self.h; }} }}",
                        f"const w = W {{ h: {make('o')} }}; const h2 = w.take(); TOUCH ret {use('h2')};"),
        "inner_scope": ("", f"var h2: {ty} = {make('z')}; if true {{ var q: i32 = 0; h2 = {make('o')}; }} TOUCH ret {use('h2')};"),
    }



EXTRA = {
    "err_match_temporary_rewrap": "struct H { r: &i32! }\nfn main() i32 { var o: i32 = 1; var z: i32 = 0; const h = match Some(H { r: &o! }) { Some(x) => H { r: x.r }, None => H { r: &z! } }; const t = o; *h.r = 5; ret t; }\n",
    "err_match_temporary_scrutinee": "struct H { r: &i32! }\nfn main() i32 { var o: i32 = 1; var z: i32 = 0; const h = match Some(H { r: &o! }) { Some(x) => x, None => H { r: &z! } }; const t = o; *h.r = 5; ret t; }\n",
    "err_match_temporary_string": "struct H { r: &String! }\nfn main() i32 { var s = String.from(\"abc\"); var u = String.from(\"u\"); const h = match Some(H { r: &s! }) { Some(x) => x, None => H { r: &u! } }; const v = s.as_str(); h.r.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); const w = String.from(\"QQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQ\"); ret if v == \"abc\" { 0 } else { 42 }; }\n",
    "err_receiver_temporary_chain": "enum E { A(&i32!), B }\nfn main() i32 { var o: i32 = 1; const h = Some(E.A(&o!)).unwrap(); const t = o; ret t + match h { A(r) => *r, B => 0 }; }\n",
    "err_receiver_temporary_take": "struct H { r: &i32! }\nstruct W { h: H }\nimpl W { fn take(self: W) H { ret self.h; } }\nfn mk(p: &i32!) W { ret W { h: H { r: p } }; }\nfn main() i32 { var o: i32 = 1; const h = mk(&o!).take(); const t = o; *h.r = 5; ret t; }\n",
    "err_receiver_temporary_unwrap": "struct H { r: &String! }\nfn main() i32 { var s = String.from(\"abc\"); const h = Some(H { r: &s! }).unwrap(); const v = s.as_str(); h.r.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); const w = String.from(\"QQQ\"); ret v.len() as i32 + (s.len() as i32); }\n",
    "err_receiver_temporary_unwrap_int": "struct H { r: &i32! }\nfn main() i32 { var o: i32 = 1; const h = Some(H { r: &o! }).unwrap(); const t = o; *h.r = 5; ret t; }\n",
    "err_receiver_temporary_unwrap_or": "struct H { r: &i32! }\nfn main() i32 { var o: i32 = 1; var z: i32 = 0; const h = Some(H { r: &o! }).unwrap_or(H { r: &z! }); const t = o; *h.r = 5; ret t; }\n",
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    failures = []
    count = 0
    with tempfile.TemporaryDirectory(prefix="quazi-aggregate-transfers-") as directory:
        for kind, k in KINDS.items():
            for op, (extra, body) in ops(k).items():
                if kind == "view" and op == "inner_scope":
                    continue
                for variant in ("err", "ok"):
                    touch = k["touch"] if variant == "err" else ""
                    source = f"{k['decl']}\n{extra}\nfn main() i32 {{ {k['owner']} {body.replace('TOUCH', touch)} }}\n"
                    path = Path(directory) / f"{variant}_{kind}_{op}.qz"
                    path.write_text(source)
                    result = subprocess.run([qz, "run", "--silent", "--no-incremental", str(path)], cwd=directory,
                                            capture_output=True, text=True, timeout=600)
                    text = result.stdout + result.stderr
                    count += 1
                    if variant == "err" and "error[S10]" not in text:
                        failures.append(f"{path.name}: expected S10, got {text[-300:]}\n{source}")
                    if variant == "ok" and "error[" in text:
                        failures.append(f"{path.name}: expected success, got {text[-300:]}\n{source}")
        # Exclusive capabilities reaching a holder through a temporary
        # `match` scrutinee or method receiver.
        for name, source in EXTRA.items():
            path = Path(directory) / f"{name}.qz"
            path.write_text(source)
            result = subprocess.run([qz, "run", "--silent", "--no-incremental", str(path)], cwd=directory,
                                    capture_output=True, text=True, timeout=600)
            count += 1
            if "error[S10]" not in result.stdout + result.stderr:
                failures.append(f"{name}: expected S10\n{source}")
    assert not failures, "\n".join(failures)
    print(f"PASS aggregate transfers: {count} programs (74 transfers rejected when the owner is touched and "
          f"accepted otherwise, {len(EXTRA)} temporary-capability cases)")


if __name__ == "__main__":
    main()
