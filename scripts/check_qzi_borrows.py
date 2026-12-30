#!/usr/bin/env python3
"""Check D-037 item 5: borrows through QZI dependencies. A library is built
to a QZI without its source; consumers call it through the verified
ownership certificate (schema 3), from which the compiler derives what each
callee's result retains, what it stores through reference parameters and
which exclusive capabilities it keeps. `ok_*` consumers run; `err_*`
consumers touch an owner while a value derived through the library still
borrows it and are rejected with S10."""

import argparse
import subprocess
import tempfile
from pathlib import Path

LIBRARY = "pub struct R { r: &i32 }\npub struct W { r: &i32! }\npub struct H { v: str }\npub fn make(p: &i32) R { ret R { r: p }; }\npub fn make_excl(p: &i32!) W { ret W { r: p }; }\npub fn first(s: str) str { ret s.view(0, 1); }\npub fn keep(out: &R!, p: &i32) void { out.r = p; }\npub fn keeps(h: &H!, o: &String) void { h.v = o.as_str(); }\npub fn mk() H { ret H { v: \"init\" }; }\npub fn get(w: &R) i32 { ret *w.r; }\npub fn copy_value(dst: &R!, src: &i32) i32 { ret *src + 1; }\npub fn hlen(h: &H) i32 { ret h.v.len() as i32; }\npub fn pick(a: &i32!, b: &i32!) &i32! { ret a; }\npub fn touch(s: &String!, v: str) usize { s.push_str(\"x\"); ret v.len(); }\n"

CONSUMERS = {
    # Plan C12: an `&T!` result keeps only the exclusive arguments the
    # certificate says it retains; an `&s!` argument that stores nothing does
    # not hold the other arguments' loans.
    # Plan C27: a linked QZI dependency the program does not import keeps
    # the shared prelude bodies identical (cleanup pads are not stripped).
    "ok_unimported_dependency": "import std.io;\nfn grow(s: &String!) void { s.push_str(\"x\"); }\nfn main() i32 { var s = String.from(\"a\"); grow(&s!); io.println(\"{s}\"); ret 0; }\n",
    "ok_pick_other_argument": "import std.io;\nimport refs;\nfn main() i32 { var a: i32 = 1; var b: i32 = 2; const r = refs.pick(&a!, &b!); b = 7; *r = 3; io.println(\"{a} {b}\"); ret 0; }\n",
    "err_pick_retained_argument": "import refs;\nfn main() i32 { var a: i32 = 1; var b: i32 = 2; const r = refs.pick(&a!, &b!); a = 7; *r = 3; ret a; }\n",
    "ok_touch_stores_nothing": "import std.io;\nimport refs;\nfn main() i32 { var s = String.from(\"a\"); var t = String.from(\"bc\"); const v = t.as_str(); const n = refs.touch(&s!, v); t.push_str(\"z\"); io.println(\"{n} {s} {t}\"); ret 0; }\n",
    "err_excl": "import refs;\nfn main() i32 { var x: i32 = 4; const w = refs.make_excl(&x!); const y = x; const w2 = w; ret y; }\n",
    "err_first": "import std.io;\nimport refs;\nfn main() i32 { var o = String.from(\"abc\"); const v = refs.first(o.as_str()); o.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); io.println(\"{v}\"); ret 0; }\n",
    "err_keep": "import refs;\nfn main() i32 { const z: i32 = 0; var w = refs.make(&z); var x: i32 = 7; refs.keep(&w!, &x); x = 3; ret refs.get(&w); }\n",
    "err_keeps": "import refs;\nfn main() i32 { var h = refs.mk(); var o = String.from(\"hello\"); refs.keeps(&h!, &o); o.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); ret refs.hlen(&h); }\n",
    "err_make": "import refs;\nfn main() i32 { var x: i32 = 4; const r = refs.make(&x); x = 5; ret refs.get(&r); }\n",
    "ok_copy_value": "import std.io;\nimport refs;\nfn main() i32 { const z: i32 = 0; var w = refs.make(&z); var x: i32 = 7; const n = refs.copy_value(&w!, &x); x = 3; io.println(\"{n} {x}\"); ret 0; }\n",
    "ok_excl": "import std.io;\nimport refs;\nfn main() i32 { var x: i32 = 4; const w = refs.make_excl(&x!); io.println(\"{x}\"); ret 0; }\n",
    "ok_first": "import std.io;\nimport refs;\nfn main() i32 { const o = String.from(\"abc\"); const v = refs.first(o.as_str()); io.println(\"{v}\"); ret 0; }\n",
    "ok_keeps": "import std.io;\nimport refs;\nfn main() i32 { var h = refs.mk(); const o = String.from(\"hello\"); refs.keeps(&h!, &o); io.println(\"{refs.hlen(&h)}\"); ret 0; }\n",
    "ok_make": "import std.io;\nimport refs;\nfn main() i32 { const x: i32 = 4; const r = refs.make(&x); io.println(\"{refs.get(&r)}\"); ret 0; }\n",
}


