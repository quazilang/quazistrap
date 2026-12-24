#!/usr/bin/env python3
"""Check plan item 48: closures take and return owned values. A closure
owns its by-value parameters like a named function: it destroys each one
exactly once unless the body moves it (also conditionally, or one field of
it); an owned result moves to the caller. Owned parameters cannot be
returned as views, moved twice, or (for captures) moved out of the
closure. Programs run natively and from a QZI library."""

import argparse
import subprocess
import tempfile
from pathlib import Path

PRELUDE = """import std.io.println;
struct Tok { id: i32 }
impl Tok { fn free(self: Tok) void { println("drop {self.id}"); } }
struct P2 { a: Tok, b: Tok }
fn take(t: Tok) i32 { ret t.id; }
struct W { f: fn() i32 }
fn vcount(...xs: Tok) usize { ret xs.len(); }
fn f(...xs: i32) i32 { ret 99; }
fn vfive() i32 { ret 5; }
impl Display for Tok { fn to_string(self: &Tok) String { ret self.id.to_string(); } }
fn vshow(...ds: Display) void { println("show {ds.len()}"); }
fn vshow_owned(...xs: Tok) void { vshow(xs[0].id, xs[1].id); println("after"); }
fn vgen[T](...xs: T) void { println("g {xs.len()}"); }
fn vboom(n: i32) void { if n == 2 { panic("boom"); } }
fn vpanic(...xs: Tok) i32 { for x : xs { println("it {x.id}"); vboom(x.id); } ret 0; }
fn vpanic_worker() i32 { ret vpanic(Tok { id: 1 }, Tok { id: 2 }, Tok { id: 3 }); }
fn vinner(...xs: Tok) usize { ret xs.len(); }
fn vfwd(...xs: Tok) usize { ret vinner(...xs); }
fn veat(...xs: Tok) i32 { var s: i32 = 0; for x : xs { s += take(x); } ret s; }
fn vbreak(...xs: Tok) i32 { for x : xs { if x.id == 1 { break; } } ret 0; }
fn vsum(...fs: fn() i32) i32 { var t: i32 = 0; for i: 0..fs.len() { t += (fs[i])(); } ret t; }
fn veach(...fs: fn() i32) i32 { var t: i32 = 0; for f : fs { t += f(); } ret t; }
fn vslice(fs: [fn() i32]) i32 { ret (fs[0])(); }
fn vfirst(...fs: fn() i32) i32 { ret vslice(fs); }
fn callf(g: fn() i32) i32 { ret g(); }
trait Get { fn get(self: &Self) i32; }
impl Get for Tok { fn get(self: &Tok) i32 { ret self.id; } }
fn gmap[T](f: fn(T) T, x: T) T { ret f(x); }
fn gmap2[T](x: T, f: fn(T) T) T { ret f(x); }
fn conv[T, U](x: T, f: fn(T) U) U { ret f(x); }
fn gref[T](f: fn(&T) &T, x: &T) &T { ret f(x); }
"""

