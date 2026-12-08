#!/usr/bin/env python3
"""Check D-037 item 4: borrows through indirect calls. A call through a `fn`
value or a `dyn Trait` method whose target set is closed (a closed program,
named functions or implementations only) composes its targets' borrow
summaries: views and references they store through reference parameters,
exclusive capabilities they keep, and what their results retain. `ok_*`
programs run; `err_*` programs touch an owner while a value derived through
the indirect call still borrows it and are rejected with S10."""

import argparse
import subprocess
import tempfile
from pathlib import Path

CASES = {
    # Plan item 48: closures with reference and view parameters and results.
    # A call's result borrows the `fn` value (a closure may return a view of
    # its environment) and what the value and the arguments borrow.
    "ok_closure_ref_param": "import std.io;\nfn main() i32 { const f: fn(&i32) i32 = |a| *a + 1; const x: i32 = 4; io.println(\"{f(&x)}\"); ret 0; }\n",
    "ok_closure_ref_result": "import std.io;\nfn main() i32 { const f: fn(&i32) &i32 = |a| a; const x: i32 = 4; const r = f(&x); io.println(\"{*r}\"); ret 0; }\n",
    "ok_closure_str_param": "import std.io;\nfn main() i32 { const f: fn(str, str) str = |a, b| if a.len() > b.len() { a } else { b }; const o = String.from(\"abcd\"); const p = String.from(\"xy\"); io.println(\"{f(o.as_str(), p.as_str())}\"); ret 0; }\n",
    "err_closure_env_view": "import std.io;\nfn mk() fn() str { const o = String.from(\"abc\"); ret || o.as_str(); }\nfn main() i32 { const f = mk(); const s = f(); io.println(\"{s}\"); ret 0; }\n",
    "ok_closure_field_view": "import std.io;\nstruct H { run: fn() str }\nfn main() i32 { const o = String.from(\"abc\"); const v = o.as_str(); const h = H { run: || v }; const s = (h.run)(); io.println(\"{s}\"); ret 0; }\n",
    "ok_closure_captured_view": "import std.io;\nfn main() i32 { const o = String.from(\"abc\"); const v = o.as_str(); const f: fn() str = || v; const s = f(); io.println(\"{s}\"); ret 0; }\n",
    "ok_closure_apply_higher_order": "import std.io;\nfn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\nfn main() i32 { const x: i32 = 3; const r = apply(|a| a, &x); io.println(\"{*r}\"); ret 0; }\n",
    "err_closure_returns_copied_capture": "import std.io;\nfn main() i32 { const k: i32 = 3; const f: fn() &i32 = || &k; io.println(\"{*f()}\"); ret 0; }\n",
    # Review 2026-12-08: an `if` yielding references carries every arm's
    # referent (a closure parameter, an argument of a reference result).
    "err_closure_if_own_param": "import std.io;\nfn main() i32 { const f: fn(i32, &i32) &i32 = |n, a| if n > 100 { a } else { &n }; const x: i32 = 1; const r = f(7, &x); io.println(\"{*r}\"); ret 0; }\n",
    "err_closure_if_own_capture": "import std.io;\nfn mk() fn(&i32) &i32 { const k: i32 = 777; ret |a| if *a > 0 { &k } else { a }; }\nfn main() i32 { const x: i32 = 1; const r = mk()(&x); io.println(\"{*r}\"); ret 0; }\n",
    "err_if_ref_argument_mutated": "import std.io;\nfn id(a: &i32) &i32 { ret a; }\nfn main() i32 { var x: i32 = 1; var y: i32 = 2; const r = id(if x > 0 { &y } else { &x }); y = 50; io.println(\"{*r}\"); ret 0; }\n",
    "err_if_ref_pushed_outlives": "import std.io;\nfn main() i32 { var xs = String.from(\"xxxx\"); var arr: Array[&String] = Array.new(); if true { var ys = String.from(\"hello world, long enough to heap\"); arr.push(if xs.len() > 0 { &ys } else { &xs }); } io.println(\"{arr.get(0).as_str()}\"); ret 0; }\n",
    "ok_if_ref_argument": "import std.io;\nfn id(a: &i32) &i32 { ret a; }\nfn main() i32 { const x: i32 = 1; const y: i32 = 2; const r = id(if x > 0 { &y } else { &x }); io.println(\"{*r}\"); ret 0; }\n",
    "ok_closure_exclusive_param": "import std.io;\nfn main() i32 { var x: i32 = 1; const inc: fn(&i32!) i32 = |p| *p + 1; io.println(\"{inc(&x!)}\"); ret 0; }\n",
    "err_closure_ref_result_arg": "import std.io;\nfn main() i32 { const f: fn(&i32) &i32 = |a| a; var x: i32 = 4; const r = f(&x); x = 5; io.println(\"{*r}\"); ret 0; }\n",
    "err_closure_result_outlives_closure": "import std.io;\nfn main() i32 { const k: i32 = 3; var r: &i32 = &k; if true { const f: fn() &i32 = || &k; r = f(); } io.println(\"{*r}\"); ret 0; }\n",
    "err_closure_result_after_move": "import std.io;\nfn eat(f: fn() &i32) void {}\nfn main() i32 { const k: i32 = 3; const f: fn() &i32 = || &k; const r = f(); eat(f); io.println(\"{*r}\"); ret 0; }\n",
    "err_closure_result_capture_view": "import std.io;\nfn main() i32 { var o = String.from(\"abc\"); const v = o.as_str(); const f: fn() str = || v; const s = f(); o.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); io.println(\"{s}\"); ret 0; }\n",
    "err_closure_result_temporary_env": "import std.io;\nfn mk() fn() str { const o = String.from(\"abcdefghijklmnopqrstuvwxyz\"); ret || o.as_str(); }\nfn main() i32 { const s = mk()(); io.println(\"{s}\"); ret 0; }\n",
    "err_closure_returns_own_param": "import std.io;\nfn main() i32 { const f: fn(i32) &i32 = |n| &n; io.println(\"{*f(3)}\"); ret 0; }\n",
    "err_closure_returns_temporary_view": "import std.io;\nfn main() i32 { const f: fn(str) str = |s| String.from(s).as_str(); const r = f(\"ab\"); io.println(\"{r}\"); ret 0; }\n",
    "err_closure_str_param_store": "import std.io;\nfn main() i32 { const f: fn(&Array[str]!, str) void = |a, s| a.push(s); var arr: Array[str] = Array.new(); if true { const o = String.from(\"x\"); f(&arr!, o.as_str()); } io.println(\"{arr.get(0)}\"); ret 0; }\n",
    "err_closure_alias": "fn main() i32 { var x: i32 = 3; const r = &x; const f = || *r; const g = f; x = 4; ret g(); }\n",
    "err_closure_excl": "fn main() i32 { var x: i32 = 3; const r = &x; const f = || *r; const m = &x!; *m = 4; ret f(); }\n",
    "err_closure_move_owner": "fn take(s: String) void {}\nfn main() i32 { const o = String.from(\"abc\"); const s = o.as_str(); const f = || s.len(); take(o); ret f() as i32; }\n",
    "err_closure_mutate": "fn main() i32 { var x: i32 = 3; const r = &x; const f = || *r; x = 4; ret f(); }\n",
    "err_closure_ret_param_mut": "fn make(x: &i32) fn() i32 { ret || *x + 1; }\nfn main() i32 { var x: i32 = 1; const f = make(&x); x = 3; ret f(); }\n",
    "err_closure_return": "fn make(x: &i32) fn() i32 { const y: i32 = 5; const r = &y; ret || *r; }\nfn main() i32 { const x: i32 = 1; ret make(&x)(); }\n",
    "err_closure_return_str": "fn make() fn() usize { const o = String.from(\"abc\"); const s = o.as_str(); ret || s.len(); }\nfn main() i32 { ret make()() as i32; }\n",
    "err_closure_scope": "fn main() i32 { var f: fn() i32 = || 0; if true { const y: i32 = 5; const r = &y; f = || *r; } ret f(); }\n",
    "err_closure_spawn": "import std.thread;\nfn main() i32 { const x: i32 = 3; const r = &x; const t = thread.spawn(|| *r); ret t.join(); }\n",
    "err_closure_spawn_via": "import std.thread;\nfn run(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\nfn main() i32 { const x: i32 = 3; const r = &x; ret run(|| *r); }\n",
    "err_closure_spawn_via2": "import std.thread;\nfn run(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\nfn outer(g: fn() i32) i32 { ret run(g); }\nfn main() i32 { const x: i32 = 3; const r = &x; ret outer(|| *r); }\n",
    "err_closure_str_mutate": "fn main() i32 { var o = String.from(\"abc\"); const s = o.as_str(); const f = || s.len(); o.push_str(\"d\"); ret f() as i32; }\n",
    "err_closure_sv_alias": "fn main() i32 { var a = String.from(\"ab\"); const b = String.from(\"c\"); var s: str = a.as_str(); const t = s; s = b.as_str(); a.push_str(\"z\"); ret t.len() as i32; }\n",
    "err_closure_sv_reassign_branch": "fn main() i32 { var a = String.from(\"ab\"); const b = String.from(\"c\"); var s: str = a.as_str(); if a.len() > 5 { s = b.as_str(); } a.push_str(\"z\"); ret s.len() as i32; }\n",
    "err_closure_sv_reassign_loop": "fn main() i32 { var a = String.from(\"ab\"); const b = String.from(\"c\"); var s: str = b.as_str(); var i: i32 = 0; for i < 2 { a.push_str(\"z\"); s = a.as_str(); i += 1; } ret s.len() as i32; }\n",
    "err_closure_sv_reassign_self": "fn main() i32 { var a = String.from(\"abc\"); var s: str = a.as_str(); s = s[1:3]; a.push_str(\"z\"); ret s.len() as i32; }\n",
    "err_closure_store_through_ref": "fn put(slot: &fn() i32!, f: fn() i32) void { *slot = f; }\nfn main() i32 { var g: fn() i32 = || 0; if true { const y: i32 = 5; const r = &y; put(&g!, || *r); } ret g(); }\n",
    "err_closure_store_generic": "fn put[T](slot: &T!, v: T) void { *slot = v; }\nfn main() i32 { var g: fn() i32 = || 0; if true { const y: i32 = 5; const r = &y; put(&g!, || *r); } ret g(); }\n",
    "err_closure_store_view": "fn put(slot: &fn() usize!, f: fn() usize) void { *slot = f; }\nfn main() i32 { var g: fn() usize = || 0 as usize; if true { const o = String.from(\"abc\"); const s = o.as_str(); put(&g!, || s.len()); } ret g() as i32; }\n",
    "ok_closure_store_through_ref": "import std.io;\nfn put(slot: &fn() i32!, f: fn() i32) void { *slot = f; }\nfn main() i32 { const y: i32 = 5; var g: fn() i32 = || 0; if true { const r = &y; put(&g!, || *r); } io.println(\"{g()}\"); ret 0; }\n",
    "err_closure_variadic_ret": "fn make(...xs: i32) fn() i32 { ret || xs[0] + xs[1]; }\nfn main() i32 { const f = make(1, 2); ret f(); }\n",
    "err_closure_variadic_str_ret": "fn make(...xs: str) fn() usize { ret || xs[0].len(); }\nfn main() i32 { ret make(\"ab\")() as i32; }\n",
    "err_variadic_ret_slice": "fn f(...xs: i32) [i32] { ret xs; }\nfn main() i32 { ret f(1, 2)[0]; }\n",
    "err_variadic_ret_via_param": "fn g(xs: [i32]) [i32] { ret xs; }\nfn f(...xs: i32) [i32] { ret g(xs); }\nfn main() i32 { ret f(1, 2)[0]; }\n",
    "ok_variadic_forward": "import std.io;\nfn sum(xs: [i32]) i32 { var t: i32 = 0; for x : xs { t += x; } ret t; }\nfn mk(...xs: i32) i32 { ret sum(xs); }\nfn main() i32 { io.println(\"{mk(1, 2)}\"); ret 0; }\n",
    "ok_variadic_str_element": "import std.io;\nfn first(...xs: str) str { ret xs[0]; }\nfn last(...xs: str) str { var r: str = \"\"; for x : xs { r = x; } ret r; }\nfn main() i32 { const o = String.from(\"abc\"); const a = first(o.as_str(), \"x\"); const b = last(\"y\", o.as_str()); io.println(\"{a} {b}\"); ret 0; }\n",
    "ok_slice_param_ret": "import std.io;\nfn g(xs: [i32]) [i32] { ret xs; }\nfn f(xs: [i32]) i32 { ret g(xs)[1]; }\nfn mk(...xs: i32) i32 { ret f(xs); }\nfn main() i32 { io.println(\"{mk(4, 5)}\"); ret 0; }\n",
    "err_spawn_assoc_fn": "import std.thread;\nstruct R { k: i32 }\nimpl R { fn go(r: &i32) i32 { ret thread.spawn(|| *r).unwrap().join().unwrap(); } }\nfn main() i32 { const x: i32 = 3; ret R.go(&x); }\n",
    "err_spawn_method_param": "import std.thread;\nstruct R { k: i32 }\nimpl R { fn go(self: &R, r: &i32) i32 { ret thread.spawn(|| *r).unwrap().join().unwrap(); } }\nfn main() i32 { const x: i32 = 3; const rr = R { k: 0 }; ret rr.go(&x); }\n",
    "err_spawn_method_self": "import std.thread;\nstruct R { k: i32 }\nimpl R { fn go(self: &R) i32 { ret thread.spawn(|| self.k).unwrap().join().unwrap(); } }\nfn main() i32 { const rr = R { k: 3 }; ret rr.go(); }\n",
    "err_spawn_method_closure": "import std.thread;\nstruct R { k: i32 }\nimpl R { fn go(self: &R, f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); } }\nfn main() i32 { const x: i32 = 3; const r = &x; const rr = R { k: 0 }; ret rr.go(|| *r); }\n",
    "err_spawn_trait_bound": "import std.thread;\ntrait Runner { fn go(self: &Self, f: fn() i32) i32; }\nstruct R { k: i32 }\nimpl Runner for R { fn go(self: &R, f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); } }\nfn via[T: Runner](t: &T, f: fn() i32) i32 { ret t.go(f); }\nfn main() i32 { const x: i32 = 3; const r = &x; const rr = R { k: 0 }; ret via(&rr, || *r); }\n",
    "err_spawn_fn_value": "import std.thread;\nfn run(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\nfn main() i32 { const x: i32 = 3; const r = &x; const g: fn(fn() i32) i32 = run; ret g(|| *r); }\n",
    "ok_spawn_method_owned": "import std.io;\nimport std.thread;\nstruct R { k: i32 }\nimpl R { fn go(self: &R, f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap() + self.k; } }\nfn main() i32 { const x: i32 = 3; const rr = R { k: 1 }; io.println(\"{rr.go(|| x + 1)}\"); ret 0; }\n",
    "ok_variadic_element_field": "import std.io;\nstruct S { v: str }\nfn f(...xs: S) str { ret xs[0].v; }\nfn main() i32 { const o = String.from(\"ab\"); const r = f(S { v: o.as_str() }); io.println(\"{r}\"); ret 0; }\n",
    "ok_variadic_forward_element": "import std.io;\nfn first(xs: [str]) str { ret xs[0]; }\nfn f(...xs: str) str { ret first(xs); }\nfn g(...xs: str) str { const ys = xs; ret ys[0]; }\nfn main() i32 { const a = f(\"x\", \"y\"); const b = g(\"z\"); io.println(\"{a}{b}\"); ret 0; }\n",
    "err_variadic_alias_ret": "fn f(...xs: i32) [i32] { const ys = xs; ret ys; }\nfn main() i32 { ret f(1)[0]; }\n",
    "err_spawn_trait_impl": "import std.thread;\ntrait Runner { fn go(self: &Self, f: fn() i32) i32; }\nstruct R { k: i32 }\nimpl Runner for R { fn go(self: &R, f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); } }\nfn main() i32 { const rr = R { k: 0 }; ret rr.go(|| 1); }\n",
    "ok_trait_impl_spawns_owned": "import std.io;\nimport std.thread;\ntrait Runner { fn go(self: &Self, n: i32) i32; }\nstruct R { k: i32 }\nimpl Runner for R { fn go(self: &R, n: i32) i32 { ret thread.spawn(|| n + 1).unwrap().join().unwrap(); } }\nfn via[T: Runner](t: &T, n: i32) i32 { ret t.go(n); }\nfn main() i32 { const rr = R { k: 0 }; io.println(\"{via(&rr, 2)}\"); ret 0; }\n",
    "ok_closure_after_last_use": "fn main() i32 { var x: i32 = 3; const r = &x; const f = || *r; const v = f(); x = 4; ret v + x - 7; }\n",
    "ok_closure_mixed": "import std.io;\nfn main() i32 { const k: i32 = 7; const o = String.from(\"hello\"); const s = o.as_str(); const t = String.from(\"xy\"); const f = || s.len() as i32 + k + t.len() as i32; io.println(\"{f()} {f()}\"); ret 0; }\n",
    "ok_closure_owned_string": "import std.io;\nfn main() i32 { const t = String.from(\"xyz\"); const f = || t.len(); io.println(\"{f()}\"); ret 0; }\n",
    "ok_closure_pass_fn": "import std.io;\nfn call(f: fn() i32) i32 { ret f(); }\nfn main() i32 { const x: i32 = 3; const r = &x; io.println(\"{call(|| *r)}\"); ret 0; }\n",
    "ok_closure_reassign_releases": "fn main() i32 { var x: i32 = 1; const y: i32 = 2; const r = &x; const q = &y; var f: fn() i32 = || *r; f = || *q; x = 5; ret f() + x - 7; }\n",
    "ok_closure_ref": "import std.io;\nfn main() i32 { const x: i32 = 3; const r = &x; const f = || *r + 1; io.println(\"{f()}\"); ret 0; }\n",
    "ok_closure_ret_param": "import std.io;\nfn make(x: &i32) fn() i32 { ret || *x + 1; }\nfn main() i32 { const x: i32 = 1; const f = make(&x); io.println(\"{f()}\"); ret 0; }\n",
    "ok_closure_slice": "import std.io;\nfn sum(...xs: i32) i32 { const f = || xs.len() as i32 * 10 + xs[2]; ret f(); }\nfn main() i32 { io.println(\"{sum(1, 2, 3)}\"); ret 0; }\n",
    "ok_closure_slice_str": "import std.io;\nfn sum(...xs: str) usize { const f = || xs[1].len(); ret f(); }\nfn main() i32 { const o = String.from(\"abcd\"); io.println(\"{sum(\\\"x\\\", o.as_str())}\"); ret 0; }\n",
    "ok_closure_spawn_via": "import std.io;\nimport std.thread;\nfn run(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\nfn main() i32 { const x: i32 = 3; io.println(\"{run(|| x + 1)}\"); ret 0; }\n",
    "ok_closure_str": "import std.io;\nfn main() i32 { const o = String.from(\"abc\"); const s = o.as_str(); const f = || s.len(); io.println(\"{f()}\"); ret 0; }\n",
    "ok_closure_str_slice_view": "import std.io;\nfn main() i32 { const o = String.from(\"hello world\"); const s = o.as_str()[6:11]; const f = || s.len(); io.println(\"{f()}\"); ret 0; }\n",
    "ok_closure_sv_reassign": "fn main() i32 { var a = String.from(\"ab\"); const b = String.from(\"c\"); var s: str = a.as_str(); s = b.as_str(); a.push_str(\"z\"); ret s.len() as i32 - 1; }\n",
    "ok_closure_sv_reassign_loop": "fn main() i32 { var a = String.from(\"ab\"); const b = String.from(\"c\"); var s: str = b.as_str(); var i: i32 = 0; for i < 2 { s = b.as_str(); a.push_str(\"z\"); s = a.as_str(); i += 1; } ret s.len() as i32 - 4; }\n",
    "err_fnref_call_param": "fn id(r: &i32) &i32 { ret r; }\nfn use(f: fn(&i32) &i32) i32 { var x: i32 = 3; const p = f(&x); x = 5; ret *p; }\nfn main() i32 { ret use(id); }\n",
    "err_fnref_param_fn_mutate": "fn id(r: &i32) &i32 { ret r; }\nfn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\nfn main() i32 { var x: i32 = 3; const p = apply(id, &x); x = 5; ret *p; }\n",
    "ok_fnref_param": "import std.io;\nfn read(r: &i32) i32 { ret *r; }\nfn main() i32 { const x: i32 = 3; const f: fn(&i32) i32 = read; io.println(\"{f(&x)}\"); ret 0; }\n",
    "ok_fnref_param_fn": "import std.io;\nfn id(r: &i32) &i32 { ret r; }\nfn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\nfn main() i32 { const x: i32 = 3; io.println(\"{*apply(id, &x)}\"); ret 0; }\n",
    "ok_fnref_ret": "import std.io;\nfn id(r: &i32) &i32 { ret r; }\nfn main() i32 { const x: i32 = 3; const f: fn(&i32) &i32 = id; const p = f(&x); io.println(\"{*p}\"); ret 0; }\n",
    "err_fnref_ret_mutate": "fn id(r: &i32) &i32 { ret r; }\nfn main() i32 { var x: i32 = 3; const f: fn(&i32) &i32 = id; const p = f(&x); x = 4; ret *p; }\n",
    "ok_fnref_str": "import std.io;\nfn first(s: str) str { ret s[0:1]; }\nfn main() i32 { const o = String.from(\"abc\"); const f: fn(str) str = first; io.println(\"{f(o.as_str())}\"); ret 0; }\n",
    "err_fnref_two_targets": "fn a(r: &i32, s: &i32) &i32 { ret r; }\nfn b(r: &i32, s: &i32) &i32 { ret s; }\nfn main() i32 { const x: i32 = 1; var y: i32 = 2; var f: fn(&i32, &i32) &i32 = a; if true { f = b; } const p = f(&x, &y); y = 5; ret *p; }\n",
    "err_dyn_result_into_receiver_drop": "import std.io;\ntrait Get { fn get(self: &Self) str; }\nstruct Own { s: String }\nimpl Get for Own { fn get(self: &Own) str { ret self.s.as_str(); } }\nfn mk() dyn Get { ret Own { s: String.from(\"abcdefghijklmnopqrstuvwxyz0123456789\") }; }\nfn main() i32 { var v: str = \"\"; if true { const d = mk(); v = d.get(); } const w = String.from(\"QQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQ\"); io.println(\"{v} {w}\"); ret 0; }\n",
    "err_dyn_result_into_receiver_move": "trait Get { fn get(self: &Self) R; }\nstruct R { r: &i32 }\nstruct Own { n: i32 }\nimpl Get for Own { fn get(self: &Own) R { ret R { r: &self.n }; } }\nfn eat(d: dyn Get) void { }\nfn main() i32 { const d: dyn Get = Own { n: 1 }; const v = d.get(); eat(d); const w = Own { n: 77 }; ret *v.r; }\n",
    "err_dyn_result_into_receiver_mutate": "import std.io;\ntrait Get { fn get(self: &Self) str; fn set(self: &Self!) void; }\nstruct Own { s: String }\nimpl Get for Own { fn get(self: &Own) str { ret self.s.as_str(); } fn set(self: &Own!) void { self.s.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); } }\nfn main() i32 { var d: dyn Get = Own { s: String.from(\"abc\") }; const v = d.get(); d.set(); io.println(\"{v}\"); ret 0; }\n",
    "err_dyn_result_into_receiver_reassign": "import std.io;\ntrait Get { fn get(self: &Self) str; }\nstruct Own { s: String }\nimpl Get for Own { fn get(self: &Own) str { ret self.s.as_str(); } }\nfn main() i32 { var d: dyn Get = Own { s: String.from(\"abc\") }; const v = d.get(); d = Own { s: String.from(\"x\") }; io.println(\"{v}\"); ret 0; }\n",
    "err_dyn_result_into_receiver_scope": "trait Get { fn get(self: &Self) R; }\nstruct R { r: &i32 }\nstruct Own { n: i32 }\nimpl Get for Own { fn get(self: &Own) R { ret R { r: &self.n }; } }\nfn main() i32 { const z: i32 = 0; var v = R { r: &z }; if true { const d: dyn Get = Own { n: 1 }; v = d.get(); } const w = Own { n: 77 }; ret *v.r; }\n",
    "err_dyn_store_inner_scope": "trait Sink { fn put(self: &Self!, p: &i32) void; fn get(self: &Self) i32; }\nstruct Buf { r: &i32 }\nimpl Sink for Buf { fn put(self: &Buf!, p: &i32) void { self.r = p; } fn get(self: &Buf) i32 { ret *self.r; } }\nfn main() i32 { const z: i32 = 0; var d: dyn Sink = Buf { r: &z }; if true { var x: i32 = 1; d.put(&x); } const w: i32 = 77; ret d.get(); }\n",
    "err_dyn_store_inner_scope_wrapper": "trait Sink { fn put(self: &Self!, p: &i32) void; fn get(self: &Self) i32; }\nstruct Buf { r: &i32 }\nimpl Sink for Buf { fn put(self: &Buf!, p: &i32) void { self.r = p; } fn get(self: &Buf) i32 { ret *self.r; } }\nfn fill(d: &dyn Sink!, p: &i32) void { d.put(p); }\nfn main() i32 { const z: i32 = 0; var d: dyn Sink = Buf { r: &z }; var g = 0; if true { var x: i32 = 1; fill(&d!, &x); } const w: i32 = 77; ret d.get(); }\n",
    "err_dyn_ret": "trait Mk { fn mk(self: &Self, p: &i32) R; }\nstruct R { r: &i32 }\nstruct A { n: i32 }\nimpl Mk for A { fn mk(self: &A, p: &i32) R { ret R { r: p }; } }\nfn main() i32 { var x: i32 = 1; const d: dyn Mk = A { n: 0 }; const r = d.mk(&x); x = 2; ret *r.r; }\n",
    "err_dyn_store_bad": "import std.io;\ntrait Sink { fn put(self: &Self!, s: str) void; fn count(self: &Self) i32; }\nstruct Buf { items: Array[str] }\nimpl Sink for Buf { fn put(self: &Buf!, s: str) void { self.items.push(s); } fn count(self: &Buf) i32 { ret self.items.len() as i32; } }\nfn main() i32 { var o = String.from(\"abc\"); var d: dyn Sink = Buf { items: Array.new() }; d.put(o.as_str()); o.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); io.println(\"{d.count()}\"); ret 0; }\n",
    "err_fnval_excl": "struct W { r: &i32! }\nfn wrap(p: &i32!) W { ret W { r: p }; }\nfn main() i32 { var x: i32 = 1; const f: fn(&i32!) W = wrap; const w = f(&x!); const t = x; *w.r = 5; ret t; }\n",
    "err_fnval_ret": "struct R { r: &i32 }\nfn wrap(p: &i32) R { ret R { r: p }; }\nfn main() i32 { var x: i32 = 1; const f: fn(&i32) R = wrap; const r = f(&x); x = 2; ret *r.r; }\n",
    "err_fnval_ret_str": "import std.io;\nfn first(s: str) str { ret s[0:1]; }\nfn main() i32 { var o = String.from(\"abc\"); const f: fn(str) str = first; const v = f(o.as_str()); o.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); io.println(\"{v}\"); ret 0; }\n",
    "err_fnval_store": "import std.io;\nfn keep(a: &Array[str]!, s: str) void { a.push(s); }\nfn main() i32 { var o = String.from(\"abc\"); var a: Array[str] = Array.new(); const f: fn(&Array[str]!, str) void = keep; f(&a!, o.as_str()); o.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); io.println(\"{a[0]}\"); ret 0; }\n",
    "err_fnval_store_then": "struct H { r: &i32 }\nfn keep(h: &H!, p: &i32) void { h.r = p; }\nfn main() i32 { const z: i32 = 0; var h = H { r: &z }; var x: i32 = 1; const f: fn(&H!, &i32) void = keep; f(&h!, &x); x = 5; ret *h.r; }\n",
    "err_fnval_two_targets": "struct R { r: &i32 }\nfn a(p: &i32, q: &i32) R { ret R { r: p }; }\nfn b(p: &i32, q: &i32) R { ret R { r: q }; }\nfn main() i32 { var x: i32 = 1; var y: i32 = 2; const c = true; var f: fn(&i32, &i32) R = a; if c { f = b; } const r = f(&x, &y); y = 7; ret *r.r; }\n",
    "ok_dyn_ret": "import std.io;\ntrait Mk { fn mk(self: &Self, p: &i32) R; }\nstruct R { r: &i32 }\nstruct A { n: i32 }\nimpl Mk for A { fn mk(self: &A, p: &i32) R { ret R { r: p }; } }\nfn main() i32 { const x: i32 = 1; const d: dyn Mk = A { n: 0 }; const r = d.mk(&x); io.println(\"{*r.r}\"); ret 0; }\n",
    "ok_dyn_store": "import std.io;\ntrait Sink { fn put(self: &Self!, s: str) void; fn count(self: &Self) i32; }\nstruct Buf { items: Array[str] }\nimpl Sink for Buf { fn put(self: &Buf!, s: str) void { self.items.push(s); } fn count(self: &Buf) i32 { ret self.items.len() as i32; } }\nfn main() i32 { const o = String.from(\"abc\"); var d: dyn Sink = Buf { items: Array.new() }; d.put(o.as_str()); io.println(\"{d.count()}\"); ret 0; }\n",
    "ok_fnval_excl": "import std.io;\nstruct W { r: &i32! }\nfn wrap(p: &i32!) W { ret W { r: p }; }\nfn main() i32 { var x: i32 = 1; const f: fn(&i32!) W = wrap; const w = f(&x!); *w.r = 5; io.println(\"{x}\"); ret 0; }\n",
    "ok_fnval_ret": "import std.io;\nstruct R { r: &i32 }\nfn wrap(p: &i32) R { ret R { r: p }; }\nfn main() i32 { const x: i32 = 1; const f: fn(&i32) R = wrap; const r = f(&x); io.println(\"{*r.r}\"); ret 0; }\n",
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    failures = []
    with tempfile.TemporaryDirectory(prefix="quazi-indirect-borrows-") as directory:
        for name, source in CASES.items():
            path = Path(directory) / f"{name}.qz"
            path.write_text(source)
            result = subprocess.run([qz, "run", "--silent", "--no-incremental", str(path)], cwd=directory,
                                    capture_output=True, text=True, timeout=600)
            text = result.stdout + result.stderr
            if name.startswith("err_") and "error[S10]" not in text:
                failures.append(f"{name}: expected S10, got {text[-300:]}")
            if name.startswith("ok_") and ("error[" in text or result.returncode != 0):
                failures.append(f"{name}: expected success, got {text[-300:]}")
    assert not failures, "\n".join(failures)
    accepted = sum(name.startswith("ok_") for name in CASES)
    print(f"PASS indirect borrows: {accepted} programs accepted, {len(CASES) - accepted} rejected with S10")


if __name__ == "__main__":
    main()