EXTRA = {
    # D-038 item 8 (2026-12-09): closures capturing `&T!` and borrow holders
    # through a QZI library; exclusive arguments of closure calls end their
    # loans after the call.
    "ok_exclusive_capture_lib": ("pub fn twice(f: fn() void) void { f(); f(); }\npub fn counter(p: &i32!) fn() void { ret || *p = *p + 1; }\npub fn apply(f: fn(&String!) void, s: &String!) void { f(s); }\npub fn call(f: fn() i32) i32 { ret f(); }\n", "import std.io;\nimport refs;\nfn main() i32 { var x: i32 = 0; if true { const p = &x!; refs.twice(|| *p = *p + 1); } io.println(\"{x}\"); ret 0; }\n"),
    "ok_exclusive_counter_lib": ("pub fn twice(f: fn() void) void { f(); f(); }\npub fn counter(p: &i32!) fn() void { ret || *p = *p + 1; }\npub fn apply(f: fn(&String!) void, s: &String!) void { f(s); }\npub fn call(f: fn() i32) i32 { ret f(); }\n", "import std.io;\nimport refs;\nfn main() i32 { var x: i32 = 0; if true { const c = refs.counter(&x!); c(); c(); } io.println(\"{x}\"); ret 0; }\n"),
    "err_exclusive_counter_lib": ("pub fn twice(f: fn() void) void { f(); f(); }\npub fn counter(p: &i32!) fn() void { ret || *p = *p + 1; }\npub fn apply(f: fn(&String!) void, s: &String!) void { f(s); }\npub fn call(f: fn() i32) i32 { ret f(); }\n", "import std.io;\nimport refs;\nfn main() i32 { var x: i32 = 0; const c = refs.counter(&x!); io.println(\"{x}\"); c(); ret 0; }\n"),
    "ok_exclusive_param_lib": ("pub fn twice(f: fn() void) void { f(); f(); }\npub fn counter(p: &i32!) fn() void { ret || *p = *p + 1; }\npub fn apply(f: fn(&String!) void, s: &String!) void { f(s); }\npub fn call(f: fn() i32) i32 { ret f(); }\n", "import std.io;\nimport refs;\nfn main() i32 { var s = String.from(\"a\"); refs.apply(|o| o.push_str(\"b\"), &s!); refs.apply(|o| o.push_str(\"c\"), &s!); io.println(\"{s}\"); ret 0; }\n"),
    "ok_holder_capture_lib": ("pub fn twice(f: fn() void) void { f(); f(); }\npub fn counter(p: &i32!) fn() void { ret || *p = *p + 1; }\npub fn apply(f: fn(&String!) void, s: &String!) void { f(s); }\npub fn call(f: fn() i32) i32 { ret f(); }\n", "import std.io;\nimport refs;\nstruct A { r: &i32 }\nfn main() i32 { const x: i32 = 4; const a = A { r: &x }; io.println(\"{refs.call(|| *a.r)}\"); ret 0; }\n"),
    "err_holder_capture_lib": ("pub fn twice(f: fn() void) void { f(); f(); }\npub fn counter(p: &i32!) fn() void { ret || *p = *p + 1; }\npub fn apply(f: fn(&String!) void, s: &String!) void { f(s); }\npub fn call(f: fn() i32) i32 { ret f(); }\n", "import refs;\nstruct A { r: &i32 }\nfn main() i32 { var f: fn() i32 = || 0; if true { const y: i32 = 5; const a = A { r: &y }; f = || *a.r; } ret refs.call(f); }\n"),
    # A callee stores what a holder holds through a reference that the same
    # holder holds (plan C20na), and returns a reference to a text variable
    # (plan C20ng).
    "err_holder_store_lib": ("pub struct H { r: &str!, v: str }\npub fn st(h: H) void { *h.r = h.v; }\npub fn id(d: &str!) &str! { ret d; }\n", "import std.io;\nimport refs;\nfn main() i32 { var c = \"lit\"; var o = String.from(\"an owner whose text is long enough for the heap\"); refs.st(refs.H { r: &c!, v: o.as_str() }); o = String.from(\"another text that is long enough for the heap\"); io.println(c); ret 0; }\n"),
    "err_holder_store_variable_lib": ("pub struct H { r: &str!, v: str }\npub fn st(h: H) void { *h.r = h.v; }\npub fn id(d: &str!) &str! { ret d; }\n", "import std.io;\nimport refs;\nfn main() i32 { var c = \"lit\"; var o = String.from(\"an owner whose text is long enough for the heap\"); const q = &c!; refs.st(refs.H { r: q, v: o.as_str() }); o = String.from(\"another text that is long enough for the heap\"); io.println(c); ret 0; }\n"),
    "ok_holder_store_lib": ("pub struct H { r: &str!, v: str }\npub fn st(h: H) void { *h.r = h.v; }\npub fn id(d: &str!) &str! { ret d; }\n", "import std.io;\nimport refs;\nfn main() i32 { var c = \"lit\"; var o = String.from(\"an owner whose text is long enough for the heap\"); refs.st(refs.H { r: &c!, v: o.as_str() }); io.println(c); ret 0; }\n"),
    "err_text_slot_result_lib": ("pub struct H { r: &str!, v: str }\npub fn st(h: H) void { *h.r = h.v; }\npub fn id(d: &str!) &str! { ret d; }\n", "import std.io;\nimport refs;\nfn f() &str! { var c = \"lit\"; ret refs.id(&c!); }\nfn main() i32 { io.println(*f()); ret 0; }\n"),
    # A module-qualified struct literal of a QZI type (plan item 53).
    "ok_qualified_struct_literal": ("pub struct Pt { x: i32, y: i32 }\npub fn sum(p: Pt) i32 { ret p.x + p.y; }\n", "import std.io;\nimport refs;\nfn main() i32 { const p = refs.Pt { x: 2, y: 3 }; io.println(\"{refs.sum(p)}\"); ret 0; }\n"),
    # `&T!` results through a QZI library (plan item 53).
    "ok_exclusive_result_lib": ("pub struct W { n: i32, m: i32 }\npub fn second(a: &[i32; 2]!) &i32! { ret &a[1]!; }\npub fn n_of(w: &W!) &i32! { ret &w.n!; }\n", "import std.io;\nimport refs;\nfn main() i32 { var a: [i32; 2] = [1, 2]; const r = refs.second(&a!); *r = 7; io.println(\"{a[1]}\"); ret 0; }\n"),
    "err_exclusive_result_lib": ("pub struct W { n: i32, m: i32 }\npub fn second(a: &[i32; 2]!) &i32! { ret &a[1]!; }\npub fn n_of(w: &W!) &i32! { ret &w.n!; }\n", "import std.io;\nimport refs;\nfn main() i32 { var a: [i32; 2] = [1, 2]; const r = refs.second(&a!); io.println(\"{a[0]}\"); *r = 7; ret 0; }\n"),
    # Plan item 48: closures with borrowed parameters and results cross a
    # QZI boundary; the library's results retain the arguments' and the
    # closure's borrows.
    "ok_closure_ref_apply": ("pub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn longer(f: fn(str, str) str, a: str, b: str) str { ret f(a, b); }\npub fn pick() fn(&i32, &i32) &i32 { ret |a, b| if *a > *b { a } else { b }; }\n", "import std.io;\nimport refs;\nfn main() i32 { const x: i32 = 3; const y: i32 = 5; const ry = &y; const r = refs.apply(|a| ry, &x); const s = refs.apply(|a| a, &x); io.println(\"{*r} {*s}\"); ret 0; }\n"),
    "err_closure_ref_apply_capture": ("pub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn longer(f: fn(str, str) str, a: str, b: str) str { ret f(a, b); }\npub fn pick() fn(&i32, &i32) &i32 { ret |a, b| if *a > *b { a } else { b }; }\n", "import refs;\nfn main() i32 { const x: i32 = 3; var y: i32 = 5; const ry = &y; const r = refs.apply(|a| ry, &x); y = 1; ret *r; }\n"),
    "err_closure_ref_apply_arg": ("pub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn longer(f: fn(str, str) str, a: str, b: str) str { ret f(a, b); }\npub fn pick() fn(&i32, &i32) &i32 { ret |a, b| if *a > *b { a } else { b }; }\n", "import refs;\nfn main() i32 { var x: i32 = 3; const r = refs.apply(|a| a, &x); x = 1; ret *r; }\n"),
    "ok_closure_str_longer": ("pub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn longer(f: fn(str, str) str, a: str, b: str) str { ret f(a, b); }\npub fn pick() fn(&i32, &i32) &i32 { ret |a, b| if *a > *b { a } else { b }; }\n", "import std.io;\nimport refs;\nfn main() i32 { const o = String.from(\"abcd\"); const p = String.from(\"xy\"); const r = refs.longer(|a, b| if a.len() > b.len() { a } else { b }, o.as_str(), p.as_str()); io.println(\"{r}\"); ret 0; }\n"),
    "err_closure_str_longer": ("pub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn longer(f: fn(str, str) str, a: str, b: str) str { ret f(a, b); }\npub fn pick() fn(&i32, &i32) &i32 { ret |a, b| if *a > *b { a } else { b }; }\n", "import refs;\nfn main() i32 { var o = String.from(\"abcd\"); const p = String.from(\"xy\"); const r = refs.longer(|a, b| a, o.as_str(), p.as_str()); o.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); ret r.len() as i32; }\n"),
    # A library keeps cleanup pads: a `SetPad` between the arguments and an
    # indirect call hid the arguments from the certificate (2026-12-08).
    "err_named_str_longer": ("pub fn first(a: str, b: str) str { ret a; }\npub fn longer(f: fn(str, str) str, a: str, b: str) str { ret f(a, b); }\n", "import refs;\nfn main() i32 { var o = String.from(\"abcd\"); const p = String.from(\"xy\"); const r = refs.longer(refs.first, o.as_str(), p.as_str()); o.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); ret r.len() as i32; }\n"),
    "ok_returned_ref_closure": ("pub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn longer(f: fn(str, str) str, a: str, b: str) str { ret f(a, b); }\npub fn pick() fn(&i32, &i32) &i32 { ret |a, b| if *a > *b { a } else { b }; }\n", "import std.io;\nimport refs;\nfn main() i32 { const f = refs.pick(); const a: i32 = 3; const b: i32 = 7; const r = f(&a, &b); io.println(\"{*r}\"); ret 0; }\n"),
    "err_returned_ref_closure": ("pub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn longer(f: fn(str, str) str, a: str, b: str) str { ret f(a, b); }\npub fn pick() fn(&i32, &i32) &i32 { ret |a, b| if *a > *b { a } else { b }; }\n", "import refs;\nfn main() i32 { const f = refs.pick(); var a: i32 = 3; const b: i32 = 7; const r = f(&a, &b); a = 9; ret *r; }\n"),
    "ok_closure_call": ("import std.thread;\npub fn call(f: fn() i32) i32 { ret f(); }\npub fn spawned(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\npub fn id(r: &i32) &i32 { ret r; }\npub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn make(x: &i32) fn() i32 { ret || *x + 1; }\n", "import std.io;\nimport refs;\nfn main() i32 { const x: i32 = 3; const r = &x; const v = refs.call(|| *r); io.println(\"{v}\"); ret 0; }\n"),
    "ok_closure_spawned_copy": ("import std.thread;\npub fn call(f: fn() i32) i32 { ret f(); }\npub fn spawned(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\npub fn id(r: &i32) &i32 { ret r; }\npub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn make(x: &i32) fn() i32 { ret || *x + 1; }\n", "import std.io;\nimport refs;\nfn main() i32 { const x: i32 = 3; const v = refs.spawned(|| x); io.println(\"{v}\"); ret 0; }\n"),
    "err_closure_spawned_borrow": ("import std.thread;\npub fn call(f: fn() i32) i32 { ret f(); }\npub fn spawned(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\npub fn id(r: &i32) &i32 { ret r; }\npub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn make(x: &i32) fn() i32 { ret || *x + 1; }\n", "import refs;\nfn main() i32 { const x: i32 = 3; const r = &x; const v = refs.spawned(|| *r); ret v; }\n"),
    "ok_fn_value_apply": ("import std.thread;\npub fn call(f: fn() i32) i32 { ret f(); }\npub fn spawned(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\npub fn id(r: &i32) &i32 { ret r; }\npub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn make(x: &i32) fn() i32 { ret || *x + 1; }\n", "import std.io;\nimport refs;\nfn main() i32 { const x: i32 = 3; const p = refs.apply(refs.id, &x); io.println(\"{*p}\"); ret 0; }\n"),
    "err_fn_value_apply": ("import std.thread;\npub fn call(f: fn() i32) i32 { ret f(); }\npub fn spawned(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\npub fn id(r: &i32) &i32 { ret r; }\npub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn make(x: &i32) fn() i32 { ret || *x + 1; }\n", "import refs;\nfn main() i32 { var x: i32 = 3; const p = refs.apply(refs.id, &x); x = 4; ret *p; }\n"),
    "ok_returned_closure": ("import std.thread;\npub fn call(f: fn() i32) i32 { ret f(); }\npub fn spawned(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\npub fn id(r: &i32) &i32 { ret r; }\npub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn make(x: &i32) fn() i32 { ret || *x + 1; }\n", "import std.io;\nimport refs;\nfn main() i32 { const x: i32 = 3; const f = refs.make(&x); io.println(\"{f()}\"); ret 0; }\n"),
    "err_returned_closure": ("import std.thread;\npub fn call(f: fn() i32) i32 { ret f(); }\npub fn spawned(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\npub fn id(r: &i32) &i32 { ret r; }\npub fn apply(f: fn(&i32) &i32, x: &i32) &i32 { ret f(x); }\npub fn make(x: &i32) fn() i32 { ret || *x + 1; }\n", "import refs;\nfn main() i32 { var x: i32 = 3; const f = refs.make(&x); x = 4; ret f(); }\n"),
    "err_returned_field_reference": ("pub struct R { r: &i32 }\npub fn make(p: &i32) R { ret R { r: p }; }\npub fn field(w: &R) &i32 { ret w.r; }\n", "import refs;\nfn main() i32 { var x: i32 = 4; const h = refs.make(&x); const p = refs.field(&h); x = 5; ret *p; }\n"),
    "ok_returned_field_reference": ("pub struct R { r: &i32 }\npub fn make(p: &i32) R { ret R { r: p }; }\npub fn field(w: &R) &i32 { ret w.r; }\n", "import std.io;\nimport refs;\nfn main() i32 { const x: i32 = 4; const h = refs.make(&x); const p = refs.field(&h); io.println(\"{*p}\"); ret 0; }\n"),
    "err_frame_two_levels": ("pub struct R { r: &i32 }\npub struct W { r: &R! }\npub struct W2 { w: W }\npub struct H { v: str }\npub fn make(p: &i32) R { ret R { r: p }; }\npub fn get(w: &R) i32 { ret *w.r; }\npub fn wrap(r: &R!) W { ret W { r: r }; }\npub fn wrap2(w: W) W2 { ret W2 { w: w }; }\npub fn keep(w: W, p: &i32) void { w.r.r = p; }\npub fn keep2(w: W2, p: &i32) void { w.w.r.r = p; }\nfn l2(pp: &&i32) R { ret R { r: *pp }; }\nfn l1(pp: &&i32) R { var q = pp; const qq = &q; ret l2(*qq); }\npub fn mk(p: &i32) R { ret l1(&p); }\nfn in2(out: &R!, pp: &&i32) void { out.r = *pp; }\nfn in1(out: &R!, p: &i32) void { var q = p; in2(out, &q); }\npub fn put(out: &R!, p: &i32) void { in1(out, p); }\nfn s1(s: str) str { ret s.view(0, 1); }\nfn s2(s: str) str { var t = s; const pt = &t; ret s1(*pt); }\npub fn first(s: str) str { ret s2(s); }\nfn v1(h: &H) str { ret h.v; }\nfn v2(h: &H) str { const s = v1(h); var t = s; const pt = &t; ret *pt; }\npub fn mkh() H { ret H { v: \"init\" }; }\npub fn viewk(dst: &H!, o: &H) void { dst.v = v2(o); }\npub fn hlen(h: &H) i32 { ret h.v.len() as i32; }\npub fn mkhs(s: str) H { ret H { v: s }; }\npub struct C { n: i32 }\npub fn mkc() C { ret C { n: 0 }; }\npub fn add(c: &C!, w: &R, n: i32) void { var t = *w.r; const pt = &t; c.n = c.n + *pt + n; }\npub fn cval(c: &C) i32 { ret c.n; }\npub fn slen(s: str) i32 { var t = s; const pt = &t; ret (*pt).len() as i32; }\npub fn total(a: &Array[str]) i32 { var n: i32 = 0; for s : a { n = n + s.len() as i32; } ret n; }\n", "import std.io;\nimport refs;\nfn main() i32 { var x: i32 = 7; const w = refs.mk(&x); x = 3; io.println(\"{refs.get(&w)}\"); ret 0; }\n"),
    "err_holder_variable_store": ("pub struct R { r: &i32 }\npub struct W { r: &R! }\npub struct W2 { w: W }\npub struct H { v: str }\npub fn make(p: &i32) R { ret R { r: p }; }\npub fn get(w: &R) i32 { ret *w.r; }\npub fn wrap(r: &R!) W { ret W { r: r }; }\npub fn wrap2(w: W) W2 { ret W2 { w: w }; }\npub fn keep(w: W, p: &i32) void { w.r.r = p; }\npub fn keep2(w: W2, p: &i32) void { w.w.r.r = p; }\nfn l2(pp: &&i32) R { ret R { r: *pp }; }\nfn l1(pp: &&i32) R { var q = pp; const qq = &q; ret l2(*qq); }\npub fn mk(p: &i32) R { ret l1(&p); }\nfn in2(out: &R!, pp: &&i32) void { out.r = *pp; }\nfn in1(out: &R!, p: &i32) void { var q = p; in2(out, &q); }\npub fn put(out: &R!, p: &i32) void { in1(out, p); }\nfn s1(s: str) str { ret s.view(0, 1); }\nfn s2(s: str) str { var t = s; const pt = &t; ret s1(*pt); }\npub fn first(s: str) str { ret s2(s); }\nfn v1(h: &H) str { ret h.v; }\nfn v2(h: &H) str { const s = v1(h); var t = s; const pt = &t; ret *pt; }\npub fn mkh() H { ret H { v: \"init\" }; }\npub fn viewk(dst: &H!, o: &H) void { dst.v = v2(o); }\npub fn hlen(h: &H) i32 { ret h.v.len() as i32; }\npub fn mkhs(s: str) H { ret H { v: s }; }\npub struct C { n: i32 }\npub fn mkc() C { ret C { n: 0 }; }\npub fn add(c: &C!, w: &R, n: i32) void { var t = *w.r; const pt = &t; c.n = c.n + *pt + n; }\npub fn cval(c: &C) i32 { ret c.n; }\npub fn slen(s: str) i32 { var t = s; const pt = &t; ret (*pt).len() as i32; }\npub fn total(a: &Array[str]) i32 { var n: i32 = 0; for s : a { n = n + s.len() as i32; } ret n; }\n", "import std.io;\nimport refs;\nfn main() i32 { const z: i32 = 0; var rr = refs.make(&z); var x: i32 = 7; const w = refs.wrap(&rr!); refs.keep(w, &x); x = 3; io.println(\"{refs.get(&rr)}\"); ret 0; }\n"),
    "err_nested_temporary_holder": ("pub struct R { r: &i32 }\npub struct W { r: &R! }\npub struct W2 { w: W }\npub struct H { v: str }\npub fn make(p: &i32) R { ret R { r: p }; }\npub fn get(w: &R) i32 { ret *w.r; }\npub fn wrap(r: &R!) W { ret W { r: r }; }\npub fn wrap2(w: W) W2 { ret W2 { w: w }; }\npub fn keep(w: W, p: &i32) void { w.r.r = p; }\npub fn keep2(w: W2, p: &i32) void { w.w.r.r = p; }\nfn l2(pp: &&i32) R { ret R { r: *pp }; }\nfn l1(pp: &&i32) R { var q = pp; const qq = &q; ret l2(*qq); }\npub fn mk(p: &i32) R { ret l1(&p); }\nfn in2(out: &R!, pp: &&i32) void { out.r = *pp; }\nfn in1(out: &R!, p: &i32) void { var q = p; in2(out, &q); }\npub fn put(out: &R!, p: &i32) void { in1(out, p); }\nfn s1(s: str) str { ret s.view(0, 1); }\nfn s2(s: str) str { var t = s; const pt = &t; ret s1(*pt); }\npub fn first(s: str) str { ret s2(s); }\nfn v1(h: &H) str { ret h.v; }\nfn v2(h: &H) str { const s = v1(h); var t = s; const pt = &t; ret *pt; }\npub fn mkh() H { ret H { v: \"init\" }; }\npub fn viewk(dst: &H!, o: &H) void { dst.v = v2(o); }\npub fn hlen(h: &H) i32 { ret h.v.len() as i32; }\npub fn mkhs(s: str) H { ret H { v: s }; }\npub struct C { n: i32 }\npub fn mkc() C { ret C { n: 0 }; }\npub fn add(c: &C!, w: &R, n: i32) void { var t = *w.r; const pt = &t; c.n = c.n + *pt + n; }\npub fn cval(c: &C) i32 { ret c.n; }\npub fn slen(s: str) i32 { var t = s; const pt = &t; ret (*pt).len() as i32; }\npub fn total(a: &Array[str]) i32 { var n: i32 = 0; for s : a { n = n + s.len() as i32; } ret n; }\n", "import std.io;\nimport refs;\nfn main() i32 { const z: i32 = 0; var rr = refs.make(&z); var x: i32 = 7; refs.keep2(refs.wrap2(refs.wrap(&rr!)), &x); x = 3; io.println(\"{refs.get(&rr)}\"); ret 0; }\n"),
    "err_store_internal_calls": ("pub struct R { r: &i32 }\npub struct W { r: &R! }\npub struct W2 { w: W }\npub struct H { v: str }\npub fn make(p: &i32) R { ret R { r: p }; }\npub fn get(w: &R) i32 { ret *w.r; }\npub fn wrap(r: &R!) W { ret W { r: r }; }\npub fn wrap2(w: W) W2 { ret W2 { w: w }; }\npub fn keep(w: W, p: &i32) void { w.r.r = p; }\npub fn keep2(w: W2, p: &i32) void { w.w.r.r = p; }\nfn l2(pp: &&i32) R { ret R { r: *pp }; }\nfn l1(pp: &&i32) R { var q = pp; const qq = &q; ret l2(*qq); }\npub fn mk(p: &i32) R { ret l1(&p); }\nfn in2(out: &R!, pp: &&i32) void { out.r = *pp; }\nfn in1(out: &R!, p: &i32) void { var q = p; in2(out, &q); }\npub fn put(out: &R!, p: &i32) void { in1(out, p); }\nfn s1(s: str) str { ret s.view(0, 1); }\nfn s2(s: str) str { var t = s; const pt = &t; ret s1(*pt); }\npub fn first(s: str) str { ret s2(s); }\nfn v1(h: &H) str { ret h.v; }\nfn v2(h: &H) str { const s = v1(h); var t = s; const pt = &t; ret *pt; }\npub fn mkh() H { ret H { v: \"init\" }; }\npub fn viewk(dst: &H!, o: &H) void { dst.v = v2(o); }\npub fn hlen(h: &H) i32 { ret h.v.len() as i32; }\npub fn mkhs(s: str) H { ret H { v: s }; }\npub struct C { n: i32 }\npub fn mkc() C { ret C { n: 0 }; }\npub fn add(c: &C!, w: &R, n: i32) void { var t = *w.r; const pt = &t; c.n = c.n + *pt + n; }\npub fn cval(c: &C) i32 { ret c.n; }\npub fn slen(s: str) i32 { var t = s; const pt = &t; ret (*pt).len() as i32; }\npub fn total(a: &Array[str]) i32 { var n: i32 = 0; for s : a { n = n + s.len() as i32; } ret n; }\n", "import std.io;\nimport refs;\nfn main() i32 { const z: i32 = 0; var w = refs.make(&z); var x: i32 = 7; refs.put(&w!, &x); x = 3; io.println(\"{refs.get(&w)}\"); ret 0; }\n"),
    "err_view_two_levels": ("pub struct R { r: &i32 }\npub struct W { r: &R! }\npub struct W2 { w: W }\npub struct H { v: str }\npub fn make(p: &i32) R { ret R { r: p }; }\npub fn get(w: &R) i32 { ret *w.r; }\npub fn wrap(r: &R!) W { ret W { r: r }; }\npub fn wrap2(w: W) W2 { ret W2 { w: w }; }\npub fn keep(w: W, p: &i32) void { w.r.r = p; }\npub fn keep2(w: W2, p: &i32) void { w.w.r.r = p; }\nfn l2(pp: &&i32) R { ret R { r: *pp }; }\nfn l1(pp: &&i32) R { var q = pp; const qq = &q; ret l2(*qq); }\npub fn mk(p: &i32) R { ret l1(&p); }\nfn in2(out: &R!, pp: &&i32) void { out.r = *pp; }\nfn in1(out: &R!, p: &i32) void { var q = p; in2(out, &q); }\npub fn put(out: &R!, p: &i32) void { in1(out, p); }\nfn s1(s: str) str { ret s.view(0, 1); }\nfn s2(s: str) str { var t = s; const pt = &t; ret s1(*pt); }\npub fn first(s: str) str { ret s2(s); }\nfn v1(h: &H) str { ret h.v; }\nfn v2(h: &H) str { const s = v1(h); var t = s; const pt = &t; ret *pt; }\npub fn mkh() H { ret H { v: \"init\" }; }\npub fn viewk(dst: &H!, o: &H) void { dst.v = v2(o); }\npub fn hlen(h: &H) i32 { ret h.v.len() as i32; }\npub fn mkhs(s: str) H { ret H { v: s }; }\npub struct C { n: i32 }\npub fn mkc() C { ret C { n: 0 }; }\npub fn add(c: &C!, w: &R, n: i32) void { var t = *w.r; const pt = &t; c.n = c.n + *pt + n; }\npub fn cval(c: &C) i32 { ret c.n; }\npub fn slen(s: str) i32 { var t = s; const pt = &t; ret (*pt).len() as i32; }\npub fn total(a: &Array[str]) i32 { var n: i32 = 0; for s : a { n = n + s.len() as i32; } ret n; }\n", "import std.io;\nimport refs;\nfn main() i32 { var o = String.from(\"abc\"); const v = refs.first(o.as_str()); o.clear(); o.push_str(\"XYZXYZXYZXYZXYZXYZXYZXYZXYZXYZXYZXYZXYZXYZXYZXYZXYZXYZ\"); io.println(\"{v}\"); ret 0; }\n"),
    "err_frame_address_call": ("pub struct R { r: &i32 }\nfn inner(out: &R!, pp: &&i32) void { out.r = *pp; }\npub fn keep(out: &R!, p: &i32) void { inner(out, &p); }\npub fn make(p: &i32) R { ret R { r: p }; }\nfn mk_in(pp: &&i32) R { ret R { r: *pp }; }\npub fn make2(p: &i32) R { ret mk_in(&p); }\npub fn get(w: &R) i32 { ret *w.r; }\n", "import std.io;\nimport refs;\nfn main() i32 { var x: i32 = 7; const w = refs.make2(&x); x = 3; io.println(\"{refs.get(&w)}\"); ret 0; }\n"),
    "err_frame_copy": ("pub struct R { r: &i32 }\npub fn make(p: &i32) R { var x = p; const pp = &x; ret R { r: *pp }; }\npub fn get(w: &R) i32 { ret *w.r; }\n", "import std.io;\nimport refs;\nfn main() i32 { var x: i32 = 4; const r = refs.make(&x); x = 5; io.println(\"{refs.get(&r)}\"); ret 0; }\n"),
    "err_value_holder_store": ("pub struct R { r: &i32 }\npub struct W { r: &R! }\npub fn make(p: &i32) R { ret R { r: p }; }\npub fn wrap(r: &R!) W { ret W { r: r }; }\npub fn keep(w: W, p: &i32) void { w.r.r = p; }\npub fn get(w: &R) i32 { ret *w.r; }\n", "import std.io;\nimport refs;\nfn main() i32 { const z: i32 = 0; var rr = refs.make(&z); var x: i32 = 7; refs.keep(refs.wrap(&rr!), &x); x = 3; io.println(\"{refs.get(&rr)}\"); ret 0; }\n"),
    "err_inherent_method_spawn": ("import std.thread;\npub struct W { k: i32 }\nimpl W { pub fn go(self: &W, f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); } }\npub fn mkw() W { ret W { k: 1 }; }\n", "import refs;\nfn main() i32 { const x: i32 = 3; const r = &x; const w = refs.mkw(); ret w.go(|| *r); }\n"),
    "ok_inherent_method_spawn_copy": ("import std.thread;\npub struct W { k: i32 }\nimpl W { pub fn go(self: &W, f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); } }\npub fn mkw() W { ret W { k: 1 }; }\n", "import std.io;\nimport refs;\nfn main() i32 { const x: i32 = 3; const w = refs.mkw(); io.println(\"{w.go(|| x)}\"); ret 0; }\n"),
    "ok_released_unretained": ("pub fn first(a: &i32, b: &i32) &i32 { ret a; }\n", "import std.io;\nimport refs;\nfn main() i32 { var a: i32 = 1; var b: i32 = 2; const r = refs.first(&a, &b); b = 9; io.println(\"{*r} {b}\"); ret 0; }\n"),
    "err_retained_kept": ("pub fn first(a: &i32, b: &i32) &i32 { ret a; }\n", "import refs;\nfn main() i32 { var a: i32 = 1; var b: i32 = 2; const r = refs.first(&a, &b); a = 9; ret *r; }\n"),
    # Plan items 37/40: a returned local reference binding; the certificate
    # retains only the arguments it may hold.
    "ok_local_reference_result": ("pub fn pick(a: &i32, b: &i32) &i32 { const r: &i32 = a; ret r; }\npub fn pick2(a: &i32, b: &i32, c: bool) &i32 { var r: &i32 = a; if c { r = b; } ret r; }\n", "import std.io;\nimport refs;\nfn main() i32 { var a: i32 = 1; var b: i32 = 2; const r = refs.pick(&a, &b); b = 9; io.println(\"{*r} {b}\"); ret 0; }\n"),
    "err_rebound_reference_result": ("pub fn pick(a: &i32, b: &i32) &i32 { const r: &i32 = a; ret r; }\npub fn pick2(a: &i32, b: &i32, c: bool) &i32 { var r: &i32 = a; if c { r = b; } ret r; }\n", "import refs;\nfn main() i32 { var a: i32 = 1; var b: i32 = 2; const r = refs.pick2(&a, &b, true); b = 9; ret *r; }\n"),
    # Closures in fields, match-arm rebinding and Array[fn] across a QZI
    # boundary: certificates keep borrowed captures and retained arguments.
    "ok_closure_field_lib": ("pub struct C { f: fn() i32 }\npub fn wrap(f: fn() i32) C { ret C { f: f }; }\npub fn call(c: &C) i32 { ret (c.f)(); }\npub fn first(a: &i32, b: &i32, c: bool) &i32 { var r: &i32 = a; match c { true: r = b, false: r = a }; ret r; }\npub fn keep_all(xs: Array[fn() i32]) Array[fn() i32] { ret xs; }\n", "import std.io;\nimport refs;\nfn main() i32 { var x: i32 = 1; if true { const r = &x; const c = refs.wrap(|| *r); io.println(\"{refs.call(&c)}\"); } x = 2; ret 0; }\n"),
    "err_closure_field_lib": ("pub struct C { f: fn() i32 }\npub fn wrap(f: fn() i32) C { ret C { f: f }; }\npub fn call(c: &C) i32 { ret (c.f)(); }\npub fn first(a: &i32, b: &i32, c: bool) &i32 { var r: &i32 = a; match c { true: r = b, false: r = a }; ret r; }\npub fn keep_all(xs: Array[fn() i32]) Array[fn() i32] { ret xs; }\n", "import refs;\nfn main() i32 { var x: i32 = 1; const r = &x; const c = refs.wrap(|| *r); x = 2; ret refs.call(&c); }\n"),
    "err_match_rebind_lib": ("pub struct C { f: fn() i32 }\npub fn wrap(f: fn() i32) C { ret C { f: f }; }\npub fn call(c: &C) i32 { ret (c.f)(); }\npub fn first(a: &i32, b: &i32, c: bool) &i32 { var r: &i32 = a; match c { true: r = b, false: r = a }; ret r; }\npub fn keep_all(xs: Array[fn() i32]) Array[fn() i32] { ret xs; }\n", "import refs;\nfn main() i32 { var a: i32 = 1; var b: i32 = 2; const r = refs.first(&a, &b, true); b = 9; ret *r; }\n"),
    "err_closure_array_lib": ("pub struct C { f: fn() i32 }\npub fn wrap(f: fn() i32) C { ret C { f: f }; }\npub fn call(c: &C) i32 { ret (c.f)(); }\npub fn first(a: &i32, b: &i32, c: bool) &i32 { var r: &i32 = a; match c { true: r = b, false: r = a }; ret r; }\npub fn keep_all(xs: Array[fn() i32]) Array[fn() i32] { ret xs; }\n", "import refs;\nfn main() i32 { var x: i32 = 1; const r = &x; var xs: Array[fn() i32] = Array.new(); xs.push(|| *r); var ys = refs.keep_all(xs); x = 2; const f = ys.remove(0); ret f(); }\n"),
    # `dyn` dispatch inside a QZI library: the result borrows the receiver.
    "ok_dyn_result_lib": ("pub trait Get { fn get(self: &Self) &i32; }\npub struct B { v: i32 }\nimpl Get for B { fn get(self: &B) &i32 { ret &self.v; } }\npub fn mk(v: i32) B { ret B { v: v }; }\npub fn via(g: &dyn Get) &i32 { ret g.get(); }\n", "import std.io;\nimport refs;\nfn main() i32 { var b = refs.mk(3); const v = *refs.via(&b); b = refs.mk(4); io.println(\"{v}\"); ret 0; }\n"),
    "err_dyn_result_lib": ("pub trait Get { fn get(self: &Self) &i32; }\npub struct B { v: i32 }\nimpl Get for B { fn get(self: &B) &i32 { ret &self.v; } }\npub fn mk(v: i32) B { ret B { v: v }; }\npub fn via(g: &dyn Get) &i32 { ret g.get(); }\n", "import refs;\nfn main() i32 { var b = refs.mk(3); const r = refs.via(&b); b = refs.mk(4); ret *r; }\n"),
    # D-038 items 8/10 (audit 2026-12-07): stores through `dyn` methods and
    # into nested aggregates of a QZI library.
    "err_dyn_store_lib": ("pub trait Put { fn put(self: &Self!, r: &i32) void; fn val(self: &Self) i32; }\npub struct Q { r: &i32 }\nimpl Put for Q { fn put(self: &Q!, r: &i32) void { self.r = r; } fn val(self: &Q) i32 { ret *self.r; } }\npub fn mkq(p: &i32) Q { ret Q { r: p }; }\npub fn mkd(p: &i32) dyn Put { ret Q { r: p }; }\n", "import refs;\nfn main() i32 { const z: i32 = 0; var d: dyn Put = refs.mkq(&z); var x: i32 = 7; d.put(&x); x = 3; ret d.val(); }\n"),
    "err_dyn_result_store_lib": ("pub trait Put { fn put(self: &Self!, r: &i32) void; fn val(self: &Self) i32; }\npub struct Q { r: &i32 }\nimpl Put for Q { fn put(self: &Q!, r: &i32) void { self.r = r; } fn val(self: &Q) i32 { ret *self.r; } }\npub fn mkq(p: &i32) Q { ret Q { r: p }; }\npub fn mkd(p: &i32) dyn Put { ret Q { r: p }; }\n", "import refs;\nfn main() i32 { const z: i32 = 0; var d = refs.mkd(&z); var x: i32 = 7; d.put(&x); x = 3; ret d.val(); }\n"),
    "ok_dyn_store_lib": ("pub trait Put { fn put(self: &Self!, r: &i32) void; fn val(self: &Self) i32; }\npub struct Q { r: &i32 }\nimpl Put for Q { fn put(self: &Q!, r: &i32) void { self.r = r; } fn val(self: &Q) i32 { ret *self.r; } }\npub fn mkq(p: &i32) Q { ret Q { r: p }; }\npub fn mkd(p: &i32) dyn Put { ret Q { r: p }; }\n", "import std.io;\nimport refs;\nfn main() i32 { const z: i32 = 0; var d = refs.mkd(&z); const x: i32 = 7; d.put(&x); io.println(\"{d.val()}\"); ret 0; }\n"),
    "err_nested_store_lib": ("pub struct H { r: &i32 }\npub struct HH { h: H }\npub fn mk(p: &i32) HH { ret HH { h: H { r: p } }; }\npub fn reset(hh: &HH!, p: &i32) void { hh.h = H { r: p }; }\npub fn read(hh: &HH) i32 { ret *hh.h.r; }\n", "import refs;\nfn main() i32 { const z: i32 = 0; var hh = refs.mk(&z); var x: i32 = 7; refs.reset(&hh!, &x); x = 3; ret refs.read(&hh); }\n"),
    "ok_nested_store_lib": ("pub struct H { r: &i32 }\npub struct HH { h: H }\npub fn mk(p: &i32) HH { ret HH { h: H { r: p } }; }\npub fn reset(hh: &HH!, p: &i32) void { hh.h = H { r: p }; }\npub fn read(hh: &HH) i32 { ret *hh.h.r; }\n", "import std.io;\nimport refs;\nfn main() i32 { const z: i32 = 0; var hh = refs.mk(&z); const x: i32 = 7; refs.reset(&hh!, &x); io.println(\"{refs.read(&hh)}\"); ret 0; }\n"),
    "ok_scalar_through_holder": ("pub struct R { r: &i32 }\npub struct C { n: i32 }\npub fn make(p: &i32) R { ret R { r: p }; }\npub fn mkc() C { ret C { n: 0 }; }\npub fn sum(w: &R, out: &C!) void { out.n = *w.r; }\npub fn val(c: &C) i32 { ret c.n; }\npub fn deref(w: R) i32 { ret *w.r; }\n", "import std.io;\nimport refs;\n\nfn main() i32 { var x: i32 = 7; var c = refs.mkc(); const w = refs.make(&x); x = 3; io.println(\"{refs.val(&c)} {x}\"); ret 0; }\n"),
}