# name: (main body, expected output)
VALID = {
    # C10 (2026-12-13): every documented parameter/result kind.
    "signature_kinds": ('const s = String.from("abcd"); const k: fn(&String) i32 = |x| x.len() as i32; '
                        'const v: fn(str) str = |x| x; var n: i32 = 0; const w: fn(&i32!) void = |r| *r = 7; w(&n!); '
                        'const r: fn(&i32) &i32 = |x| x; const a: fn([i32; 2]) i32 = |x| x[1]; '
                        'const g: fn(fn() i32) i32 = |h| h(); const d: fn() dyn Get = || Tok { id: 3 }; '
                        'const o: fn(Option[String]) usize = |x| match x { Some(t): t.len(), None: 0 }; '
                        'const c: fn(i32) fn(i32) i32 = |p| |q| p + q; '
                        'const r1 = k(&s); const r2 = v("ab").len(); const r3 = *r(&n); const r4 = a([1, 2]); '
                        'const r5 = g(|| 5); const r6 = d().get(); const r7 = o(Some(String.from("xyz"))); '
                        'const r8 = c(1)(2); println("k {r1} {r2} {n} {r3} {r4} {r5} {r6} {r7} {r8}");',
                        "drop 3\nk 4 2 7 7 2 5 3 3 3\n"),
    "param_dropped": ('const f: fn(Tok) i32 = |t| t.id; println("r {f(Tok { id: 1 })}");', "drop 1\nr 1\n"),
    "result_moved": ('const f: fn(i32) Tok = |n| Tok { id: n }; const t = f(2); println("r {t.id}");', "r 2\ndrop 2\n"),
    "param_returned": ('const f: fn(Tok) Tok = |t| t; const t = f(Tok { id: 3 }); println("r {t.id}");', "r 3\ndrop 3\n"),
    "result_discarded": ('const f: fn(i32) Tok = |n| Tok { id: n }; f(4); println("end");', "drop 4\nend\n"),
    "two_params": ('const f: fn(Tok, Tok) i32 = |a, b| a.id + b.id; println("r {f(Tok { id: 5 }, Tok { id: 6 })}");',
                   "drop 6\ndrop 5\nr 11\n"),
    "param_consumed": ('const f: fn(Tok) i32 = |t| take(t); println("r {f(Tok { id: 7 })}");', "drop 7\nr 7\n"),
    "conditional_move": ('const f: fn(Tok) i32 = |t| if t.id > 1 { take(t) } else { 0 }; '
                         'println("r {f(Tok { id: 1 })} {f(Tok { id: 2 })}");', "drop 1\ndrop 2\nr 0 2\n"),
    "field_moved": ('const f: fn(P2) Tok = |p| p.a; const t = f(P2 { a: Tok { id: 1 }, b: Tok { id: 2 } }); '
                    'println("r {t.id}");', "drop 2\nr 1\ndrop 1\n"),
    "field_conditional": ('const f: fn(P2) i32 = |p| if p.a.id > 0 { take(p.a) } else { 0 }; '
                          'println("r {f(P2 { a: Tok { id: 1 }, b: Tok { id: 2 } })}");', "drop 1\ndrop 2\nr 1\n"),
    "array_param": ('const f: fn(Array[Tok]) usize = |a| a.len(); var a: Array[Tok] = Array.new(); '
                    'a.push(Tok { id: 1 }); a.push(Tok { id: 2 }); println("r {f(a)}");', "drop 2\ndrop 1\nr 2\n"),
    "fixed_array_param": ('const f: fn([Tok; 2]) i32 = |a| a[0].id; println("r {f([Tok { id: 1 }, Tok { id: 2 }])}");',
                          "drop 1\ndrop 2\nr 1\n"),
    "option_param": ('const f: fn(Option[Tok]) i32 = |o| match o { Some(t): t.id, None: 0 }; '
                     'println("r {f(Some(Tok { id: 3 }))}");', "drop 3\nr 3\n"),
    "higher_order": ('const t = apply(|x| x, Tok { id: 4 }); println("r {t.id}");', "r 4\ndrop 4\n"),
    # A generic callee without type arguments fixes `T` from the other
    # arguments before checking the closure.
    "generic_scalar": ('println("r {gmap(|a| a + 1, 3)} {gmap2(3, |a| a * 2)}");', "r 4 6\n"),
    "generic_two_params": ('const s = conv(3, |a| a.to_string()); println("{s}");', "3\n"),
    "generic_owned": ('const t = gmap(|a| a, Tok { id: 5 }); println("r {t.id}");', "r 5\ndrop 5\n"),
    "generic_reference": ('const x: i32 = 3; const r = gref(|a| a, &x); println("r {*r}");', "r 3\n"),
    # `fn` values and trait objects as closure parameters and results.
    "fn_parameter": ('const call: fn(fn() i32) i32 = |g| g(); const t = Tok { id: 1 }; println("r {call(|| t.id)}");',
                     "drop 1\nr 1\n"),
    "fn_result": ('const mk: fn(i32) fn() i32 = |n| || n + 1; const g = mk(4); println("r {g()}");', "r 5\n"),
    "fn_result_capturing_view": ('const x: i32 = 5; const r = &x; const mk: fn(i32) fn() i32 = |n| || *r + n; '
                                 'const g = mk(1); println("r {g()}");', "r 6\n"),
    "dyn_parameter": ('const use_dyn: fn(dyn Get) i32 = |d| d.get(); println("r {use_dyn(Tok { id: 2 })}");',
                      "drop 2\nr 2\n"),
    "inner_closure_used_inside": ('const t = Tok { id: 5 }; const f: fn(i32) i32 = |n| callf(|| t.id + n); '
                                  'println("r {f(1)} {f(2)}");', "r 6 7\ndrop 5\n"),
    "dyn_result_converted": ('const mk: fn(i32) dyn Get = |n| Tok { id: n }; const d = mk(3); println("r {d.get()}");',
                             "r 3\ndrop 3\n"),
    # Variadic tails: the callee owns the elements and destroys those a
    # by-value iteration did not consume (plan item 49; they leaked).
    "variadic_unconsumed": ('println("r {vcount(Tok { id: 1 }, Tok { id: 2 })}"); println("end");',
                            "drop 1\ndrop 2\nr 2\nend\n"),
    "variadic_forwarded": ('println("r {vfwd(Tok { id: 1 }, Tok { id: 2 })}");', "drop 1\ndrop 2\nr 2\n"),
    "variadic_consumed": ('println("r {veat(Tok { id: 1 }, Tok { id: 2 })}");', "drop 1\ndrop 2\nr 3\n"),
    "variadic_iteration_break": ('println("r {vbreak(Tok { id: 1 }, Tok { id: 2 }, Tok { id: 3 })}");',
                                 "drop 1\ndrop 2\ndrop 3\nr 0\n"),
    "variadic_array_from": ('const a: Array[Tok] = Array.from(Tok { id: 1 }, Tok { id: 2 }); println("n {a.len()}");',
                            "n 2\ndrop 2\ndrop 1\n"),
    "variadic_texts_passed_to_display": ('vshow_owned(Tok { id: 3 }, Tok { id: 4 }); println("end");',
                                      "show 2\nafter\ndrop 3\ndrop 4\nend\n"),
    "variadic_generic": ('vgen(Tok { id: 3 }, Tok { id: 4 }); println("end");', "g 2\ndrop 3\ndrop 4\nend\n"),
    "variadic_panic_in_qoroutine": ('const h = qo vpanic_worker(); println("joined {h.join().is_err()}");',
                                    "it 1\ndrop 1\nit 2\ndrop 2\ndrop 3\njoined true\n"),
    # A user variadic named like a library `fn` parameter (`f`) is not
    # called in its place (the qoroutine/thread trampolines call `f()`).
    "variadic_named_f_with_qo": ('const h = qo vfive(); const a = h.join().unwrap(); println("r {a} {f(1)}");', "r 5 99\n"),
    "variadic_closures": ('const a = Tok { id: 1 }; const b = Tok { id: 2 }; '
                          'println("r {vsum(|| a.id, || b.id * 10)}"); println("end");', "drop 1\ndrop 2\nr 21\nend\n"),
    "variadic_closures_iterated": ('const a = Tok { id: 4 }; println("r {veach(|| a.id)}");', "drop 4\nr 4\n"),
    "closure_slice_parameter": ('const a = Tok { id: 3 }; println("r {vfirst(|| a.id)}");', "drop 3\nr 3\n"),
    "array_literal_temporary_indexed": ('const n = [Tok { id: 1 }, Tok { id: 2 }][1].id; println("got {n}");',
                                        "drop 1\ndrop 2\ngot 2\n"),
    "array_temporary_len": ('const n = [Tok { id: 1 }, Tok { id: 2 }].len(); println("got {n}");',
                            "drop 1\ndrop 2\ngot 2\n"),
    "string_concat": ('const p = String.from("!"); const f: fn(String) String = |s| s + p.as_str(); '
                      'const s = f(String.from("abc")); println("{s}");', "abc!\n"),
}

REJECTED = {
    "view_of_param": ('const f: fn(String) str = |s| s.as_str();', "does not outlive the call"),
    "moved_twice": ('const f: fn(Tok) i32 = |t| take(t) + take(t);', "use of moved value 't'"),
    "moved_argument_reused": ('const t = Tok { id: 5 }; const f: fn(Tok) i32 = |x| x.id; const n = f(t); const m = t.id;',
                              "use of moved value 't'"),
    "generic_reference_mutated": ('var x: i32 = 3; const r = gref(|a| a, &x); x = 4; const v = *r;',
                                  "cannot mutate `x` while it is shared-borrowed"),
    "fn_result_outlives_view_owner": ('var o = String.from("abc"); const v = o.as_str(); '
                                      'const mk: fn(i32) fn() usize = |n| || v.len(); const g = mk(1); '
                                      'o.push_str("zz"); const n = g();', "cannot mutate `o` while it is shared-borrowed"),
    "fn_result_escapes_scope": ('var g: fn() usize = || 0 as usize; if true { const o = String.from("abc"); '
                                'const v = o.as_str(); const mk: fn(i32) fn() usize = |n| || v.len(); g = mk(1); } '
                                'const n = g();', "would outlive its owner `o`"),
    # Review 2026-12-08: an inner closure reaches the outer closure's owned
    # captures through its environment.
    "inner_closure_escapes_environment": ('var g: fn() i32 = || 0; if true { const t = Tok { id: 5 }; '
                                          'const mk: fn(i32) fn() i32 = |n| || t.id; g = mk(1); } const n = g();',
                                          "the closure's own capture `t`"),
    "inner_closure_in_struct_escapes": ('var w = W { f: || 0 }; if true { const t = Tok { id: 5 }; '
                                        'const mk: fn(i32) W = |n| W { f: || t.id }; w = mk(1); } const n = (w.f)();',
                                        "the closure's own capture `t`"),
    "capture_field_moved": ('const k = P2 { a: Tok { id: 7 }, b: Tok { id: 8 } }; const f: fn(i32) i32 = |n| take(k.a);',
                            "cannot move `k.a`"),
}