def run(command, cwd):
    return subprocess.run(command, cwd=cwd, capture_output=True, text=True, timeout=600)


# Plan C19 (D-038 item 10): a QZI-only case for each D-038 construct not
# covered above: nested references and `Option[&&T]` (item 2), slices and
# fixed arrays of references (3), disjoint field borrows of a QZI struct (5),
# overwriting a holder's field (6) and moves, reinitialization, branches and
# loops of QZI-owned values (9). Items 1, 4, 7 and 8 are covered above;
# public generics are not exported through QZI (source dependencies only).
C19_LIBRARY = 'pub struct Pair { a: &i32, b: &i32 }\npub struct Box2 { x: i32, y: i32 }\npub struct Owner { name: String, n: i32 }\npub fn deref2(r: &&i32) &i32 { ret *r; }\npub fn wrap2(r: &&i32) Option[&&i32] { ret Some(r); }\npub fn first_ref(xs: [&i32]) &i32 { ret xs[0]; }\npub fn pick_arr(xs: &[&i32; 2]) &i32 { ret xs[1]; }\npub fn fa(b: &Box2!) &i32! { ret &b.x!; }\npub fn pair(a: &i32, b: &i32) Pair { ret Pair { a: a, b: b }; }\npub fn get_a(p: &Pair) i32 { ret *p.a; }\npub fn set_a(p: &Pair!, r: &i32) void { p.a = r; }\npub fn bump(r: &i32!) void { *r = *r + 1; }\npub fn take_name(o: Owner) String { ret o.name; }\npub fn name_of(o: &Owner) str { ret o.name.as_str(); }\npub fn make_owner(s: str) Owner { ret Owner { name: String.from(s), n: 1 }; }\n'

C19 = {
    'ok_nested_ref': (C19_LIBRARY, 'import std.io;\nimport refs;\nfn main() i32 { const x: i32 = 4; const r = &x; const v = refs.deref2(&r); io.println("{*v}"); ret 0; }\n'),
    'err_nested_ref': (C19_LIBRARY, 'import refs;\nfn main() i32 { var x: i32 = 4; const r = &x; const v = refs.deref2(&r); x = 5; ret *v; }\n'),
    'err_option_nested_ref': (C19_LIBRARY, 'import refs;\nfn main() i32 { var x: i32 = 4; const r = &x; const o = refs.wrap2(&r); x = 5; const n = match o { Some(v): **v, None: 0 }; ret n; }\n'),
    'ok_slice_of_refs': (C19_LIBRARY, 'import std.io;\nimport refs;\nfn main() i32 { const x: i32 = 4; const y: i32 = 5; const a: [&i32; 2] = [&x, &y]; io.println("{*refs.first_ref(&a)} {*refs.pick_arr(&a)}"); ret 0; }\n'),
    'err_slice_of_refs': (C19_LIBRARY, 'import refs;\nfn main() i32 { var x: i32 = 4; const y: i32 = 5; const a: [&i32; 2] = [&x, &y]; const v = refs.first_ref(&a); x = 6; ret *v; }\n'),
    'err_array_of_refs': (C19_LIBRARY, 'import refs;\nfn main() i32 { const x: i32 = 4; var y: i32 = 5; const a: [&i32; 2] = [&x, &y]; const v = refs.pick_arr(&a); y = 6; ret *v; }\n'),
    'ok_disjoint_fields': (C19_LIBRARY, 'import std.io;\nimport refs;\nfn main() i32 { var b = refs.Box2 { x: 1, y: 2 }; const px = &b.x!; refs.bump(&b.y!); *px = 3; io.println("{b.x} {b.y}"); ret 0; }\n'),
    'err_same_field': (C19_LIBRARY, 'import refs;\nfn main() i32 { var b = refs.Box2 { x: 1, y: 2 }; const px = &b.x!; refs.bump(&b.x!); *px = 3; ret b.x; }\n'),
    'ok_overwrite_field': (C19_LIBRARY, 'import std.io;\nimport refs;\nfn main() i32 { var x: i32 = 1; const y: i32 = 2; const z: i32 = 3; var p = refs.Pair { a: &x, b: &z }; p.a = &y; x = 9; io.println("{refs.get_a(&p)} {x}"); ret 0; }\n'),
    'err_overwrite_keeps_other': (C19_LIBRARY, 'import refs;\nfn main() i32 { const x: i32 = 1; const y: i32 = 2; var z: i32 = 3; var p = refs.Pair { a: &x, b: &z }; p.a = &y; z = 9; ret refs.get_a(&p) + *p.b; }\n'),
    'ok_move_reinit': (C19_LIBRARY, 'import std.io;\nimport refs;\nfn main() i32 { var o = refs.make_owner("a"); const s = refs.take_name(o); o = refs.make_owner("b"); io.println("{s} {refs.name_of(&o)}"); ret 0; }\n'),
    'err_use_after_move': (C19_LIBRARY, 'import refs;\nfn main() i32 { const o = refs.make_owner("a"); const s = refs.take_name(o); ret refs.name_of(&o).len() as i32; }\n'),
    'err_view_then_move': (C19_LIBRARY, 'import refs;\nfn main() i32 { const o = refs.make_owner("a"); const v = refs.name_of(&o); const s = refs.take_name(o); ret v.len() as i32; }\n'),
    'err_branch_move': (C19_LIBRARY, 'import refs;\nfn main() i32 { const o = refs.make_owner("a"); const k: i32 = 1; if (k > 0) { const s = refs.take_name(o); } ret refs.name_of(&o).len() as i32; }\n'),
    'err_loop_move': (C19_LIBRARY, 'import refs;\nfn main() i32 { const o = refs.make_owner("a"); var i: i32 = 0; for (i < 2) { const s = refs.take_name(o); i++; } ret 0; }\n'),
    'ok_loop_reinit': (C19_LIBRARY, 'import std.io;\nimport refs;\nfn main() i32 { var o = refs.make_owner("a"); var i: i32 = 0; for (i < 2) { const s = refs.take_name(o); o = refs.make_owner("b"); i++; } io.println("{refs.name_of(&o)}"); ret 0; }\n'),
}
EXTRA.update(C19)

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    failures = []
    with tempfile.TemporaryDirectory(prefix="quazi-qzi-borrows-") as directory:
        root = Path(directory)
        cases = [(name, LIBRARY, source) for name, source in CONSUMERS.items()]
        cases += [(name, library, source) for name, (library, source) in EXTRA.items()]
        for name, library_source, source in cases:
            check(qz, root / name, name, library_source, source, failures)
        check_module_crossings(qz, root / "module_crossings", failures)
    assert not failures, "\n".join(failures)
    accepted = sum(name.startswith("ok_") for name in [*CONSUMERS, *EXTRA])
    total = len(CONSUMERS) + len(EXTRA)
    print(f"PASS QZI borrows: {accepted} consumers accepted, {total - accepted} rejected with S10 "
          "(borrow summaries from verified certificates)")