LIBRARY = "pub fn apply_tok(f: fn(i32) String, n: i32) String { ret f(n); }\n"
CONSUMER = ("import std.io.println;\nimport closures;\n"
            "fn main() i32 { const s = closures.apply_tok(|n| String.from(\"v\") + n.to_string().as_str(), 7); "
            "println(\"{s}\"); ret 0; }\n")


def project(root, name, source, dependency=None):
    path = root / name
    (path / "src").mkdir(parents=True)
    dependencies = f'\n[dependencies]\nclosures = {{ path = "{dependency}", type = "qzi" }}\n' if dependency else ""
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n{dependencies}\n[build]\nentry="src/main.qz"\n')
    (path / "src/main.qz").write_text(source)
    return path


def run(qz, path):
    return subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=path, text=True,
                          capture_output=True, timeout=600)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    failures = []
    with tempfile.TemporaryDirectory(prefix="quazi-closure-signatures-") as directory:
        root = Path(directory)
        helper = "fn apply(f: fn(Tok) Tok, t: Tok) Tok { ret f(t); }\n"
        for name, (body, expected) in VALID.items():
            result = run(qz, project(root, name, f"{PRELUDE}{helper}fn main() i32 {{ {body} ret 0; }}\n"))
            if result.returncode != 0 or result.stdout != expected:
                failures.append(f"{name}: expected {expected!r}, got {(result.stdout + result.stderr)[-400:]!r}")
        for name, (body, message) in REJECTED.items():
            result = run(qz, project(root, f"rejected_{name}", f"{PRELUDE}fn main() i32 {{ {body} ret 0; }}\n"))
            text = result.stdout + result.stderr
            if "error[S10]" not in text or message not in text:
                failures.append(f"{name}: expected S10 {message!r}, got {text[-400:]!r}")
        library = root / "closures"
        (library / "src").mkdir(parents=True)
        (library / "quazi.toml").write_text('[package]\nname="closures"\n\n[lib]\npath="src/lib.qz"\n')
        (library / "src/lib.qz").write_text(LIBRARY)
        artifact = root / "closures.qzi"
        built = subprocess.run([qz, "build", "--silent", "--no-incremental", "-o", str(artifact)], cwd=library,
                               text=True, capture_output=True, timeout=600)
        assert built.returncode == 0, built.stdout + built.stderr
        result = run(qz, project(root, "qzi_consumer", CONSUMER, artifact))
        if result.returncode != 0 or result.stdout != "v7\n":
            failures.append(f"qzi_consumer: {(result.stdout + result.stderr)[-400:]!r}")
    assert not failures, "\n".join(failures)
    print(f"PASS closure signatures: {len(VALID)} owned parameter/result programs destroy each value once, "
          f"{len(REJECTED)} rejected with S10, QZI library call")


if __name__ == "__main__":
    main()