# Two modules of one library each export `run`; only `b.run` sends its
# second argument to a thread. The QZI interface must attach
# `@thread_crossing(1)` to that function only, and building twice gives
# identical bytes.
MODULE_A = "pub fn run(n: i32, f: fn() i32) i32 { ret f() + n; }\n"
MODULE_B = ("import std.thread;\n"
            "pub fn run(n: i32, f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap() + n; }\n")


MODULE_USES = {
    "ok_module_imports": "import std.io;\nimport mods.a;\nimport mods.b;\nfn main() i32 { const x: i32 = 3; const r = &x; io.println(\"{a.run(1, || *r)} {b.run(10, || 5)}\"); ret 0; }\n",
    "err_module_b_borrow": "import mods.b;\nfn main() i32 { const x: i32 = 3; const r = &x; ret b.run(1, || *r); }\n",
}
MODULE_OUTPUT = {"ok_module_imports": "4 15"}


def check_module_crossings(qz, root, failures):
    library = root / "mods"
    (library / "src").mkdir(parents=True)
    (library / "quazi.toml").write_text('[package]\nname="mods"\n\n[lib]\npath="src/mod.qz"\n')
    (library / "src/mod.qz").write_text("pub import a;\npub import b;\n")
    (library / "src/a.qz").write_text(MODULE_A)
    (library / "src/b.qz").write_text(MODULE_B)
    artifacts = []
    for build in ("first", "second"):
        artifact = root / f"mods-{build}.qzi"
        built = run([qz, "build", "--silent", "--no-incremental", "-o", str(artifact)], library)
        assert built.returncode == 0, built.stdout + built.stderr
        artifacts.append(artifact.read_bytes())
    if artifacts[0] != artifacts[1]:
        failures.append("module_crossings: two builds of one library differ")
    marked = artifacts[0].count(b"@thread_crossing(1)\npub fn run(")
    if marked != 1:
        failures.append(f"module_crossings: {marked} `run` functions marked as thread crossing, expected 1")
    # Each module of the library is importable from the QZI alone (the
    # gateway re-exports modules, not only names), with its own crossings.
    for name, source in MODULE_USES.items():
        app = root / name
        (app / "src").mkdir(parents=True)
        (app / "quazi.toml").write_text(
            f'[package]\nname="{name}"\n\n[dependencies]\nmods = {{ path = "{root / "mods-first.qzi"}", type = "qzi" }}\n\n'
            '[build]\nentry="src/main.qz"\n')
        (app / "src/main.qz").write_text(source)
        result = run([qz, "run", "--silent", "--no-incremental"], app)
        text = result.stdout + result.stderr
        if name.startswith("err_") and "error[S10]" not in text:
            failures.append(f"{name}: expected S10, got {text[-300:]}")
        if name.startswith("ok_") and ("error[" in text or result.returncode != 0 or text.strip() != MODULE_OUTPUT[name]):
            failures.append(f"{name}: expected {MODULE_OUTPUT[name]!r}, got {text[-300:]}")


def check(qz, root, name, library_source, source, failures):
    """Build `library_source` to a QZI and run `source` against it."""
    library = root / "refs"
    (library / "src").mkdir(parents=True)
    (library / "quazi.toml").write_text('[package]\nname="refs"\n\n[lib]\npath="src/lib.qz"\n')
    (library / "src/lib.qz").write_text(library_source)
    artifact = root / "refs.qzi"
    built = run([qz, "build", "--silent", "--no-incremental", "-o", str(artifact)], library)
    assert built.returncode == 0, built.stdout + built.stderr
    app = root / "app"
    (app / "src").mkdir(parents=True)
    (app / "quazi.toml").write_text(
        f'[package]\nname="{name}"\n\n[dependencies]\nrefs = {{ path = "{artifact}", type = "qzi" }}\n\n'
        '[build]\nentry="src/main.qz"\n')
    (app / "src/main.qz").write_text(source)
    result = run([qz, "run", "--silent", "--no-incremental"], app)
    text = result.stdout + result.stderr
    if name.startswith("err_") and "error[S10]" not in text:
        failures.append(f"{name}: expected S10, got {text[-300:]}")
    if name.startswith("ok_") and ("error[" in text or result.returncode != 0):
        failures.append(f"{name}: expected success, got {text[-300:]}")


if __name__ == "__main__":
    main()
