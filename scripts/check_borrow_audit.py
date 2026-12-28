#!/usr/bin/env python3
"""Regressions of the borrow-checker audit (D-038 item 11, round 2, plan
C20t-C20ah) outside match ownership (`check_match_ownership.py`): views taken
through an exclusive reference binding, trait calls through `dyn` and
trait-bounded receivers (exclusive receivers write, unknown implementations
may store any argument), stores of an implicitly borrowed receiver, views of
by-value loop elements, user `Index` keys and closures returning the address
of their reference parameter; fields (also fixed-array fields) moved into
an operand before a `?` exit and fields of `self` assigned in a `free` hook
(C20ak, C20ay, C20al); and the
round's false positives (C20z, C20aa, C20ad, C20af, C20an), with the holes
its review found (reference pattern parts, elements iterated through a
reference value, `&T!` method arguments and fields). Each
unsafe program is rejected; each safe one builds and runs exactly
(valgrind-clean when valgrind is available)."""

import argparse
import os
import shutil
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

LONG = '"a long string that is definitely more than 32 bytes long"'

REJECTED = {
    # Batch 10 review 2: a type's bounds follow the impl's argument order (C20hw).
    "bound_of_a_reordered_impl_parameter": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct N { n: i64 }
struct P[X, Y] { a: X, b: Y }
struct Q[T] { v: T }
struct R[X, Y: Sh] { a: X, b: Y }
struct C2[X: Copy, Y] { a: X, b: Y }
impl C2[Y, X] { fn dup(self: &C2[Y, X], x: X) usize { const y = x; const z = x; ret 1; } }
fn main() void { const g = C2 { a: 1 as i64, b: String.from("a string that is long") }; const r = g.dup(String.from("some other long string value")); io.println("{r}"); }
""", "use of moved value 'x'", 'S10'),
    "bound_of_a_pinned_impl_parameter": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct N { n: i64 }
struct P[X, Y] { a: X, b: Y }
struct Q[T] { v: T }
struct R[X, Y: Sh] { a: X, b: Y }
struct C2[X: Copy, Y] { a: X, b: Y }
impl C2[i64, X] { fn dup(x: X) usize { const y = x; const z = x; ret 1; } }
fn main() void { const r = C2.dup(String.from("some other long string value")); io.println("{r}"); }
""", "use of moved value 'x'", 'S10'),
    "trait_bound_of_a_reordered_impl_parameter": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct N { n: i64 }
struct P[X, Y] { a: X, b: Y }
struct Q[T] { v: T }
struct R[X, Y: Sh] { a: X, b: Y }
struct G[X: Sh, Y] { a: X, b: Y }
impl G[Y, X] { fn m(self: &G[Y, X]) i64 { ret self.b.sh(); } }
fn main() void { const g = G { a: A { n: 4 }, b: N { n: 5 } }; io.println("{g.m()}"); }
""", 'no method `sh` on `X`', 'S04'),
    # C20fv: no callee parameter name leaks into an argument.
    "uninferred_type_argument_of_an_argument": ("""import std.io;
fn cnt[T](a: Array[T]) usize { ret a.len(); }
fn o[T](x: T) usize { ret cnt(Array.new()); }
fn main() void { io.println("{o(3)}"); }
""", "cannot infer type argument `T` of `Array.new`", "S08"),
    # Batch 13 review: `Display` of an uncovered instance in a generic body;
    # a field taken out of a binding destroyed whole by its `free` hook.
    "generic_display_of_an_uncovered_instance": ("""import std.io;
struct Q[T] { v: T }
impl Display for Q[String] { fn to_string(self: &Q[String]) String { ret "S{self.v}"; } }
fn show[T](x: &Q[T]) void { io.println("{x}"); }
fn main() void { const g = Q { v: 5 as i64 }; show(&g); }
""", 'has no checked string representation', "S06"),
    "generic_display_of_an_uncovered_field": ("""import std.io;
struct Q[T] { v: T }
struct W[T] { q: Q[T] }
impl Display for Q[String] { fn to_string(self: &Q[String]) String { ret "S{self.v}"; } }
impl Display for W[T] { fn to_string(self: &W[T]) String { ret "w{self.q}"; } }
fn main() void { const w = W { q: Q { v: 5 as i64 } }; io.println("{w}"); }
""", 'has no checked string representation', "S06"),
    "hooked_field_arm_as_a_placeholder": ("""import std.io;
struct Hk { s: String, n: i64 }
impl Hk { fn free(self: Hk) void { io.println("free"); } fn nm(self: &Hk) usize { ret self.s.len(); } }
struct W { h: Hk, t: String }
fn hk() Hk { ret Hk { s: String.from("hook"), n: 3 }; }
fn w() W { ret W { h: hk(), t: String.from("tail") }; }
fn main() void {
    io.println("{(match Some(w()) { Some(v): v.h.s, None: String.from(\\"x\\") })}");
    const b = match Some(hk()) { Some(v): v.s.len(), None: 0 }; io.println("{b}");
    io.println((match Some(w()) { Some(v): v.t, None: String.from("x") }).as_str());
    
}
""", 'which has a `free` hook', "S10"),
    "hooked_field_arm_as_a_receiver": ("""import std.io;
struct Hk { s: String, n: i64 }
impl Hk { fn free(self: Hk) void { io.println("free"); } fn nm(self: &Hk) usize { ret self.s.len(); } }
struct W { h: Hk, t: String }
fn hk() Hk { ret Hk { s: String.from("hook"), n: 3 }; }
fn w() W { ret W { h: hk(), t: String.from("tail") }; }
fn main() void {
    const a = match Some(hk()) { Some(v): v.n, None: 0 }; io.println("{a}");
    const b = match Some(hk()) { Some(v): v.s.len(), None: 0 }; io.println("{b}");
    io.println((match Some(w()) { Some(v): v.t, None: String.from("x") }).as_str());
    io.println((match Some(hk()) { Some(v): v.s, None: String.from("x") }).as_str());
}
""", 'which has a `free` hook', "S10"),
    # Batch 13 review: a generic body calling a method whose impl does not
    # cover the instance; parts of a hooked struct pattern yielded by an arm.
    "trait_method_of_an_uncovered_instance": ("""import std.io;
struct Q[T] { v: T }
trait Sz { fn sz(self: &Self) usize; }
impl Sz for Q[String] { fn sz(self: &Q[String]) usize { ret self.v.len(); } }
fn show[T](x: &Q[T]) void { const n = x.sz(); io.println("{n}"); }
fn main() void { const g = Q { v: 5 as i64 }; show(&g); }
""", 'but its impl is for', "S04"),
    "method_of_an_uncovered_partly_concrete_impl": ("""import std.io;
struct Q[T] { v: T }
struct P[K, V] { k: K, v: V }
impl P[String, V] { fn kl(self: &P[String, V]) usize { ret self.k.len(); } fn wrap[X](self: &P[String, V], x: X) X { ret x; } }
fn gk[V](p: &P[String, V]) usize { ret p.kl() + p.wrap(1 as usize); }
fn gb[K, V](p: &P[K, V]) usize { ret p.kl(); }
fn main() void { const p = P { k: 7 as i64, v: 1.5 }; io.println("{} {}", 1, gb(&p)); }
""", 'but its impl is for', "S04"),
    "method_of_a_repeated_parameter_impl": ("""import std.io;
struct P[A, B] { a: A, b: B }
impl P[X, X] { fn sm(self: &P[X, X]) &X { ret &self.b; } }
fn show[A, B](p: &P[A, B]) void { const r = p.sm(); io.println("{r}"); }
fn main() void { const p = P { a: String.from("s"), b: 7 as i64 }; show(&p); }
""", 'but its impl is for', "S04"),
    "hooked_struct_pattern_arm_as_a_receiver": ("""import std.io;
struct Hk { s: String, n: i64 }
impl Hk { fn free(self: Hk) void { io.println("free"); } fn nm(self: &Hk) usize { ret self.s.len(); } }
struct W { h: Hk, t: String }
fn hk() Hk { ret Hk { s: String.from("hook"), n: 3 }; }
fn w() W { ret W { h: hk(), t: String.from("tail") }; }
fn main() void { io.println((match hk() { Hk { s, n }: s }).as_str()); }
""", 'which has a `free` hook', "S10"),
    "nested_hooked_struct_pattern_arm": ("""import std.io;
struct Hk { s: String, n: i64 }
impl Hk { fn free(self: Hk) void { io.println("free"); } fn nm(self: &Hk) usize { ret self.s.len(); } }
struct W { h: Hk, t: String }
fn hk() Hk { ret Hk { s: String.from("hook"), n: 3 }; }
fn w() W { ret W { h: hk(), t: String.from("tail") }; }
fn main() void { io.println((match Some(hk()) { Some(Hk { s, n }): s, None: String.from("x") }).as_str()); }
""", 'which has a `free` hook', "S10"),
    # Batch 14: `[]` of an uncovered instance (C20im); a narrow index stays
    # checked through a bound (C20gc).
    "index_of_an_uncovered_instance": ("""import std.io;
struct Q[T] { v: T }
impl Index[usize, usize] for Q[String] { fn index(self: &Q[String], i: usize) usize { ret i + self.v.len(); } }
fn gq[T](q: Q[T]) usize { ret q[1]; }
fn main() void { io.println("{}", gq(Q { v: 5 as i64 })); }
""", "but its impl is for", "S04"),
    "narrow_index_through_a_bound": ("""struct G { k: i64 }
impl Index[u8, i64] for G { fn index(self: &G, i: u8) i64 { ret i as i64; } }
fn f[C: Index[u8, i64]](c: &C, i: i32) i64 { ret c[i]; }
fn main() void { const a = G { k: 5 }; f(&a, 300); }
""", "expected `u8`, found `i32`", "S01"),
    # Batch 14 review: a `match` value or a `const` array lends no field to an
    # assignment (C20io).
    "assignment_to_a_field_of_a_match": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { const c = true; const w = mnp(); (match c { true: w, _: mnp() }).p.a = 77; io.println("{w.p.a}"); (match c { true: w, _: mnp() }).s = String.from("rr"); io.println("{w.s}"); }
""", 'cannot assign to a field of a `match` or `if` value', "S07"),
    "compound_assignment_to_a_field_of_a_match": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { const c = true; const w = mnp(); (match c { true: w, _: mnp() }).p.a += 1; }
""", 'cannot assign to a field of a `match` or `if` value', "S07"),
    "assignment_to_an_element_field_of_a_match": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { const c = true; const w = mnp(); (match c { true: w.y, _: ya() })[0].a = 7; io.println("{w.y[0].a}"); }
""", 'cannot assign to a field of a `match` or `if` value', "S07"),
    "assignment_to_an_element_field_of_a_const": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { const a = [Pc { a: 1, b: 1 }]; a[0].a = 5; io.println("{a[0].a}"); }
""", "cannot assign to a field of const 'a'", "S07"),
    "assignment_through_a_field_of_a_const": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { const w = mnp(); w.y[0].a = 7; io.println("{w.y[0].a}"); }
""", "cannot assign to a field of const 'w'", "S07"),
    # Batch 14 review 2: elements of a `const`, also through a cast (C20io).
    "assignment_to_an_element_of_a_const": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
@derive(Copy) struct Pi { i: Pc, k: i64 }
@derive(Copy) enum Ec { X, Z(i64), P(Pc) }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } fn eat(self: Hk) i64 { ret self.id; } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Hp { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Hp { fn free(self: Hp) void { io.println("free hp"); } fn pr(self: &Hp) &Pc { ret &self.p; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } fn eat(self: Np) i64 { ret self.p.a; } }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); y.push(Pc { a: 32, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn pz() Pc { ret Pc { a: 0, b: 0 }; }
fn onp(b: bool) Option[Np] { if b { ret Some(mnp()); } ret None; }
fn ohk(b: bool, n: i64) Option[Hk] { if b { ret Some(hk(n)); } ret None; }
struct Wo { o: Option[Hk], h: Hk, k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), h: hk(2), k: 3 }; }
fn ns(s: &str) String { ret String.from(s); }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn boom(b: bool) i64 { if b { panic("boom"); } ret 3; }
struct Rw { r: [[i64; 2]; 2] } struct Hs { a: [String; 2] }
fn main() void { const c = true; const t = [1, 2]; t[0] = 5; io.println("{t[0]}"); }
""", "cannot assign to an element of const 't'", "S07"),
    "assignment_to_a_nested_element_of_a_const": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Wn { h: Hk, t: Hk, a: [Hk; 2], s: String }
fn mwn() Wn { ret Wn { h: hk(1), t: hk(2), a: [hk(3), hk(4)], s: String.from("wn") }; }
fn h2() [Hk; 2] { ret [hk(7), hk(8)]; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(1); }
fn main() void { const n = [[1, 2], [3, 4]]; n[1][0] = 8; }
""", "cannot assign to an element of const 'n'", "S07"),
    "assignment_to_an_element_of_a_field_of_a_const": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
@derive(Copy) struct Pi { i: Pc, k: i64 }
@derive(Copy) enum Ec { X, Z(i64), P(Pc) }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } fn eat(self: Hk) i64 { ret self.id; } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Hp { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Hp { fn free(self: Hp) void { io.println("free hp"); } fn pr(self: &Hp) &Pc { ret &self.p; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } fn eat(self: Np) i64 { ret self.p.a; } }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); y.push(Pc { a: 32, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn pz() Pc { ret Pc { a: 0, b: 0 }; }
fn onp(b: bool) Option[Np] { if b { ret Some(mnp()); } ret None; }
fn ohk(b: bool, n: i64) Option[Hk] { if b { ret Some(hk(n)); } ret None; }
struct Wo { o: Option[Hk], h: Hk, k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), h: hk(2), k: 3 }; }
fn ns(s: &str) String { ret String.from(s); }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn boom(b: bool) i64 { if b { panic("boom"); } ret 3; }
struct Rw { r: [[i64; 2]; 2] } struct Hs { a: [String; 2] }
fn main() void { const c = true; const w = mnp(); w.f[0] = pz(); const h = Hs { a: [ns("a"), ns("b")] }; h.a[0] = ns("zz"); io.println("{w.f[0].a} {h.a[0]}"); }
""", "cannot assign to an element of const 'w'", "S07"),
    "assignment_to_an_element_of_a_match": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
@derive(Copy) struct Pi { i: Pc, k: i64 }
@derive(Copy) enum Ec { X, Z(i64), P(Pc) }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } fn eat(self: Hk) i64 { ret self.id; } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Hp { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Hp { fn free(self: Hp) void { io.println("free hp"); } fn pr(self: &Hp) &Pc { ret &self.p; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } fn eat(self: Np) i64 { ret self.p.a; } }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); y.push(Pc { a: 32, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn pz() Pc { ret Pc { a: 0, b: 0 }; }
fn onp(b: bool) Option[Np] { if b { ret Some(mnp()); } ret None; }
fn ohk(b: bool, n: i64) Option[Hk] { if b { ret Some(hk(n)); } ret None; }
struct Wo { o: Option[Hk], h: Hk, k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), h: hk(2), k: 3 }; }
fn ns(s: &str) String { ret String.from(s); }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn boom(b: bool) i64 { if b { panic("boom"); } ret 3; }
struct Nn { a: [Pc; 1] } struct Tt { a: [Pc; 2], y: Array[Pc], n: Nn, x: i64, z: [i64; 2] } fn mt() Tt { ret Tt { a: [pz(), pz()], y: ya(), n: Nn { a: [pz()] }, x: 1, z: [1, 2] }; } impl Pc { fn bump(self: &Pc!) void { self.a += 100; } } fn bp(p: &Pc!) void { p.a = 9; } fn pc(t: Tt) void { t.a[0].a = 4; io.println("{t.a[0].a}"); }
fn main() void { const c = true; const t = mt(); (match c { true: t, _: mt() }).z[0] = 4; io.println("{t.z[0]}"); }
""", 'cannot assign to an element of a `match` or `if` value', "S07"),
    "assignment_to_a_field_of_a_cast_const": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
@derive(Copy) struct Pi { i: Pc, k: i64 }
@derive(Copy) enum Ec { X, Z(i64), P(Pc) }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } fn eat(self: Hk) i64 { ret self.id; } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Hp { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Hp { fn free(self: Hp) void { io.println("free hp"); } fn pr(self: &Hp) &Pc { ret &self.p; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } fn eat(self: Np) i64 { ret self.p.a; } }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); y.push(Pc { a: 32, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn pz() Pc { ret Pc { a: 0, b: 0 }; }
fn onp(b: bool) Option[Np] { if b { ret Some(mnp()); } ret None; }
fn ohk(b: bool, n: i64) Option[Hk] { if b { ret Some(hk(n)); } ret None; }
struct Wo { o: Option[Hk], h: Hk, k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), h: hk(2), k: 3 }; }
fn ns(s: &str) String { ret String.from(s); }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn boom(b: bool) i64 { if b { panic("boom"); } ret 3; }
struct Nn { a: [Pc; 1] } struct Tt { a: [Pc; 2], y: Array[Pc], n: Nn, x: i64, z: [i64; 2] } fn mt() Tt { ret Tt { a: [pz(), pz()], y: ya(), n: Nn { a: [pz()] }, x: 1, z: [1, 2] }; } impl Pc { fn bump(self: &Pc!) void { self.a += 100; } } fn bp(p: &Pc!) void { p.a = 9; } fn pc(t: Tt) void { t.a[0].a = 4; io.println("{t.a[0].a}"); }
fn main() void { const c = true; const t = mt(); (t as Tt).x = 9; io.println("{t.x}"); }
""", "cannot assign to a field of const 't'", "S07"),
    # Batch 13: loops over slices of owning elements, `Display` of another
    # instance, impls of unnamed types (C20if, C20ic, C20id).
    "loop_over_a_slice_of_owning_elements": ("""import std.io;
struct P { a: String }
fn s(xs: &[P]) usize { var t = 0 as usize; for p : xs { t += p.a.len(); } ret t; }
fn go(...xs: P) void { io.println("{}", s(&xs)); }
fn main() void { go(P { a: String.from("x") }); }
""", 'cannot iterate over a slice', "S10"),
    "display_impl_of_another_instance": ("""import std.io;
struct Q[T] { v: T }
impl Display for Q[i64] { fn to_string(self: &Q[i64]) String { ret "i{self.v}"; } }
fn main() void { const a = Q { v: true }; io.println("{a}"); }
""", 'format requires a numeric value', "S06"),
    "trait_impl_for_a_fixed_array": ("""import std.io;
trait Sh { fn n(self: &Self) i64; }
impl Sh for [i64; 3] { fn n(self: &[i64; 3]) i64 { ret 3; } }
fn main() void { const a: [i64; 3] = [1, 2, 3]; io.println("{a.n()}"); }
""", 'cannot have an `impl`', "S14"),
    "inherent_impl_for_a_fixed_array": ("""import std.io;
impl [i64; 3] { fn n(self: &[i64; 3]) i64 { ret 3; } }
fn main() void { const a: [i64; 3] = [1, 2, 3]; io.println("{a.n()}"); }
""", 'cannot have an `impl`', "S14"),
    # Batch 11 review: a local converted to `dyn` by a receiver's arm had two
    # owners (C20hx).
    "receiver_arm_converts_a_local": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }

fn main() void { const c = true; const y = K { s: String.from("yy"), k: 1 }; const n = (match c { false: one(), _: y }).ea(); io.println("{n}"); }
""", "bind the whole `match`/`if` to a `const` first", "S10"),
    # Batch 11: silent wrong results that are errors now.
    "placeholder_of_an_array": ("""import std.io;
fn main() void { const a = [7, 8]; io.println("{a}"); }
""", 'convert `[i32; 2]` explicitly', 'S06'),
    "placeholder_of_function_values": ("""import std.io;
fn cb() i64 { ret 5; }
fn main() void { const c: fn() i64 = cb; const k = 3; const f = || k; io.println("{c}"); io.println("{f}"); const s = "{[1, 2]}"; }
""", 'convert `fn() i64` explicitly', 'S06'),
    "placeholder_of_a_type_parameter": ("""import std.io;
fn sh[T](x: T) void { io.println("{x}"); }
fn cb() i64 { ret 5; }
fn main() void { sh([1, 2]); const c: fn() i64 = cb; sh(c); }
""", 'has no checked string representation', 'S06'),
    "integer_and_bool_do_not_unify": ("""import std.io;
fn main() void { const a = [5, true]; const k = 1; const b = match k { 1: 5, _: true }; io.println("{b}"); }
""", 'expected i32, got bool', 'S01'),
    "closure_changes_its_loop_variable_in_the_header": ("""import std.io;
fn bump(i: &i64!) i64 { *i += 10; ret *i; }
fn main() void { for var i = 0 as i64; (|| bump(&i!))() < 30; i += 1 { io.println("{i}"); } }
""", 'in the header of its own loop', 'S07'),
    "closure_calls_an_exclusive_bound_method": ("""import std.io;
trait Bumper { fn up(self: &Self!) i64; }
@derive(Copy) struct W { n: i64 }
impl Bumper for W { fn up(self: &W!) i64 { self.n += 1; ret self.n; } }
fn gen[T: Bumper + Copy + Transfer](w: T) i64 { var x = w; const f = || x.up(); f(); f(); ret x.up(); }
fn main() void { io.println("{gen(W { n: 0 })}"); }
""", 'method with an exclusive receiver on captured `x`', 'S07'),
    # C20fr: a variadic `index` read the plain operand as a slice.
    "variadic_index_reads_the_operand_as_a_slice": ("""import std.io;
struct G { n: i64 }
impl Index[i64, i64] for G { fn index(self: &G, ...i: i64) i64 { ret i[1]; } }
fn main() void { const g = G { n: 1 }; io.println("{g[4096]}"); }
""", "trait methods are not variadic", "S14"),
    # C20fj: equality is rechecked per specialization.
    "generic_equality_of_a_callback_and_an_integer": ("""import std.io;
fn eqn[T](x: T, n: u64) bool { ret x == n; }
fn five() i64 { ret 5; }
fn main() void { const f: fn() i64 = five; io.println("{eqn(f, 5)}"); }
""", "== not valid for unsupported operand type", "S06"),
    # Batch 10: calls analysis cannot resolve are errors, not failures of
    # code generation (C20gt, C20ex).
    "slice_has_no_is_empty": ("""import std.io;
fn f(...xs: i64) bool { ret xs.is_empty(); }
fn main() void { io.println("{f(1)} {f()}"); }
""", "no method `is_empty` on type `[i64]`", "S04"),
    "named_arguments_through_a_bound": ("""import std.io;
trait Clr { fn clr(self: &Self, a: str, b: i64) i64; }
struct W { n: i64 }
impl Clr for W { fn clr(self: &W, a: str, b: i64) i64 { ret b * 10 + a.len() as i64; } }
fn f[T: Clr](t: &T) i64 { ret t.clr(b=1, a="xyz"); }
fn main() void { const w = W { n: 4 }; io.println("{f(&w)}"); }
""", "named arguments are not supported for calls through a trait bound", "S09"),
    # Batch 9 review 2: a view of a user `[]` result, a closure holding a
    # `Copy` receiver, and a guard on a cast place.
    "view_of_a_user_index_result": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
fn main() void { const g = is_(); const s = g[0].as_str(); const t = S0("12345678"); const u = S0("abcdefgh"); const v = is_(); io.println("{s}"); }
""", 'cannot store a string view borrowed from a temporary owner; keep the o'),
    "reference_into_a_user_index_result": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
fn main() void { const g = IA { v: mk(1) }; const r = g[1].a.opt(); const w = mk(9); const u = mk(8); io.println("{r.unwrap()}"); }
""", 'cannot store a string view borrowed from a temporary owner; keep the o'),
    "returned_view_of_a_user_index_result": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
fn f(g: &IS) str { ret g[0].as_str(); }
fn main() void { const g = is_(); const s = f(&g); const u = S0("abcdefgh"); const x = mk(3); io.println("{s}"); }
""", 'cannot return a borrowed value (string view, reference or closure capt'),
    "user_index_result_stores_a_reference_to_itself": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
fn main() void { const g = IA { v: mk(1) }; const z: i64 = 0; var k = K { r: &z }; g[1].a.keep(&k!); const w = mk(5); io.println("{k.r}"); }
""", 'cannot store a view of a temporary owner in `k`; keep the owner in a l'),
    "view_of_a_bounded_index_result": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
fn gs[C: Index[i64, String]](c: &C) i64 { const s = c[0].as_str(); const t = S0("zzzzzzz"); ret if s == "owned-bb" { 1 } else { 0 }; }
fn main() void { const g = is_(); io.println("{gs(&g)}"); }
""", 'cannot store a string view borrowed from a temporary owner; keep the o'),
    "closure_outlives_its_copy_receiver": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
impl A { fn cl(self: &A) fn() i64 { ret || self.x; } }
fn main() void { const z: i64 = 0; var h: fn() i64 = || 0 as i64; if true { const a = A { x: 1, y: 2 }; h = a.cl(); } const q = mk(7); io.println("{h()}"); }
""", 'closure `h` would outlive its owner `a`'),
    "guard_replaces_a_cast_place": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
fn main() void { var v = mk(1); const n = match (v as V) { e if reset(&v!) == 1: 9, e: e.y }; io.println("{n}"); }
""", 'cannot exclusively borrow `v` while it is already borrowed (borrowed a'),
    # C20gb: a literal arm or element takes the narrow type and must fit it.
    "literal_arm_out_of_range": ("""import std.io;
fn take(i: u8) i64 { ret i as i64; }
fn main() void { const c = true; const x: u8 = if c { 300 } else { 1 }; io.println("{x}"); }
""", "does not fit in `u8`", "S06"),
    "literal_arm_argument_out_of_range": ("""import std.io;
fn take(i: u8) i64 { ret i as i64; }
fn main() void { const c = true; io.println("{take(match c { true: if c { 256 } else { 1 }, false: 3 })}"); }
""", "does not fit in `u8`", "S06"),
    "literal_beside_a_narrow_value_out_of_range": ("""import std.io;
fn take(i: u8) i64 { ret i as i64; }
fn main() void { const c = true; const x: u8 = 5; const y = [x, 300]; io.println("{y[1]}"); }
""", "does not fit in `u8`", "S06"),
    # Batch 9 review: a guard on a value an `if` or `match` yields, and
    # references into parts of temporaries.
    "guard_replaces_the_place_an_if_scrutinee_yields": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
fn main() void { var v = mk(1); const c = true; const n = match if c { v } else { mk(2) } { e if reset(&v!) == 1: 9, e: e.y }; io.println("{n}"); }
""", "cannot exclusively borrow `v` while it is already borrowed"),
    "if_receiver_field_replaced_by_an_argument": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
fn main() void { var h = H { v: mk(1) }; const n = (if true { h.v } else { mk(3) }).a.by(seth(&h!) + 2); io.println("{n}"); }
""", "cannot exclusively borrow `h` while it is already borrowed"),
    "reference_into_a_temporary_an_if_yields": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
fn main() void { const c = true; const v = mk(3); const r = (if c { mk(1) } else { v }).a.opt(); const w = mk(7); io.println("{r.unwrap()} {w.x}"); }
""", "temporary owner"),
    "reference_into_a_try_temporary": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
fn gg() Option[V] { ret Some(mk(1)); }
fn q() Option[i64] { const r = gg()?.a.opt(); const w = mk(7); ret Some(*r.unwrap() + w.x - w.x); }
fn main() void { io.println("{q().unwrap()}"); }
""", "temporary owner"),
    "reference_into_an_array_literal_temporary": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
fn main() void { const r = [mk(1), mk(2)][1].a.opt(); const w = mk(7); io.println("{r.unwrap()} {w.x}"); }
""", "temporary owner"),
    # C20hp: an `if` or `match` receiver lends the place an arm yields.
    "branch_receiver_place_replaced_by_an_argument": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
impl A {
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
}
struct K { r: &i64 }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn setfirst(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn sum(v: V) i64 { ret v.y; }
impl V { fn by(self: &V, n: i64) i64 { ret self.y + n; } }
fn main() void { var v = mk(1); const u = mk(2); const c = true; const n = (if c { v } else { u }).by(reset(&v!)); io.println("{n}"); }
""", "cannot exclusively borrow `v` while it is already borrowed"),
    "match_receiver_part_replaced_by_an_argument": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
impl A {
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
}
struct K { r: &i64 }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn setfirst(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn sum(v: V) i64 { ret v.y; }
impl V { fn by(self: &V, n: i64) i64 { ret self.y + n; } }
fn main() void { var v = mk(1); const n = (match v { e: e }).by(reset(&v!)); io.println("{n}"); }
""", "cannot exclusively borrow `v` while it is already borrowed"),
    # C20ho: a `&self` method lends the storage of a `Copy` receiver too.
    "reference_out_of_a_copy_local_outlives_it": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
impl A {
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
}
struct K { r: &i64 }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn setfirst(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn sum(v: V) i64 { ret v.y; }
fn main() void { const z: i64 = 0; var hold = &z; if true { const e = mk(1); hold = e.a.xr(); } io.println("{hold}"); }
""", "refers to an unavailable owner `e`"),
    "reference_out_of_a_copy_binding_outlives_the_arm": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
impl A {
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
}
struct K { r: &i64 }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn setfirst(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn sum(v: V) i64 { ret v.y; }
fn main() void { const v = mk(1); const z: i64 = 0; var hold = &z; match v { e: hold = e.a.xr() }; io.println("{hold}"); }
""", "refers to an unavailable owner `e`"),
    "copy_receiver_stores_a_reference_to_itself": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
impl A {
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
}
struct K { r: &i64 }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn setfirst(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn sum(v: V) i64 { ret v.y; }
fn main() void { const v = mk(1); const z: i64 = 0; var k = K { r: &z }; match v { e: e.a.keep(&k!) }; io.println("{k.r}"); }
""", "refers to an unavailable owner `e`"),
    # Batch 4: a reference type argument stands in for its referent only
    # through borrowing methods that name `Self` nowhere else (C20es); a
    # trait impl for a reference (C20es); exclusive access through a shared
    # level of a reference chain, also one held in a field (C20eu); `[]`
    # through a reference to a reference.
    "shared_reference_argument_for_an_exclusive_method": ("""import std.io;
trait Bumper { fn up(self: &Self!) void; }
struct W { x: i64 }
impl Bumper for W { fn up(self: &W!) void { self.x += 7; } }
fn gb[T: Bumper](x: T) void { }
fn main() void { const w = W { x: 1 }; gb(&w); io.println("{w.x}"); }
""", "`&W` does not implement `Bumper`, required by `T` of `gb`: a reference stands in for its referent only when", "S04"),
    "shared_str_argument_for_an_exclusive_method": ("""import std.io;
trait Bump { fn bump(self: &Self!) void; fn n(self: &Self) usize; }
impl Bump for str { fn bump(self: &str!) void { *self = "zz"; } fn n(self: &str) usize { ret self.len(); } }
fn f[T: Bump](x: T) void { var y = x; y.bump(); }
fn main() void { const owned = String.from("hello world, quite long text"); const s: str = owned.as_str(); f(&s); io.println("{owned}"); }
""", "`bump` takes `self: &Self!`, which a shared reference cannot lend", "S04"),
    "reference_to_a_str_view_type_argument": ("""import std.io;
trait Len2 { fn len2(self: &Self) usize; }
impl Len2 for str { fn len2(self: &str) usize { ret self.len(); } }
fn f[T: Len2](x: &T) usize { ret x.len2(); }
fn main() void { var s: str = "hello"; const r = &s!; io.println("{f(&r)}"); }
""", "a reference to a `str` view is not supported there", "S04"),
    "by_value_self_of_a_copy_struct_through_a_reference": ("""import std.io;
@derive(Copy)
struct C { a: i64, b: i64 }
trait Val { fn val(self: Self) i64; }
impl Val for C { fn val(self: C) i64 { ret self.a + self.b; } }
fn f[T: Val](a: T) i64 { ret a.val(); }
fn main() void { const c = C { a: 1, b: 2 }; io.println("{f(&c)}"); }
""", "`val` does not borrow `self`", "S04"),
    "associated_function_returning_self_for_a_reference": ("""import std.io;
trait Mk { @associated fn mk() Self; fn get(self: &Self) i64; }
struct W { x: i64 }
impl Mk for W { @associated fn mk() W { ret W { x: 5 }; } fn get(self: &W) i64 { ret self.x; } }
fn f[T: Mk](x: T) i64 { const y = T.mk(); ret y.get(); }
fn main() void { const w = W { x: 1 }; io.println("{f(&w)}"); }
""", "`mk` names `Self` beyond its receiver", "S04"),
    "raw_pointer_type_argument_for_a_trait_bound": ("""import std.io;
trait Get { fn get(self: &Self) i64; }
struct W { x: i64, s: String }
impl Get for W { fn get(self: &W) i64 { ret self.x; } }
fn f[T: Get](x: T) i64 { ret x.get(); }
fn main() void { const w = W { x: 42, s: String.from("abc") }; const p: *W = &w; io.println("{f(p)}"); }
""", "a raw pointer implements no trait", "S04"),
    "string_index_through_a_reference_to_a_view": ("""import std.io;
fn f(r: &&str, i: isize) Rune { ret r[i]; }
fn main() void { const s: str = "hello-world"; const rs = &s; io.println("{f(&rs, -1)}"); }
""", "`[]` through a reference to a reference is not supported", "S04"),
    "exclusive_field_through_a_shared_level": ("""import std.io;
struct W { r2: &String! }
type RW = &W;
fn poke(r: &RW!) void { r.r2.push_str("a-long-string-of-more-than-32-bytes-to-force-reallocation"); }
fn go(w: &W) void { const v = w.r2.as_str(); var rw: RW = w; poke(&rw!); io.println("{v}"); }
fn main() void { var s = String.from("abc"); const w = W { r2: &s! }; go(&w); }
""", "takes an exclusive receiver", "S07"),
    "exclusive_method_through_a_chain_in_a_field": ("""import std.io;
struct W { s: String }
type RW = &W;
struct H { rr: &RW! }
fn poke(h: &H!) void { h.rr.s.push_str("a-long-string-of-more-than-32-bytes-to-force-reallocation"); }
fn main() void { const w = W { s: String.from("abc") }; const v = w.s.as_str(); var rw: RW = &w; var h = H { rr: &rw! }; poke(&h!); io.println("{v}"); }
""", "exclusive receiver requires a mutable local variable or parameter", "S07"),
    "exclusive_address_through_a_chain_in_a_field": ("""import std.io;
struct W { x: i64 }
type RW = &W;
struct H { rr: &RW! }
fn poke(h: &H!) void { const p = &h.rr.x!; *p = 3; }
fn main() void { const w = W { x: 7 }; var rw: RW = &w; var h = H { rr: &rw! }; poke(&h!); io.println("{w.x}"); }
""", "exclusive address-of cannot reach a field through a shared reference", "S07"),
    "exclusive_method_through_a_shared_reference_field": ("""import std.io;
struct W { s: String }
struct G { r: &W }
fn poke(g: &G!) void { g.r.s.push_str("a-long-string-of-more-than-32-bytes-to-force-reallocation"); }
fn main() void { const w = W { s: String.from("abc") }; const v = w.s.as_str(); var g = G { r: &w }; poke(&g!); io.println("{v}"); }
""", "exclusive receiver requires a mutable local variable or parameter", "S07"),
    "exclusive_method_through_a_shared_reference_element": ("""import std.io;
struct W { s: String }
fn poke(a: &[&W; 1]!) void { a[0].s.push_str("a-long-string-of-more-than-32-bytes-to-force-reallocation"); }
fn main() void { const w = W { s: String.from("abc") }; const v = w.s.as_str(); var a: [&W; 1] = [&w]; poke(&a!); io.println("{v}"); }
""", "exclusive receiver requires a mutable local variable or parameter", "S07"),
    "fixed_array_index_through_a_reference_to_a_reference": ("""import std.io;
fn t2(r: &&[i64; 3]) i64 { ret r[1]; }
fn main() void { const a: [i64; 3] = [10, 20, 30]; const ra = &a; io.println("{t2(&ra)}"); }
""", "`[]` through a reference to a reference is not supported", "S04"),
    "reference_type_argument_for_a_by_value_self": ("""import std.io;
trait Take { fn take(self: Self) i64; }
struct G { v: i64 }
impl Take for G { fn take(self: G) i64 { ret self.v; } }
fn f[T: Take](x: T) i64 { ret x.take(); }
fn main() void { const g = G { v: 3 }; io.println("{f(&g)}"); }
""", "`&G` does not implement `Take`, required by `T` of `f`", "S04"),
    "reference_type_argument_for_eq": ("""import std.io;
fn same[T: Eq](a: T, b: T) bool { ret a == b; }
fn main() void { const n: i64 = 4; const m: i64 = 4; io.println("{same(&n, &m)}"); }
""", "`&i64` does not implement `Eq`, required by `T` of `same`", "S04"),
    "trait_impl_for_a_reference": ("""import std.io;
struct G { v: i64 }
impl Index[usize, i64] for &G! { fn index(self: &&G!, i: usize) i64 { ret 5; } }
fn main() void { const g = G { v: 1 }; io.println("{g[0]}"); }
""", "a trait cannot be implemented for the reference `&G!`", "S14"),
    "field_move_through_a_reference_to_a_reference": ("""import std.io;
struct W { x: i64, s: String }
type RW = &W;
type RWM = &W!;
fn take(r: &RW) String { ret r.s; }
fn main() void { const w = W { x: 5, s: String.from("a") }; const rw: RW = &w; const t = take(&rw); io.println("{t} {w.s}"); }
""", "cannot move `r.s` out of a reference", "S10"),
    "field_move_through_an_exclusive_reference_to_an_exclusive_one": ("""import std.io;
struct W { x: i64, s: String }
type RW = &W;
type RWM = &W!;
fn take(r: &RWM!) String { ret r.s; }
fn main() void { var w = W { x: 5, s: String.from("a") }; var rw: RWM = &w!; const t = take(&rw!); io.println("{t}"); }
""", "cannot move `r.s` out of a reference", "S10"),
    "exclusive_method_through_a_shared_reference_behind_an_exclusive_one": ("""import std.io;
struct W { x: i64, s: String }
type RW = &W;
type RWM = &W!;
fn poke(r: &RW!) void { r.s.push_str("x"); }
fn main() void { const w = W { x: 5, s: String.from("a") }; var rw: RW = &w; poke(&rw!); io.println("{w.s}"); }
""", "exclusive receiver requires a mutable local variable or parameter", "S07"),
    "exclusive_address_through_a_shared_reference_behind_an_exclusive_one": ("""import std.io;
struct W { x: i64, s: String }
type RW = &W;
type RWM = &W!;
fn poke(r: &RW!) void { const p = &r.x!; *p = 3; }
fn main() void { const w = W { x: 5, s: String.from("a") }; var rw: RW = &w; poke(&rw!); io.println("{w.x}"); }
""", "exclusive address-of cannot reach a field through a shared reference", "S07"),
    "compound_assignment_through_a_shared_reference_behind_an_exclusive_one": ("""import std.io;
struct W { x: i64, s: String }
type RW = &W;
type RWM = &W!;
fn poke(r: &RW!) void { r.x += 1; }
fn main() void { const w = W { x: 5, s: String.from("a") }; var rw: RW = &w; poke(&rw!); io.println("{w.x}"); }
""", "cannot assign through a shared reference", "S07"),
    "field_write_through_a_shared_reference_behind_an_exclusive_one": ("""import std.io;
struct W { x: i64 }
type RW = &W;
fn poke(r: &RW!) void { r.x = 77; }
fn main() void { const w = W { x: 5 }; var rw: RW = &w; poke(&rw!); io.println("{w.x}"); }
""", "cannot assign through a shared reference", "S07"),
    "element_write_through_a_shared_reference_behind_an_exclusive_one": ("""import std.io;
type RA = &[i64; 2];
fn poke(r: &RA!) void { r[0] = 9; }
fn main() void { const a: [i64; 2] = [1, 2]; var ra: RA = &a; poke(&ra!); io.println("{a[0]}"); }
""", "cannot assign through a shared reference", "S07"),
    # Batch 3 review: a literal before a `T` element, `==` of a `T` and a
    # literal or a number of the other family, a literal out of an integer
    # `T`'s range, and a hook declared through an alias.
    "generic_integer_literal_before_a_string_element": ("""import std.io;
fn arr[T](x: T) [T; 2] { ret [1, x]; }
fn main() void { const s = String.from("abc"); const a = arr(s); io.println("{a[1]}"); }
""", "specialization `arr<String>`: an integer literal is not a `String`", "S01"),
    "generic_equality_of_a_float_type_argument_and_an_integer": ("""import std.io;
fn f[T](x: T, y: i64) bool { ret x == y; }
fn main() void { io.println("{f(1.0, 1)}"); }
""", "specialization `f<f64>`: == not valid for f64 and i64", "S06"),
    "generic_integer_literal_out_of_an_integer_type_argument": ("""import std.io;
fn f[T](c: bool, x: T) T { ret if c { 300 } else { x }; }
fn main() void { const v = f(true, 3 as u8); io.println("{v}"); }
""", "specialization `f<u8>`: integer literal 300 does not fit in `u8`", "S06"),
    "free_hook_through_an_alias_for_some_type_arguments": ("""import std.io;
struct W[T] { v: T }
type WS = W[String];
impl WS { fn free(self: WS) void { io.println("hook"); } }
fn main() void { const s = String.from("abc"); const a: WS = W { v: s }; io.println("{a.v}"); }
""", "a consuming `free(self)` destructor runs for every `W` value", "S14"),
    # C20gd: a `free` hook declared for some type arguments ran for every
    # instance of the type (`String_as_str` of a `W[i64]`'s integer).
    "free_hook_for_some_type_arguments": ("""import std.io;
struct W[T] { v: T }
impl W[String] { fn free(self: W[String]) void { io.println(self.v.as_str()); } }
fn main() void { const a = W { v: 5 }; io.println("{a.v}"); }
""", "a consuming `free(self)` destructor runs for every `W` value", "S14"),
    # C20ge: `for` took `has_next`/`next` from an impl for other type
    # arguments (`impl Cnt[[i64; 4]]` over a `Cnt[i64]` read out of bounds).
    "for_protocol_from_an_impl_for_other_type_arguments": ("""import std.io;
struct Cnt[T] { n: i64, v: T }
impl Cnt[[i64; 4]] {
    fn has_next(self: &Cnt[[i64; 4]]!) bool { ret self.n < 3; }
    fn next(self: &Cnt[[i64; 4]]!) Option[i64] { self.n = self.n + 1; ret Some(self.v[3]); }
}
fn main() void { var c: Cnt[i64] = Cnt { n: 0, v: 7 }; for x : &c! { io.println("{x}"); } }
""", "cannot iterate over type 'Cnt[i64]'", "S01"),
    # C20gm: an integer type argument beside a float operand was multiplied
    # as float bits (`y * x` of `y: f64`, `T = i64`).
    "generic_float_operand_beside_an_integer_type_argument": ("""import std.io;
fn f[T](x: T, y: f64) f64 { ret y * x; }
fn main() void { io.println("{f(3 as i64, 1.5)}"); }
""", "specialization `f<i64>`: * not valid for f64 and i64", "S01"),
    # C20gf: an integer literal beside or as a `T` that is a float (or any
    # non-integer) was integer bits in that specialization.
    "generic_integer_literal_beside_a_float_type_argument": ("""import std.io;
fn add1[T](x: T) T { ret x + 1; }
fn main() void { io.println("{add1(2.5)}"); }
""", "specialization `add1<f64>`: + not valid for f64 and i32", "S01"),
    "generic_integer_literal_as_a_float_type_argument": ("""import std.io;
fn pick[T](c: bool, x: T) T { ret if c { 7 } else { x }; }
fn main() void { io.println("{pick(true, 1.5)}"); }
""", "specialization `pick<f64>`: an integer literal is not a `f64`", "S01"),
    "generic_integer_literal_element_as_a_string_type_argument": ("""import std.io;
fn arr[T](x: T) [T; 2] { ret [x, 1]; }
fn main() void { const a = arr(String.from("s")); io.println("{a[0]}"); }
""", "specialization `arr<String>`: an integer literal is not a `String`", "S01"),
    "generic_integer_literal_assigned_as_a_float_type_argument": ("""import std.io;
fn f[T](x: T) T { var y = x; y = 5; ret y; }
fn main() void { io.println("{f(1.5)}"); }
""", "specialization `f<f64>`: an integer literal is not a `f64`", "S01"),
    # C20fc: an array of concrete values taken as an array of trait objects
    # read its elements as trait objects (out of bounds).
    "trait_object_element_after_a_concrete_element": ("""import std.io;
trait Val { fn get(self: &Self) i64; }
struct K { a: i64 }
impl Val for K { fn get(self: &K) i64 { ret self.a; } }
fn main() void { const x: dyn Val = K { a: 1 }; const d = [K { a: 2 }, x]; io.println("{d[1].a}"); }
""", "array element type mismatch: expected K, got dyn Val", "S01"),
    "concrete_array_value_as_a_dyn_array": ("""import std.io;
trait Val { fn get(self: &Self) i64; }
struct K { a: i64 }
impl Val for K { fn get(self: &K) i64 { ret self.a; } }
fn main() void { const a: [K; 1] = [K { a: 5 }]; const d: [dyn Val; 1] = a; io.println("{d[0].get()}"); }
""", "declared [dyn Val; 1], got [K; 1]", "S01"),
    # C20ey review 4: a real diverging element (`panic("x")`) keeps `&str`
    # and `&str!` elements apart (after C20fb, `if (c) { panic("x") } else
    # { &u! }` has type `&str!` and lends cleanly; see VALID).
    "exclusive_str_view_array_with_a_diverging_element_after_a_view": ("""import std.io;
fn show(s: &str) void { io.println(s); }
fn main() void {
    var s: str = "hello";
    const d: str = "d";
    const a = [&d, &s!, panic("x")];
    show(a[0]);
}
""", "a diverging element keeps the elements apart", "S01"),
    # C20ey review 5: a scrutinee constructor typed by the enclosing result
    # type writes through a shared reference (the stale context, plan C20ga,
    # still rejects the valid forms too).
    "scrutinee_constructor_typed_by_the_result_type": ("""import std.io;
fn f[T](r: &T, m: &T!) Option[&T!] { ret match Option.Some(r) { Some(v): Option.Some(v), None: Option.None }; }
fn main() void { const a: i64 = 1; var b: i64 = 2; *f(&a, &b!).unwrap() = 3; io.println("{a}"); }
""", "Option.Some payload: expected &T!, got &T", "S08"),
    "generic_qualified_constructor_makes_a_shared_reference_exclusive": ("""import std.io;
fn mk[T](b: &T) Option[&T!] { ret Option.Some(b); }
fn main() void { const k: i64 = 2; *mk(&k).unwrap() = 99; io.println("{k}"); }
""", "Option.Some payload: expected &T!, got &T", "S08"),
    # C20ey review 3: a diverging element (`panic("x")`) keeps `&str!` and
    # `&str` elements apart in either order.
    "exclusive_str_view_array_with_a_diverging_element": ("""import std.io;
fn show(s: &str) void { io.println(s); }
fn main() void {
    var s: str = "hello";
    const d: str = "d";
    const a = [&s!, &d, panic("x")];
    show(a[0]);
}
""", "a diverging element keeps the elements apart", "S01"),
    # C20fk review 3: a user `[]` through two references passed `&&W`
    # where `index` takes `&W` (garbage reads).
    "user_index_through_a_reference_to_a_reference": ("""import std.io;
fn second(a: &&Array[i64]) i64 { ret a[1]; }
fn main() void { var a: Array[i64] = Array.new(); a.push(7); a.push(8); const r = &a; io.println("{second(&r)}"); }
""", "through a reference to a reference is not supported", "S04"),
    # C20fk review 2: a narrower integer `index` parameter takes its own
    # type (an `i64` reached a `u8` parameter whose range `index` relied on).
    "user_index_operand_narrows_into_a_u8_parameter": ("""import std.io;
struct G { t: Array[i64] }
impl Index[u8, i64] for G {
    fn index(self: &G, i: u8) i64 {
        var r: i64 = 0;
        unsafe { const p = self.t.as_ptr(); const q = p + (i as usize) * 8; r = *q; }
        ret r;
    }
}
fn main() void {
    var t: Array[i64] = Array.new();
    for k : 0..256 { t.push(k as i64); }
    const g = G { t: t };
    const n: i64 = 1000000;
    io.println("{g[n]}");
}
""", "expected `u8`, found `i64`", "S01"),
    # C20fk: the operands of `g[x]` for a user `Index` are `index`'s
    # arguments (unchecked, an integer became a callback, a callback an
    # integer, an integer a `String`, and extra operands were dropped).
    "user_index_operand_converts_an_integer_to_a_callback": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn cb(x: i64) i64 { ret x + 1; }
fn call(c: CB) i64 { var r: i64 = 0; if c == 0 { ret -1; } unsafe { r = c(4); } ret r; }
struct G { v: i64 }
impl Index[CB, i64] for G { fn index(self: &G, i: CB) i64 { ret call(i); } }
fn main() void { const g = G { v: 1 }; io.println("{g[99]}"); }
""", "index 1: expected C fn(i64) i64, got i32", "S08"),
    "user_index_operand_reads_a_callback_as_an_integer": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn cb(x: i64) i64 { ret x + 1; }
fn call(c: CB) i64 { var r: i64 = 0; if c == 0 { ret -1; } unsafe { r = c(4); } ret r; }
struct G { v: i64 }
impl Index[u64, u64] for G { fn index(self: &G, i: u64) u64 { ret i; } }
fn main() void { const g = G { v: 1 }; const z: CB = cb; io.println("{g[z] != 0}"); }
""", "index 1: expected u64, got CB", "S08"),
    "user_index_operand_reads_an_integer_as_a_string": ("""import std.io;
struct G { v: i64 }
impl Index[String, i64] for G { fn index(self: &G, i: String) i64 { ret i.bytes_len() as i64; } }
fn main() void { const g = G { v: 1 }; const n: u64 = 99; io.println("{g[n]}"); }
""", "index 1: expected String, got u64", "S08"),
    # C20fk review 1: a concrete type named like the receiver's type
    # parameter (`struct T`, `W[T]`) is still checked.
    "user_index_operand_of_a_type_named_like_a_parameter": ("""import std.io;
struct T { s: String }
struct W[T] { v: i64 }
impl Index[T, i64] for W[T] { fn index(self: &W[T], i: T) i64 { ret 9; } }
fn main() void { const w: W[T] = W { v: 1 }; const n: u64 = 99; const a = w[n]; io.println("{a}"); }
""", "index 1: expected T, got u64", "S08"),
    "user_index_takes_its_index_count": ("""import std.io;
struct G { v: i64 }
impl Index[i64, i64] for G { fn index(self: &G, i: i64) i64 { ret i + self.v; } }
fn main() void { const g = G { v: 1 }; io.println("{g[1, 2]}"); }
""", "takes 1 index(es), got 2", "S08"),
    # C20fl review 3: the arity error is the call's error (an S08 replaced
    # it), and explicit static type arguments win over the declared type
    # (it overrode them silently).
    "static_call_arity_before_unbound_type_parameter": ("""import std.io;
struct S { n: i64, }
impl S { fn show[T: Display](o: Option[T]) usize { ret 1; } }
fn main() void { const a = S.show(None, 5); io.println("{a}"); }
""", "expected 1 argument(s), got 2", "S10"),
    "explicit_static_type_argument_against_declared_type": ("""import std.io;
struct W[T] { v: T, }
impl W[T] {
    fn mk(v: T) W[T] { ret W { v: v }; }
    fn sz(self: &W[T]) usize { ret size_of[T](); }
}
fn main() void {
    const h: W[i64] = W.mk[[i64; 2]]([7, 8]);
    io.println("{h.sz()}");
}
""", "declared W[i64], got W[[i64; 2]]", "S01"),
    # C20fl review 2: a static call leaving a type parameter unbound ran the
    # unspecialized function (`S.show(None)` called `main` recursively).
    "static_call_with_an_unbound_type_parameter": ("""import std.io;
struct S { v: i64, }
impl S { fn show[T: Display](o: Option[T]) void { io.println("in"); } }
fn main() void { S.show(None); }
""", "cannot infer type argument `T` of `S.show`", "S08"),
    "untyped_generic_constructor_result": ("""import std.io;
import std.collections.HashMap;
fn main() void { const m = HashMap.new(); io.println("{m.len()}"); }
""", "cannot infer type argument", "S08"),
    # C20fl: a generic call that leaves a type parameter unbound ran the
    # unspecialized function (`[T; N]` bound `T` to the whole array, and a
    # body whose own `T` shared the name hid the failure: invalid read).
    "uninferred_type_argument_runs_the_template": ("""import std.io;
fn sz[T]() usize { ret size_of[T](); }
fn main() void { io.println("{sz()}"); }
""", "cannot infer type argument `T` of `sz`", "S08"),
    # C20fe: a generic instance converted to `dyn Trait` through an impl
    # for other type arguments, whose vtable then read a `String` handle as
    # an `i64` (or called a C pointer as a closure).
    "dyn_conversion_through_an_impl_for_other_type_arguments": ("""import std.io;
trait Run { fn run(self: &Self) i64; }
struct W[T] { v: T }
impl Run for W[i64] { fn run(self: &W[i64]) i64 { ret self.v; } }
fn main() void { const w: W[String] = W { v: String.from("x") }; const d: dyn Run = w; io.println("{d.run()}"); }
""", "declared dyn Run, got W[String]", "S01"),
    # C20fe review 2: the impl's declared target decides, also for a trait of
    # associated functions only and for a generic trait bound.
    "associated_trait_bound_through_an_impl_for_other_type_arguments": ("""import std.io;
trait Make { @associated fn make(n: i64) Self; }
struct W[T] { v: T }
impl Make for W[i64] { fn make(n: i64) W[i64] { ret W { v: n }; } }
fn build[T: Make](n: i64) T { ret T.make(n); }
fn main() void { const p: W[String] = build[W[String]](123456); io.println(p.v.as_str()); }
""", "its `W` impl of `Make` targets other type arguments: `W[i64]`", "S04"),
    "generic_trait_bound_through_an_impl_for_other_type_arguments": ("""import std.io;
trait Conv[T] { fn conv(self: &Self) T; }
struct P[A, B] { a: A, b: B }
impl Conv[i64] for P[A, fn(i64) i64] { fn conv(self: &P[A, fn(i64) i64]) i64 { ret (self.b)(1); } }
fn go[C: Conv[i64]](c: &C) i64 { ret c.conv(); }
fn main() void { const q: P[i64, i64] = P { a: 1, b: 6 }; io.println("{go(&q)}"); }
""", "does not implement `Conv[i64]`", "S04"),
    "bound_satisfied_through_an_impl_for_other_type_arguments": ("""import std.io;
trait Run { fn run(self: &Self) i64; }
struct P[A, B] { a: A, b: B }
impl Run for P[A, fn(i64) i64] { fn run(self: &P[A, fn(i64) i64]) i64 { ret (self.b)(1); } }
fn g[T: Run](x: T) dyn Run { ret x; }
fn main() void { const q: P[i64, i64] = P { a: 1, b: 6 }; const d: dyn Run = g(q); io.println("{d.run()}"); }
""", "does not implement `Run` (its `P` impl of `Run` targets other type arguments: `P[A, fn(i64) i64]`)", "S04"),
    "borrowed_dyn_argument_through_an_impl_for_other_type_arguments": ("""import std.io;
trait Run { fn run(self: &Self) i64; }
struct W[T] { v: T }
impl Run for W[String] { fn run(self: &W[String]) i64 { ret self.v.bytes_len() as i64; } }
fn go(d: &dyn Run) i64 { ret d.run(); }
fn main() void { const w: W[i64] = W { v: 5 }; io.println("{go(&w)}"); }
""", "expected &dyn Run, got &W[i64]", "S08"),
    # C20fe review 3: an impl's binders follow its declaration, never the
    # scope of the conversion: a qualified argument (`stream.ByteSink`) and
    # a concrete argument shadowed by a local or a parameter stay concrete,
    # so the impl does not cover `V[i64]` / `W[i64]` (it read an `i64` as a
    # `ByteSink` or `String`).
    "qualified_impl_target_argument_is_not_a_binder": ("""import std.io;
import std.stream;
trait Go { fn go(self: &Self) i64; }
struct V[T] { v: T }
impl Go for V[stream.ByteSink] { fn go(self: &V[stream.ByteSink]) i64 { ret self.v.contents().len() as i64; } }
fn main() void { const w: V[i64] = V { v: 123456 }; const d: dyn Go = w; io.println("{d.go()}"); }
""", "declared dyn Go, got V[i64] (its `V` impl of `Go` targets other type arguments: `V[stream.ByteSink]`)", "S01"),
    "local_named_like_an_impl_target_argument": ("""import std.io;
trait Run { fn run(self: &Self) i64; }
struct W[T] { v: T }
struct K { s: String }
impl Run for W[K] { fn run(self: &W[K]) i64 { ret self.v.s.bytes_len() as i64; } }
fn main() void { const K: i64 = 1; const w: W[i64] = W { v: 123456 }; const d: dyn Run = w; io.println("{d.run()} {K}"); }
""", "declared dyn Run, got W[i64]", "S01"),
    "parameter_named_like_an_impl_target_argument": ("""import std.io;
trait Run { fn run(self: &Self) i64; }
struct W[T] { v: T }
struct cell { s: String }
impl Run for W[cell] { fn run(self: &W[cell]) i64 { ret self.v.s.bytes_len() as i64; } }
fn conv(cell: W[i64]) dyn Run { ret cell; }
fn main() void { const d: dyn Run = conv(W { v: 123456 }); io.println("{d.run()}"); }
""", "return type mismatch: expected dyn Run, got W[i64]", "S01"),
    # C20fe review 3: a bound argument `&P[i64, i64]` finds the impl by the
    # referenced type, so that type's arguments are checked too.
    "reference_bound_argument_through_an_impl_for_other_type_arguments": ("""import std.io;
trait Run { fn run(self: &Self) i64; }
struct P[A, B] { a: A, b: B }
impl Run for P[A, String] { fn run(self: &P[A, String]) i64 { ret self.b.bytes_len() as i64; } }
fn f[T: Run](x: &T) i64 { ret x.run(); }
fn main() void { const p: P[i64, i64] = P { a: 1, b: 123456 }; io.println("{f(&p)}"); }
""", "`P[i64, i64]` does not implement `Run` (its `P` impl of `Run` targets other type arguments: `P[A, String]`)", "S04"),
    "reference_generic_trait_bound_argument_through_an_impl_for_other_type_arguments": ("""import std.io;
trait Conv[T] { fn conv(self: &Self) T; }
struct P[A, B] { a: A, b: B }
impl Conv[i64] for P[A, String] { fn conv(self: &P[A, String]) i64 { ret self.b.bytes_len() as i64; } }
fn go[C: Conv[i64]](c: &C) i64 { ret c.conv(); }
fn main() void { const p: P[i64, i64] = P { a: 1, b: 123456 }; io.println("{go(&p)}"); }
""", "does not implement `Conv[i64]`", "S04"),
    # C20fe review 3: a rejected conversion to `dyn Trait` names the impl's
    # targets, as the bound check does.
    "dyn_conversion_through_a_bare_impl_of_a_generic_type": ("""import std.io;
trait Run { fn run(self: &Self) i64; }
struct W[T] { v: T }
impl Run for W { fn run(self: &W) i64 { ret 1; } }
fn main() void { const w: W[i64] = W { v: 5 }; const d: dyn Run = w; io.println("{d.run()}"); }
""", "declared dyn Run, got W[i64] (its `W` impl of `Run` names no type arguments; write `impl Run for W[..]`)", "S01"),
    "dyn_conversion_of_a_defaulted_literal_names_the_impl_target": ("""import std.io;
trait Run { fn run(self: &Self) i64; }
struct W[T] { v: T }
impl Run for W[i64] { fn run(self: &W[i64]) i64 { ret self.v; } }
fn main() void { const d: dyn Run = W { v: -1 }; io.println("{d.run()}"); }
""", "declared dyn Run, got W[i32] (its `W` impl of `Run` targets other type arguments: `W[i64]`)", "S01"),
    # C20fq: an integer value passed as a float through a numeric array
    # element or a float `match` arm (its bits were read as an `f64`).
    "integer_value_as_a_float_array_element": ("""import std.io;
fn main() void { const n: i64 = 1; const a: [f64; 1] = [n]; io.println("{a[0]}"); }
""", "expected `f64`, found `i64`", "S01"),
    "integer_value_as_a_float_match_arm": ("""import std.io;
fn g(c: bool, n: i64) f64 { ret if c { 2.5 } else { n }; }
fn main() void { io.println("{g(false, 3)}"); }
""", "match arm type mismatch: expected f64, got i64", "S01"),
    # C20fq review 2: non-literal integer arrays and closure bodies returning
    # non-literal integers do not convert to floats or float arrays.
    "integer_array_value_assigned_to_float_array": ("""import std.io;
fn main() void { const b: [i32; 2] = [1, 2]; const a: [f64; 2] = b; io.println("{a[0]} {a[1]}"); }
""", "declared [f64; 2], got [i32; 2]", "S01"),
    "nested_integer_array_value_in_float_array": ("""import std.io;
fn main() void { const b: [i32; 2] = [1, 2]; const a: [[f64; 2]; 2] = [b, [3, 4]]; io.println("{a[0][0]} {a[1][1]}"); }
""", "declared [[f64; 2]; 2], got [[i32; 2]; 2]", "S01"),
    "closure_returning_integer_value_for_float": ("""import std.io;
fn main() void { const n: i64 = 2; const f: fn() f64 = || n; io.println("{f()}"); }
""", "closure return type mismatch: expected f64, got i64", "S01"),
    # C20fb: a diverging first arm or element gives no type (`!` converted to
    # any type, letting a `fn(&String!)` pass for `fn(&String)` or an integer
    # for a `String`).
    "diverging_first_match_arm_hides_fn_type": ("""import std.io;
fn clear(s: &String!) usize { s.clear(); ret 0; }
fn lend(h: fn(&String) usize) usize { const s = String.from("abc"); ret h(&s); }
fn main() void { const c: i64 = 1; const h = match c { 0: panic("no"), _: clear }; io.println("{lend(h)}"); }
""", "expected fn(&String) usize, got fn(&String!) usize", "S08"),
    "diverging_first_if_branch_hides_int_type": ("""import std.io;
fn main() void { const c: i64 = 1; const b = if c == 0 { panic("no") } else { 12345 }; const s: String = b; io.println("{s}"); }
""", "declared String, got i32", "S01"),
    "diverging_first_array_element_hides_element_type": ("""import std.io;
fn main() void { const a = [panic("no"), 6]; const s: String = a[1]; io.println("{s}"); }
""", "declared String, got i32", "S01"),
    # C20ew: named arguments of type-qualified calls (`W.clr(b=1, a=&s)`) were
    # neither validated nor type-checked (writing through a shared `&String`).
    "associated_named_arg_passes_shared_string_to_exclusive": ("""import std.io;
struct W { n: i64 }
impl W { fn clr(a: &String!, b: i64) usize { a.clear(); ret b as usize; } }
fn main() void { const s = String.from("abc"); const r = W.clr(b=1, a=&s); io.println("{r} {s}"); }
""", "named argument `a`: expected &String!, got &String", "S08"),
    "associated_named_arg_mutates_const_int": ("""import std.io;
struct W { n: i64 }
impl W { fn add(a: &i64!, b: i64) i64 { *a = *a + b; ret 0; } }
fn main() void { const k: i64 = 5; W.add(b=2, a=&k); io.println("{k}"); }
""", "named argument `a`: expected &i64!, got &i64", "S08"),
    "associated_named_arg_unknown_name": ("""import std.io;
struct W { n: i64 }
impl W { fn add(a: i64, b: i64) i64 { ret a + b; } }
fn main() void { io.println("{W.add(c=1, a=2)}"); }
""", "unknown parameter name `c`", "S09"),
    # C20er: a bare `match` binding through a reference copied out a non-Copy
    # referent (`match &v { p: p }`, `match s { p: take(p) }`, double-free).
    "bare_match_binding_copies_struct_behind_reference": ("""import std.io;
struct S { s: String }
fn main() void { const v = S { s: String.from("abc") }; const p = match &v { p: p }; io.println("{p.s}"); }
""", "can be bound by value only when it is `Copy`", "S10"),
    "bare_match_binding_copies_string_behind_mut_reference": ("""import std.io;
fn take(s: String) usize { ret s.len(); }
fn go(s: &String!) usize { ret match s { p: take(p) }; }
fn main() void { var s = String.from("abc"); io.println("{go(&s!)} {s}"); }
""", "can be bound by value only when it is `Copy`", "S10"),
    "bare_match_binding_copies_through_reference_alias": ("""import std.io;
struct S { s: String }
type RS = &S;
fn main() void { const v = S { s: String.from("abc") }; const r: RS = &v; const p = match r { p: p }; io.println("{p.s}"); }
""", "can be bound by value only when it is `Copy`", "S10"),
    "exclusive_reference_loaded_out_of_shared_via_match": ("""import std.io;
fn clr(b: &String!) void { *b = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
fn via(rr: &&String!) void { match rr { p: clr(p) }; }
fn main() void { var s = String.from("hello world, this is long enough to heap"); const r = &s!; const v = r.as_str(); via(&r); io.println("{v}"); }
""", "can be bound by value only when it is `Copy`", "S10"),
    # C20fq review 1: the numeric array literal check skipped the lengths,
    # so the declared layout read slots the literal never wrote.
    "short_numeric_array_literal_declared": ("""import std.io;
fn main() void { const a: [i64; 4] = [1, 2]; io.println("{a[3]}"); }
""", "declared [i64; 4], got [i32; 2]", "S01"),
    "short_numeric_array_literal_argument": ("""import std.io;
fn f(a: [i64; 3]) i64 { ret a[2]; }
fn main() void { io.println("{f([1])}"); }
""", "arg 1: expected [i64; 3], got [i32; 1]", "S08"),
    "short_float_array_literal_returned": ("""import std.io;
fn mk() [f64; 4] { ret [1, 2]; }
fn main() void { io.println("{mk()[3]}"); }
""", "return type mismatch", "S01"),
    "short_numeric_array_literal_field": ("""import std.io;
struct S { v: [i64; 3] }
fn main() void { const s = S { v: [1] }; io.println("{s.v[2]}"); }
""", "field 'v': expected [i64; 3], got [i32; 1]", "S08"),
    "short_numeric_array_literal_pushed": ("""import std.io;
fn main() void { var b: Array[[i64; 3]] = Array.new(); b.push([1]); io.println("{b[0][2]}"); }
""", "arg 1: expected [i64; 3], got [i32; 1]", "S08"),
    "short_nested_numeric_array_literal": ("""import std.io;
fn main() void { const a: [[i64; 3]; 1] = [[1]]; io.println("{a[0][2]}"); }
""", "declared [[i64; 3]; 1], got [[i32; 1]; 1]", "S01"),
    "short_bool_array_literal": ("""import std.io;
fn main() void { const a: [bool; 3] = [true]; io.println("{a[2]}"); }
""", "declared [bool; 3], got [bool; 1]", "S01"),
    "long_numeric_array_literal": ("""import std.io;
fn main() void { const a: [i64; 1] = [1, 2, 3, 4]; io.println("{a[0]}"); }
""", "declared [i64; 1], got [i32; 4]", "S01"),
    # C20fq review 1: an integer value beside a float operand (also behind
    # a reference, in `==` and in a compound assignment) or as an element of
    # an untyped float array literal had its bits read as a float.
    "integer_value_as_a_float_operand": ("""import std.io;
fn f(x: f64, n: i64) f64 { ret x + n; }
fn main() void { io.println("{f(0.5, 2)}"); }
""", "type mismatch in binary op: f64 vs i64; an integer value is not a float", "S01"),
    "integer_value_compared_with_a_float": ("""import std.io;
fn t(x: f64, n: i64) bool { ret x == n; }
fn main() void { io.println("{t(2.0, 2)}"); }
""", "type mismatch in binary op: f64 vs i64", "S01"),
    "integer_value_beside_a_float_reference": ("""import std.io;
fn t(r: &f64, n: i64) f64 { ret r + n; }
fn main() void { const x: f64 = 1.5; io.println("{t(&x, 1)}"); }
""", "type mismatch in binary op: &f64 vs i64", "S01"),
    "integer_value_added_to_a_float": ("""import std.io;
fn g(x: f64, n: i64) f64 { var y: f64 = x; y += n; ret y; }
fn main() void { const k: i32 = 2; var z: f64 = 0.5; z *= k; io.println("{g(0.5, 2)} {z}"); }
""", "expected `f64`, found `i64`; an integer value is not a float", "S01"),
    "integer_value_in_an_untyped_float_array": ("""import std.io;
fn g(x: f64, n: i64) f64 { const b = [x, n]; ret b[1]; }
fn main() void { io.println("{g(0.5, 2)}"); }
""", "array element type mismatch: expected f64, got i64", "S01"),
    # Round-2 review of plan C20dj: widening a live field loan to another
    # field kept only the new holders, ending the first view's loan.
    "widened_field_loan_keeps_element_view": (f"""import std.io;
fn main() i32 {{ var arr = [String.from({LONG}), String.from("d")]; const v = arr[0].as_str(); arr[1].len(); arr[0] = String.from("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"); const z = String.from("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"); io.println(v); ret 0; }}
""", "S10"),
    "widened_field_loan_keeps_reference_root_view": (f"""import std.io;
struct B {{ a: Array[String], c: Array[String] }}
fn bad(b: &B!) void {{ const r = b.a.get_ref(0); b.c.push(String.from("x")); b.a = Array.new(); const z = String.from("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"); io.println(r.as_str()); }}
fn main() i32 {{ var b = B {{ a: Array.new(), c: Array.new() }}; b.a.push(String.from({LONG})); bad(&b!); ret 0; }}
""", "S10"),
    # Review of plan C20dj: a referent with a view-holding field may store a
    # view of its own storage there, so its fields are not disjoint loans.
    "reference_root_self_store_reborrowed_field": (f"""import std.io;
struct Pair {{ s: String, names: Array[str] }}
fn bad(p: &Pair!) void {{
    const v = p.s.as_str();
    const n = &p.names!;
    n.push(v);
}}
fn main() i32 {{ var p = Pair {{ s: String.from({LONG}), names: Array.new() }}; bad(&p!);
    p.s = String.from("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB");
    const z = String.from("ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ");
    io.println(p.names.get(0)); io.println(z.as_str()); ret 0; }}
""", "S10"),
    "reference_root_self_store_method": (f"""import std.io;
struct Pair {{ s: String, names: Array[str] }}
impl Pair {{ fn bad(self: &Pair!) void {{ self.names.push(self.s.as_str()); }} }}
fn main() i32 {{ var p = Pair {{ s: String.from({LONG}), names: Array.new() }}; p.bad();
    p.s = String.from("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB");
    const z = String.from("ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ");
    io.println(p.names.get(0)); io.println(z.as_str()); ret 0; }}
""", "S10"),
    # Plan C20dj: a field holding views keeps the reference root whole; a
    # write through a reference field writes what such views may name.
    "reference_root_view_field_then_write_through_reference_field": (f"""import std.io;
struct Pair {{ s: &String!, names: Array[str], n: i32 }}
fn bad(p: &Pair!) void {{
    const r = &p.names;
    p.s.push_str({LONG});
    io.println(r.get(0));
}}
fn main() i32 {{
    var s = String.from("abc");
    var p = Pair {{ s: &s!, names: Array.new(), n: 0 }};
    bad(&p!);
    ret 0;
}}
""", "cannot mutate through `p`"),
    "reference_root_owned_field_view_then_same_field_write": (f"""import std.io;
struct Buf {{ data: String, n: usize }}
fn bad(b: &Buf!) void {{
    const v = b.data.as_str();
    b.data.push_str({LONG});
    io.println(v);
}}
fn main() void {{ var b = Buf {{ data: String.from("abc"), n: 0 }}; bad(&b!); }}
""", "shared-borrowed"),
    # Plan C20dp: an `index` implementation may return its index argument.
    "bound_index_returns_index_argument": (f"""import std.io;
struct Echo {{ n: i32, }}
impl Index[str, str] for Echo {{ fn index(self: &Echo, i: str) str {{ ret i; }} }}
fn at[C: Index[str, str]](c: &C, i: str) str {{ ret c[i]; }}
fn at_echo(c: &Echo, i: str) str {{ ret c[i]; }}
fn main() void {{
    const e = Echo {{ n: 0 }};
    var s = String.from({LONG});
    const y = at[Echo](&e, s.as_str());
    const z = at_echo(&e, s.as_str());
    s = String.from("z");
    io.println(y);
    io.println(z);
}}
""", "cannot mutate `s` while it is shared-borrowed"),
    # Plan C20dq: a generic parameter named like a struct is not that struct.
    "generic_parameter_shadows_struct_name": (f"""import std.io;
struct T {{ n: i32, }}
fn first[T](a: T, b: T) T {{ ret a; }}
fn main() void {{
    var s = String.from({LONG});
    const y = first[str](s.as_str(), "b");
    s = String.from("z");
    io.println(y);
}}
""", "cannot mutate `s` while it is shared-borrowed"),
    # Regression of f9c2c83: a dead holder still borrowed by a live
    # reference keeps naming what it holds.
    "borrowed_dead_holder_keeps_view_origins": (f"""import std.io;
@derive(Copy) struct W {{ s: str }}
fn main() i32 {{
    var t = String.from("abc");
    const u = String.from("de");
    var w = W {{ s: t.as_str() }};
    const r = &w;
    const c = *r;
    t.push_str({LONG});
    w = W {{ s: u.as_str() }};
    io.println(c.s);
    ret 0;
}}
""", "cannot mutate `t` while it is shared-borrowed"),
    # Plan C20cg: a concrete specialization whose bound call returns a view
    # of the receiver keeps the exclusive argument borrowed.
    "specialization_result_borrows_receiver": (f"""import std.io;
trait Pick[T] {{ fn pick(self: &Self, a: T, b: T) T; fn bump(self: &Self!) void; }}
struct Keeper {{ text: String, }}
impl Pick[str] for Keeper {{
    fn pick(self: &Keeper, a: str, b: str) str {{ ret self.text.as_str(); }}
    fn bump(self: &Keeper!) void {{ self.text.push_str({LONG}); }}
}}
fn choose[T, P: Pick[T]](p: &P!, a: T, b: T) T {{ const x: T = p.pick(a, b); ret x; }}
fn main() void {{
    var c = Keeper {{ text: String.from("abc") }};
    const r = choose[str, Keeper](&c!, "x", "y");
    c.bump();
    io.println(r);
}}
""", "cannot use `c` while it is exclusively borrowed"),
    # Plans C20di/C20dm/C20dn: soundness guards on liveness and branch/arm
    # release.
    "match_guard_fallthrough_mutates_scrutinee_owner": (f"""import std.io;
fn first(a: &Array[String]) Option[&String] {{ if a.len() == 0 {{ ret None; }} ret Some(a.get_ref(0)); }}
fn grow_false(a: &Array[String]!) bool {{ a.push(String.from({LONG})); ret false; }}
fn main() i32 {{
    var a: Array[String] = Array.new();
    a.push(String.from({LONG}));
    const n = match first(&a) {{
        Some(_) if grow_false(&a!): 0,
        Some(r): r.len(),
        None: 0,
    }};
    io.println("{{n}}");
    ret 0;
}}
""", "cannot exclusively borrow `a`"),
    "match_subexpr_sibling_operand_keeps_holder_live": (f"""import std.io;
fn first(a: &Array[String]) Option[&String] {{ if a.len() == 0 {{ ret None; }} ret Some(a.get_ref(0)); }}
fn push_zero(a: &Array[String]!) i32 {{ a.push(String.from({LONG})); ret 0; }}
fn two(x: Option[&String], n: i32) void {{ match x {{ Some(r): io.println("{{r}} {{n}}"), None: io.println("none") }}; }}
fn main() i32 {{
    var a: Array[String] = Array.new();
    a.push(String.from({LONG}));
    const f = first(&a);
    two(f, match f {{ Some(_): push_zero(&a!), None: 0 }});
    ret 0;
}}
""", "cannot exclusively borrow `a`"),
    # Review of C20di/C20dm/C20dn: nested `break`/`continue` inside `if`
    # skips a later overwrite `v = ""`, so `v` remains live; a match guard
    # stashing a dead view into `keep` keeps its owner borrowed in the arm.
    "nested_break_skips_overwrite_keeps_view_live": (f"""import std.io;
fn main() i32 {{
    var s = String.from({LONG});
    var v: str = "";
    for i: 0..2 {{
        v = s.as_str();
        s.push_str({LONG});
        if i == 0 {{ break; }}
        v = "";
    }}
    io.println("{{v}}");
    ret 0;
}}
""", "cannot mutate `s`"),
    "nested_continue_skips_overwrite_keeps_view_live": (f"""import std.io;
fn main() i32 {{
    var s = String.from({LONG});
    var v: str = "";
    for i: 0..2 {{
        if i == 1 {{ io.println("{{v}}"); }}
        v = s.as_str();
        s.push_str({LONG});
        if i == 0 {{ continue; }}
        v = "";
    }}
    ret 0;
}}
""", "cannot mutate `s`"),
    "match_guard_stashes_view_into_keep_rejects_arm_mutation": (f"""import std.io;
fn save_true(dst: &str!, src: str) bool {{ *dst = src; ret true; }}
fn main() i32 {{
    var s = String.from({LONG});
    const v = s.as_str();
    const f: Option[i64] = None;
    var keep: str = "";
    match f {{
        None if save_true(&keep!, v): s.push_str({LONG}),
        None: io.println("none"),
        Some(_): io.println("some"),
    }};
    io.println("{{keep}}");
    ret 0;
}}
""", "cannot mutate `s`"),
    "match_none_keeps_preexisting_outer_loan": (f"""import std.io;
fn first(a: &Array[String]) Option[&String] {{ if a.len() == 0 {{ ret None; }} ret Some(a.get_ref(0)); }}
fn main() i32 {{
    var a: Array[String] = Array.new();
    a.push(String.from({LONG}));
    const keep = a.get_ref(0);
    match first(&a) {{ Some(r): io.println("{{r}}"), None: a.push(String.from({LONG})) }};
    io.println("{{keep}}");
    ret 0;
}}
""", "cannot mutate `a`"),
    "if_cond_store_keeps_owner_borrowed_in_branch": (f"""import std.io;
fn save(keep: &Array[str]!, v: str) bool {{ keep.push(v); ret true; }}
fn main() i32 {{
    var s = String.from({LONG});
    var keep: Array[str] = Array.new();
    const v = s.as_str();
    if save(&keep!, v) {{ s.push_str({LONG}); }}
    io.println("{{keep[0]}}");
    ret 0;
}}
""", "cannot mutate `s`"),
    "shadowed_inner_assign_keeps_outer_view_live": (f"""import std.io;
fn main() i32 {{
    var s = String.from({LONG});
    const v = s.as_str();
    if (true) {{
        s.push_str({LONG});
        var v: str = "a";
        v = "b";
        io.println("{{v}}");
    }}
    io.println("{{v}}");
    ret 0;
}}
""", "cannot mutate `s`"),
    "loop_outer_view_used_in_if_cond_rejects_mutation": (f"""import std.io;
fn main() i32 {{
    var s = String.from({LONG});
    const v = s.as_str();
    for i : 0..2 {{
        if v.len() < 1000 {{ s.push_str({LONG}); }}
    }}
    ret 0;
}}
""", "cannot mutate `s`"),
    "loop_overwritten_view_read_after_loop_rejects_mutation": (f"""import std.io;
fn main() i32 {{
    var s = String.from({LONG});
    var v: str = "";
    for i : 0..2 {{
        v = s.as_str();
        s.push_str({LONG});
    }}
    io.println("{{v}}");
    ret 0;
}}
""", "cannot mutate `s`"),
    # Plan C20aa: a view pushed from `&dyn Src!` into `&Array[str]!` still
    # ties `out` to `d` when `d` dies in an inner scope.
    "dyn_copy_into_array_outlives_owner": (f"""import std.io;
trait Src {{ fn next_view(self: &Self!) str; }}
struct Holder {{ s: String }}
impl Src for Holder {{ fn next_view(self: &Holder!) str {{ ret self.s.as_str(); }} }}
fn copy_from_dyn(d: &dyn Src!, out: &Array[str]!) void {{ out.push(d.next_view()); }}
fn main() i32 {{
    var out: Array[str] = Array.new();
    if (true) {{
        const h = Holder {{ s: String.from({LONG}) }};
        var d: dyn Src = h;
        copy_from_dyn(&d!, &out!);
    }}
    io.println("{{out[0]}}");
    ret 0;
}}
""", "refers to an unavailable owner `d`"),
    # Plan C20dk: an `Array[str]` element copied by `get` still views its
    # owner.
    "array_get_copy_outlives_owner": (f"""import std.io;
fn main() i32 {{
    var a: Array[str] = Array.new();
    var t: str = "";
    if (true) {{ const src = String.from({LONG}); a.push(src.as_str()); t = a.get(0); }}
    io.println("{{t}}");
    ret 0;
}}
""", "would outlive its owner `src`"),
    "array_get_copy_then_owner_grows": (f"""import std.io;
fn main() i32 {{
    var src = String.from({LONG});
    var a: Array[str] = Array.new();
    a.push(src.as_str());
    const t = a.get(0);
    src.push_str({LONG});
    io.println("{{t}}");
    ret 0;
}}
""", "cannot mutate `src`"),
    "array_get_via_ref_outlives_owner": (f"""import std.io;
fn main() i32 {{
    var a: Array[str] = Array.new();
    var t: str = "";
    if (true) {{ const src = String.from({LONG}); a.push(src.as_str()); const r = &a; t = r.get(0); }}
    io.println("{{t}}");
    ret 0;
}}
""", "would outlive its owner `src`"),
    "array_get_via_ref_then_owner_grows": (f"""import std.io;
fn main() i32 {{
    var src = String.from({LONG});
    var a: Array[str] = Array.new();
    a.push(src.as_str());
    const r = &a;
    const t = r.get(0);
    src.push_str({LONG});
    io.println("{{t}}");
    ret 0;
}}
""", "cannot mutate `src`"),
    "array_get_struct_with_string_and_str_outlives_owner": (f"""import std.io;
struct S {{ buf: String, tag: str }}
fn main() i32 {{
    var a: Array[str] = Array.new();
    var t: str = "";
    if (true) {{
        const s = S {{ buf: String.from({LONG}), tag: "static" }};
        a.push(s.buf.as_str());
        t = a.get(0);
    }}
    io.println("{{t}}");
    ret 0;
}}
""", "would outlive its owner `s`"),
    # Review of C20dk/C20dl: a struct holding `&String!` (`Pair`) can mutate
    # the text that its sibling `Array[str]` views, so `p.names.get(0)` must
    # keep `p` borrowed.
    "mut_ref_holder_array_get_then_mutate": (f"""import std.io;
struct Pair {{ s: &String!, names: Array[str] }}
fn bad(p: &Pair!) void {{
    const t = p.names.get(0);
    p.s.push_str({LONG});
    io.println("{{t}}");
}}
fn main() i32 {{
    var s = String.from({LONG});
    var a: Array[str] = Array.new();
    a.push(s.as_str());
    var p = Pair {{ s: &s!, names: a }};
    bad(&p!);
    ret 0;
}}
""", "cannot mutate through `p`"),
    "mut_ref_holder_array_index_then_mutate": (f"""import std.io;
struct Pair {{ s: &String!, names: Array[str] }}
fn bad(p: &Pair!) void {{
    const t = p.names[0];
    p.s.push_str({LONG});
    io.println("{{t}}");
}}
fn main() i32 {{
    var s = String.from({LONG});
    var a: Array[str] = Array.new();
    a.push(s.as_str());
    var p = Pair {{ s: &s!, names: a }};
    bad(&p!);
    ret 0;
}}
""", "cannot mutate through `p`"),
    # Review of round 2: a by-value reference part (`Some(r)` of an
    # `Option[&String]`) keeps what it refers to.
    "reference_binding_outlives_owner": (f"""import std.io.println;
fn main() i32 {{
    const g = String.from("g");
    var keep: &String = &g;
    if (true) {{
        const s = String.from({LONG});
        const o: Option[&String] = Some(&s);
        keep = match o {{ Some(r): r, None: &g }};
    }}
    println(keep.as_str());
    ret 0;
}}
""", "reference `keep` refers to an unavailable owner `s`"),
    # ... and a callee's store summary records it.
    "reference_binding_store_summary": (f"""import std.io.println;
struct K {{ r: &String }}
fn put(o: Option[&String], out: &K!) void {{ match o {{ Some(r): out.r = r, None: out.r = out.r, }}; }}
fn main() i32 {{
    const g = String.from("g");
    var keep = K {{ r: &g }};
    if (true) {{ const s = String.from({LONG}); put(Some(&s), &keep!); }}
    println(keep.r.as_str());
    ret 0;
}}
""", "value `keep` refers to an unavailable owner `s`"),
    # Copied elements iterated through a reference value hold the
    # referent's views.
    "copied_element_through_reference": (f"""import std.io.println;
fn main() i32 {{
    var keep: str = "k";
    var arr: Array[Option[str]] = Array.new();
    if (true) {{
        const s = String.from({LONG});
        arr.push(Some(s.as_str()));
        const r = &arr;
        for x : r {{ keep = x.unwrap(); }}
    }}
    println(keep);
    ret 0;
}}
""", "string view binding `keep` would outlive its owner `s`"),
    # C20t through a method argument and through a field holding `&T!`.
    "view_through_exclusive_method_argument": (f"""struct G {{ n: i32 }}
impl G {{ fn grow(self: &G, r: &String!) void {{ r.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }} }}
fn main() i32 {{
    var d = String.from({LONG});
    const r = &d!;
    const v = r.as_str();
    const g = G {{ n: 1 }};
    g.grow(r);
    ret v.len() as i32;
}}
""", "cannot mutate through `r` while a string view or reference borrows owner `d`"),
    "view_through_exclusive_field": (f"""struct H {{ r: &String! }}
fn grow(r: &String!) void {{ r.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }}
fn main() i32 {{
    var d = String.from({LONG});
    var h = H {{ r: &d! }};
    const v = h.r.as_str();
    grow(h.r);
    ret v.len() as i32;
}}
""", "cannot mutate through `h` while a string view or reference borrows owner `d`"),
    # A generic implementation's summary misses stores of its `T` values:
    # a call through a generic trait bound keeps the conservative rule.
    "bounded_generic_impl_store": (f"""trait Sink[X] {{ fn put(self: &Self!, v: X) void; }}
struct Bx[T] {{ v: T }}
impl Sink[T] for Bx[T] {{ fn put(self: &Bx[T]!, v: T) void {{ self.v = v; }} }}
fn fill[S: Sink[str]](d: &S!) void {{ const s = String.from({LONG}); d.put(s.as_str()); }}
fn main() i32 {{
    var b: Bx[str] = Bx {{ v: "k" }};
    fill(&b!);
    ret b.v.len() as i32;
}}
""", "cannot store a view of `s` through `d`"),
    # C20t: `v` points into `d`'s buffer; `grow` may reallocate it.
    "view_through_exclusive_binding": (f"""fn grow(r: &String!) void {{ r.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }}
fn main() i32 {{
    var d = String.from({LONG});
    const r = &d!;
    const v = r.as_str();
    grow(r);
    ret v.len() as i32;
}}
""", "cannot mutate through `r` while a string view or reference borrows owner `d`"),
    # C20u: `self: &Self!` through `&dyn T!` writes the referent.
    "dyn_exclusive_method_writes": (f"""trait Get {{ fn get(self: &Self) str; fn set(self: &Self!) void; }}
struct Own {{ s: String }}
impl Get for Own {{
    fn get(self: &Own) str {{ ret self.s.as_str(); }}
    fn set(self: &Own!) void {{ self.s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }}
}}
fn f(d: &dyn Get!) usize {{ const v = d.get(); d.set(); ret v.len(); }}
fn main() i32 {{
    var d: dyn Get = Own {{ s: String.from({LONG}) }};
    ret f(&d!) as i32;
}}
""", "S10"),
    # C20v: an open program (imports std) does not know every implementation.
    "open_dyn_call_stores": (f"""import std.io.println;
trait Sink {{ fn put(self: &Self!, p: str) void; fn get(self: &Self) str; }}
struct Buf {{ r: str }}
impl Sink for Buf {{ fn put(self: &Buf!, p: str) void {{ self.r = p; }} fn get(self: &Buf) str {{ ret self.r; }} }}
fn main() i32 {{
    var d: dyn Sink = Buf {{ r: "" }};
    const r = &d!;
    var x = String.from({LONG});
    r.put(x.as_str());
    x = String.from("another long string that is definitely more than 32 bytes");
    println("{{}}", d.get());
    ret 0;
}}
""", "S10"),
    # C20w: a generic body stores a view of its local through `&T!`.
    "generic_trait_call_stores_local": (f"""trait Sink {{ fn put(self: &Self!, s: str) void; fn first(self: &Self) str; }}
struct Buf {{ r: str }}
impl Sink for Buf {{ fn put(self: &Buf!, s: str) void {{ self.r = s; }} fn first(self: &Buf) str {{ ret self.r; }} }}
fn fill[T: Sink](r: &T!) void {{
    const x = String.from({LONG});
    r.put(x.as_str());
}}
fn main() i32 {{
    var d = Buf {{ r: "" }};
    fill(&d!);
    ret d.first().len() as i32;
}}
""", "S10"),
    # C20x: `d.reg(&out!)` lends `d` like `P.reg(&d, &out!)`.
    "implicit_receiver_stored": (f"""struct P {{ n: String }}
impl P {{ fn reg(self: &P, out: &Array[str]!) void {{ out.push(self.n.as_str()); }} }}
fn main() i32 {{
    var out: Array[str] = Array.new();
    if true {{
        const d = P {{ n: String.from({LONG}) }};
        d.reg(&out!);
    }}
    ret out.get(0).len() as i32;
}}
""", "S10"),
    # C20y: a by-value loop element dies with its iteration.
    "loop_element_view_kept": (f"""import std.io.println;
fn main() i32 {{
    var a: Array[String] = Array.new();
    a.push(String.from({LONG}));
    var keep: str = "k";
    for x : a {{ keep = x.as_str(); }}
    println("{{keep}}");
    ret 0;
}}
""", "S10"),
    "loop_element_view_returned": ("""fn first(a: Array[String]) str {
    for x : a { ret x.as_str(); }
    ret "";
}
fn main() i32 { ret 0; }
""", "S10"),
    "loop_element_moved_while_viewed": (f"""import std.io.println;
fn take(s: String) void {{ }}
fn main() i32 {{
    var a: Array[String] = Array.new();
    a.push(String.from({LONG}));
    for x : a {{ const v = x.as_str(); take(x); println("{{v}}"); }}
    ret 0;
}}
""", "S10"),
    "variadic_loop_element_view": ("""fn first(...xs: String) str {
    for x : xs { ret x.as_str(); }
    ret "none";
}
fn main() i32 { ret 0; }
""", "S10"),
    # C20ag: a user `Index` returning its key keeps the key's owner borrowed.
    "user_index_key_view": (f"""import std.io.println;
struct M {{ n: i32 }}
impl Index[str, str] for M {{ fn index(self: &M, k: str) str {{ ret k; }} }}
fn main() i32 {{
    const m = M {{ n: 1 }};
    var v: str = "q";
    if true {{ const s = String.from({LONG}); v = m[s.as_str()]; }}
    println("{{v}}");
    ret 0;
}}
""", "S10"),
    # C20ah: a closure's reference parameter dies with the call.
    "closure_returns_parameter_slot": (f"""fn main() i32 {{
    const x = String.from({LONG});
    const f: fn(&String) &&String = |r| &r;
    const pp = f(&x);
    ret 0;
}}
""", "cannot return from a closure the address of its reference parameter `r`"),
}

VALID = {
    # Batch 4 review 2: a reference argument through further levels, by a
    # generic body that lends its own parameter, for a marker trait, by
    # value for a scalar, with `@associated` functions and a generic
    # referent; a shared `&str` is the view.
    "reference_arguments_through_levels_scalars_and_associated_functions": ("""import std.io;
import std.stream;
trait Get { fn get(self: &Self) i64; }
trait Mark { }
trait Val { fn val(self: Self) i64; }
trait Named { @associated fn name() str; fn get2(self: &Self) i64; }
trait Show { fn show(self: &Self) i64; }
trait Len2 { fn len2(self: &Self) usize; }
struct W { x: i64 }
struct Q[T] { v: T }
impl Get for W { fn get(self: &W) i64 { ret self.x; } }
impl Mark for W { }
impl Val for i64 { fn val(self: i64) i64 { ret self * 2; } }
impl Named for W { @associated fn name() str { ret "W"; } fn get2(self: &W) i64 { ret self.x; } }
impl Show for Q[T] { fn show(self: &Q[T]) i64 { ret 3; } }
impl Len2 for str { fn len2(self: &str) usize { ret self.len(); } }
fn inner[T: Get](x: T) i64 { ret x.get(); }
fn mid[U: Get](y: U) i64 { ret inner(&y); }
fn mark[T: Mark](x: T) i64 { ret 1; }
fn twice[T: Val](a: T) i64 { ret a.val(); }
fn named[T: Named](x: T) str { ret T.name(); }
fn g[X: Show](x: &X) i64 { ret x.show(); }
fn h[X: Show](x: X) i64 { ret x.show(); }
fn l2[T: Len2](x: T) usize { ret x.len2(); }
fn first_line[R: stream.Reader](r: R) usize { var src = r; var b = stream.BufReader.with_capacity(&src!, 2); ret b.read_until(10 as u8).unwrap().len(); }
fn main() void {
    const w = W { x: 4 };
    const rw = &w;
    const n: i64 = 21;
    const q = Q { v: 1 };
    const rq = &q;
    const s: str = "hello";
    var data: Array[u8] = Array.new(); data.push(97 as u8); data.push(98 as u8); data.push(99 as u8); data.push(10 as u8); data.push(100 as u8);
    var src = stream.ByteSource.new(data);
    const k = first_line(&src!);
    io.println("{mid(&w)} {inner(&rw)} {mark(&rw)} {twice(&n)} {named(&w)} {g(&rq)} {h(&rq)} {g(&q)} {l2(&s)} {k}");
}
""", "4 4 1 42 W 3 3 3 5 4\n"),
    # C20es: a reference type argument behind another reference level
    # (`x: &T!` with `T = &W!`, `c: &C` with `C = &G`, `&h.inner`) loads it;
    # std buffered streams over a borrowed stream.
    "reference_type_arguments_behind_references": ("""import std.io;
import std.stream;
trait Bumper { fn up(self: &Self!) void; }
trait Get { fn get(self: &Self) i64; }
struct W { x: i64 }
struct G { v: i64 }
impl Bumper for W { fn up(self: &W!) void { self.x += 7; } }
impl Get for G { fn get(self: &G) i64 { ret self.v; } }
impl Index[usize, i64] for G { fn index(self: &G, i: usize) i64 { ret self.v + i as i64; } }
struct H[T] { inner: T }
fn gb[T: Bumper](x: &T!) void { x.up(); }
fn at[C: Index[usize, i64]](c: &C) i64 { ret c[2]; }
fn f[T: Get](x: &T) i64 { ret x.get(); }
fn via[T: Get](h: &H[T]) i64 { const r = &h.inner; ret r.get(); }
fn main() void {
    var w = W { x: 1 };
    var r: &W! = &w!;
    gb(&r!);
    const g = G { v: 1 };
    const rg = &g;
    const h = H { inner: &g };
    var data: Array[u8] = Array.new(); data.push(104 as u8); data.push(10 as u8); data.push(105 as u8);
    var src = stream.ByteSource.new(data);
    var br = stream.BufReader.new(&src!);
    const line = br.read_until(10 as u8);
    const n = match line { Ok(a): a.len(), Err(_): 0, };
    io.println("{w.x} {at(&rg)} {at(&g)} {f(&rg)} {via(&h)} {n}");
}
""", "8 3 3 1 1 2\n"),
    # Batch 4 review: a consumed `Copy` field or assignment value stays
    # owned by its place (`match`, `as`); fields through a chain held in a
    # field are exclusive when every level is.
    "copied_places_stay_owned_and_exclusive_chains_in_fields": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
@derive(Copy)
enum E { A(V), B, }
struct Hd { e: E, v: V, s: String }
struct W { s: String, x: i64 }
type RWM = &W!;
struct H { rr: &RWM! }
fn showv(v: V) i64 { ret v.x + v.y; }
fn poke(h: &H!) void { h.rr.s.push_str("q"); const p = &h.rr.x!; *p = 3; }
fn slice_update(...items: f64) f64 { var reference = &items!; reference[0]++; reference[1] += reference[0]; ret reference[1]; }
fn main() void {
    var hd = Hd { e: E.B, v: V { x: 1, y: 1 }, s: String.from("a") };
    const n = match (hd.e = E.A(V { x: 4, y: 0 })) { E.A(v): v.x, E.B: 0, };
    const m = match hd.e { E.A(v): v.y + 1, E.B: 0, };
    const c = showv((hd.v = V { x: 5, y: 5 }) as V);
    const d = showv(hd.v as V);
    var w = W { s: String.from("abc"), x: 1 };
    var rw: RWM = &w!;
    var h = H { rr: &rw! };
    poke(&h!);
    io.println("{n} {m} {c} {d} {hd.s} {rw.s} {rw.x} {slice_update(1.0, 2.0)}");
}
""", "4 1 10 10 a abcq 3 4\n"),
    # C20eq: fields and their views through references to references.
    "fields_through_references_to_references": ("""import std.io;
struct W { x: i64, s: String, a: [i64; 2], o: Option[String] }
type RW = &W;
type RWM = &W!;
fn get(r: &RW) i64 { ret r.x + r.a[1]; }
fn name(r: &RW) &str { ret r.s.as_str(); }
fn poke(r: &RWM!) void { r.s.push_str("x"); r.x += 1; r.x++; r.a[0] = 9; r.o = None; }
fn via(w: &W) &str { const rw: RW = w; ret name(&rw); }
fn main() void {
    const w = W { x: 5, s: String.from("abc"), a: [1, 2], o: Some(String.from("q")) };
    const rw: RW = &w;
    const rr = &rw;
    const v = rr.s.as_str();
    var m = W { x: 1, s: String.from("m"), a: [0, 0], o: Some(String.from("p")) };
    var rm: RWM = &m!;
    poke(&rm!);
    io.println("{get(&rw)} {v} {rr.x} {rr.a[0]} {name(&rw)} {via(&w)} {rm.s} {rm.x} {rm.a[0]} {rm.o.is_none()}");
}
""", "7 abc 5 1 abc abc mx 3 9 true\n"),
    # Batch 4: a consumed `Copy` aggregate assignment value is a copy
    # (C20et), fields through a reference to a reference load every level
    # (C20eq), and `Display` takes a reference type argument (C20es).
    "assignment_values_reference_chains_and_display_references": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
struct W { x: i64, s: String }
type RW = &W;
type RWM = &W!;
fn showv(v: V) i64 { ret v.x + v.y; }
fn setr(o: &V!) V { ret (*o = V { x: 9, y: 1 }); }
fn take(o: Option[i64]) i64 { ret o.unwrap(); }
fn get(r: &RW) i64 { ret r.x; }
fn poke(r: &RWM!) void { r.x = 77; }
fn show[T: Display](x: T) void { io.println("{x}"); }
fn main() void {
    var o = V { x: 1, y: 2 };
    const n = showv((o = V { x: 9, y: 1 }));
    const r = setr(&o!);
    var op: Option[i64] = Some(1);
    const t = take((op = Some(5)));
    var a: [V; 2] = [V { x: 1, y: 1 }, V { x: 2, y: 2 }];
    const e = showv((a[0] = V { x: 7, y: 7 }));
    const y = (o = V { x: 3, y: 3 });
    const w = W { x: 5, s: String.from("a") };
    const rw: RW = &w;
    var w2 = W { x: 1, s: String.from("b") };
    var rm: RWM = &w2!;
    poke(&rm!);
    const k: i64 = 4;
    show(&k);
    io.println("{n} {r.x} {t} {op.unwrap()} {e} {a[0].x} {y.x} {o.x} {get(&rw)} {rm.x}");
}
""", "4\n10 9 5 5 14 7 3 3 5 77\n"),
    # Batch 3 review: a method of a partly concrete impl checks its own
    # binder (`V` of `impl P[f64, V]`), `0` is a null pointer or callback
    # `T`, and a partly concrete iterator types its item by its binder.
    "partly_concrete_impls_null_type_arguments_and_iterator_items": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
struct P[K: Copy, V: Copy] { k: K, v: V }
impl P[f64, V] {
    fn m(self: &P[f64, V]) V { ret if true { 1 } else { self.v }; }
    fn d(self: &P[f64, V]) V { ret self.v * 2; }
    fn c(self: &P[f64, V]) V { var x = self.v; x += 1; ret x; }
}
struct It[A: Copy, B: Copy] { n: i64, a: A, b: B }
impl It[i64, B] {
    fn has_next(self: &It[i64, B]!) bool { ret self.n < 2; }
    fn next(self: &It[i64, B]!) Option[B] { self.n = self.n + 1; ret Some(self.b); }
}
fn or_null[T](o: Option[T]) T { ret match o { Some(p): p, None: 0 }; }
fn isnull[T](x: T) bool { ret x == 0; }
fn arr[T](x: T) [T; 2] { ret [1, x]; }
fn main() void {
    const p = P { k: 1.5, v: 3 as i64 };
    var c: It[i64, f64] = It { n: 0, a: 5, b: 2.5 };
    var t = 0.0;
    for x : &c! { t += x; }
    var v: i64 = 5;
    const q: *i64 = &v;
    const none: Option[*i64] = None;
    const nocb: Option[CB] = None;
    const a = arr(5 as i64);
    io.println("{p.m()} {p.d()} {p.c()} {t} {or_null(Some(q)) == q} {isnull(or_null(none))} {isnull(or_null(nocb))} {a[0]} {a[1]}");
}
""", "1 6 4 5 true true true 1 5\n"),
    # Batch 3: a `free` hook and a `for` protocol for every instance, a
    # variadic of C callbacks indexed and counted, and integer literals as
    # an integer `T` (plans C20gd, C20ge, C20fg, C20gf).
    "generic_hooks_protocols_callback_variadics_and_integer_literals": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn inc(x: i64) i64 { ret x + 1; }
@export pub fn dbl(x: i64) i64 { ret x * 2; }
struct W[T] { v: T }
impl W[T] { fn free(self: W[T]) void { io.println("freed"); } }
struct Cnt[T] { n: i64, v: T }
impl Cnt[T] {
    fn has_next(self: &Cnt[T]!) bool { ret self.n < 2; }
    fn next(self: &Cnt[T]!) Option[i64] { self.n = self.n + 1; ret Some(self.n); }
}
fn many(...xs: CB) i64 { var t: i64 = 0; for i : 0..xs.len() { const f: CB = xs[i]; var r: i64 = 0; unsafe { r = f(10); } t += r; } ret t + xs.len() as i64; }
fn nul(...xs: CB) bool { ret xs[0] == 0; }
fn pick[T](c: bool, x: T) T { ret match c { true: x, false: 7 }; }
fn arr[T](x: T) [T; 2] { ret [x, 1]; }
fn f[T](x: T) T { var y = x; y = 5; ret y + 1; }
fn id[U](u: U) U { ret u; }
fn g[T](x: T) T { const k = id(1); ret x; }
fn main() void {
    const a: CB = inc;
    const b: CB = dbl;
    const z: CB = 0;
    var c = Cnt { n: 0, v: String.from("x") };
    var t: i64 = 0;
    for x : &c! { t += x; }
    const r = arr(3 as i64);
    io.println("{many(a, b)} {many()} {nul(z)} {nul(a)} {t} {pick(false, 3 as i64)} {r[1]} {f(2 as i64)} {g(1.5)}");
    const w = W { v: String.from("s") };
}
""", "33 0 true false 3 7 1 6 1.5\nfreed\n"),
    # Batch 1 review: a bare `Copy` binding is the place itself: a field or
    # the whole binding read in a use that does not take it (`(match w { e:
    # e.a }).x`) stays valid; a reference out of the place needs a `ref` binding
    # (`ref e: holder = e.av()`, plan C20ho).
    # Integer literal values in parentheses beside a float are floats; a type
    # parameter bound to a value still becomes a trait object.
    "bare_copy_binding_uses_and_parenthesized_float_literals": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
@derive(Copy)
struct W { a: V, b: i64 }
impl W { fn av(self: &W) &V { ret &self.a; } }
impl V { fn later(self: &V) i64 { ret self.x + self.y; } }
trait Run { fn run(self: &Self) i64; }
struct K { a: i64 }
impl Run for K { fn run(self: &K) i64 { ret self.a; } }
fn both[T: Run](a: T, x: dyn Run) [dyn Run; 2] { ret [x, a]; }
fn store(h: &Array[&V]!, r: &V) i64 { h.push(r); ret 0; }
fn main() void {
    var w = W { a: V { x: 1, y: 2 }, b: 3 };
    const n1 = (match w { e: e.a }).later();
    var t = 0;
    for i : 0..100 { t += (match w { e: e.a }).x; }
    const other = V { x: 8, y: 8 };
    var holder: &V = &other;
    match &w { ref e: holder = e.av(), };
    var h: Array[&V] = Array.new();
    const n2 = match &w { ref e: store(&h!, e.av()) };
    const c = false;
    const f1 = (if c { 1 } else { 4 }) * 0.25;
    const f2 = (match c { true: 1, false: 6 }) / 4.0;
    const x: dyn Run = K { a: 1 };
    const d = both(K { a: 32 }, x);
    io.println("{n1} {t} {holder.x} {h[0].y} {n2} {f1} {f2} {d[0].run()} {d[1].run()}");
}
""", "3 100 1 2 0 1 1.5 1 32\n"),
    # C20fc review: a closure returning a fixed array of trait objects
    # converts a literal body of concrete elements, like `ret`.
    "closure_returning_a_trait_object_array": ("""import std.io;
trait Val { fn get(self: &Self) i64; }
struct K { a: i64 }
impl Val for K { fn get(self: &K) i64 { ret self.a; } }
struct M { s: String }
impl Val for M { fn get(self: &M) i64 { ret self.s.len() as i64; } }
fn main() void {
    const f: fn() [dyn Val; 1] = || [M { s: String.from("LONG_TEXT") }];
    const g: fn() [dyn Val; 1] = || [K { a: 3 }];
    const a = f();
    const b = f();
    const c = g();
    io.println("{a[0].get()} {b[0].get()} {c[0].get()}");
}
""".replace("LONG_TEXT", "x" * 40), "40 40 3\n"),
    # C20fc: each element of a literal becomes its own trait object.
    "concrete_values_beside_trait_objects": ("""import std.io;
trait Val { fn get(self: &Self) i64; }
struct K { a: i64 }
impl Val for K { fn get(self: &K) i64 { ret self.a; } }
fn f(c: bool, x: dyn Val) dyn Val { ret if c { x } else { K { a: 1 } }; }
fn main() void {
    const x: dyn Val = K { a: 4 };
    const y: dyn Val = K { a: 3 };
    const d = [y, K { a: 2 }];
    io.println("{f(true, x).get()} {f(false, K { a: 5 }).get()} {d[0].get()} {d[1].get()}");
}
""", "4 1 3 2\n"),
    "dyn_array_literal_of_concrete_elements": ("""import std.io;
trait Val { fn get(self: &Self) i64; }
struct K { a: i64 }
struct M { s: String }
impl Val for K { fn get(self: &K) i64 { ret self.a; } }
impl Val for M { fn get(self: &M) i64 { ret self.s.len() as i64; } }
fn f(d: [dyn Val; 1]) i64 { ret d[0].get(); }
fn mk() [dyn Val; 1] { ret [M { s: String.from(LONG_TEXT) }]; }
fn main() void {
    const d: [dyn Val; 2] = [K { a: 5 }, K { a: 6 }];
    const n: [[dyn Val; 1]; 1] = [[K { a: 9 }]];
    const m = mk();
    io.println("{d[0].get()} {d[1].get()} {f([K { a: 7 }])} {n[0][0].get()} {m[0].get()}");
}
""".replace("LONG_TEXT", LONG), "5 6 7 9 56\n"),
    # C20ei reviews: a part of a bare `Copy` binding (`e: e.a`) and another
    # local (`e: h.v`) read the place itself; nothing is moved out of it. A
    # reference out of the binding (`e: e.av()`) is S10 (C20gk).
    "bare_copy_binding_results": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
@derive(Copy)
struct W { a: V, b: i64 }
struct H { v: V }
impl W { fn av(self: &W) &V { ret &self.a; } }
fn seth(h: &H!) i64 { h.v = V { x: 9, y: 9 }; ret 0; }
fn reset(v: &V!) i64 { *v = V { x: 7, y: 7 }; ret 0; }
fn pick(h: &H) &V { ret &h.v; }
fn main() void {
    var w = W { a: V { x: 1, y: 2 }, b: 3 };
    const p1 = match w { e: e.a };
    var a: [V; 2] = [V { x: 4, y: 4 }, V { x: 5, y: 5 }];
    const p2 = match a { e: e[1] };
    var h = H { v: V { x: 6, y: 6 } };
    const p3 = match w { e: h.v };
    io.println("{p1.x} {p2.x} {p3.x} {h.v.x}");
}
""", "1 5 6 6\n"),
    # C20ei/C20gi: a binding of a `Copy` place, or of a part of one, holds
    # its own copy until the full expression ends, so the arm may replace
    # the place.
    "copy_bindings_outlive_the_replaced_place": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
impl A {
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
}
struct K { r: &i64 }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn setfirst(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn sum(v: V) i64 { ret v.y; }
fn through(v: &V!) i64 { ret match *v { e: reset(v) + e.y }; }
fn part(o: &Option[V]!, t: Option[i64]) Option[i64] {
    ret Some(match *o { Some(V { a, .. }): wipe(o) + t? + a.x, None: 0 });
}
fn main() void {
    var h = H { v: mk(1) };
    const n1 = match h.v { e: seth(&h!) + e.y };
    h.v = mk(1);
    const n2 = match h.v { V { a, x, .. }: seth(&h!) + a.x + x };
    h.v = mk(1);
    const n3 = match &h.v { e: seth(&h!) + e.y };
    var arr: Array[V] = Array.new();
    arr.push(mk(1));
    const n4 = match arr[0] { e: setfirst(&arr!) + e.a.y };
    var v = mk(1);
    const u = mk(2);
    const c = true;
    const n5 = match if c { v } else { u } { e: reset(&v!) + e.y };
    v = mk(1);
    const n6 = through(&v!);
    v = mk(1);
    const n7 = match v { e: match e.a { f: reset(&v!) + f.x + e.y } };
    var fixed = [mk(1), mk(5)];
    const n8 = match fixed { e: reset(&fixed[0]!) + e[0].y + e[1].y };
    io.println("{n1} {n2} {n3} {n4} {n5} {n6} {n7} {n8}");
    var o = Some(mk(1));
    const none = part(&o!, None);
    o = Some(mk(2));
    io.println("{none.is_none()} {part(&o!, Some(3)).unwrap()} {o.is_none()}");
}
""", "4 4 4 2 4 4 5 12\ntrue 5 true\n"),
    # What an arm yields out of its binding's copy is copied by its consumer
    # before that copy ends, and nothing leaks.
    "copy_binding_parts_are_copied_by_their_consumers": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
impl A {
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
}
struct K { r: &i64 }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn setfirst(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn sum(v: V) i64 { ret v.y; }
fn first(v: &V!) A { ret match *v { e: if reset(v) == 0 { e.a } else { A { x: 0, y: 0 } } }; }
fn main() void {
    var v = mk(1);
    const a = first(&v!);
    v = mk(1);
    match v { e: sum(e) };
    const k = match v { e if sum(e) == 9: v, V { a, .. } if a.later(0) == 9: v, e: e };
    const l = (match v { e: e.a }).later(match v { e: sum(e) });
    var t = 0;
    for i : 0..3 { t += match v { e: sum(e) + e.a.x }; }
    const f = match v { e: || sum(e) };
    match v { e: v = V { a: e.a, x: e.y, y: e.x } };
    io.println("{a.x} {a.y} {k.y} {l} {t} {f()} {v.x} {v.y}");
}
""", "1 2 4 6 15 4 4 3\n"),
    # C20ho: a reference a method returns out of a `Copy` value is usable
    # while the value lives.
    "references_out_of_copy_receivers": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
impl A {
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
}
struct K { r: &i64 }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn setfirst(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn sum(v: V) i64 { ret v.y; }
@derive(Copy)
struct Name { s: str }
impl Name { fn text(self: &Name) str { ret self.s; } }
fn text_of(s: str) str { const n = Name { s: s }; ret n.text(); }
fn main() void {
    const v = mk(4);
    const r = v.a.xr();
    var k = K { r: r };
    v.a.keep(&k!);
    const s = text_of("text");
    io.println("{r} {k.r} {mk(3).a.xr()} {s}");
}
""", "4 4 3 text\n"),
    # Batch 9 review: a `match` in a placeholder, a user `[]` in an arm that
    # replaces the place, a guard beside another field, and many arms sharing
    # one slot.
    "placeholder_match_copies_its_binding": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
fn main() void { var v = mk(1); io.println("{match v { e: reset(&v!) + e.y }}"); }
""", '4\n'),
    "user_index_in_an_arm_replaces_the_place": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct IX { n: i64 }
impl Index[&H!, i64] for IX { fn index(self: &IX, i: &H!) i64 { i.v = mk(80); ret 0; } }
fn main() void { var r = H { v: mk(1) }; const ix = IX { n: 1 }; const x = match r.v { e: ix[&r!] + e.a.x }; io.println("{x} {r.v.a.x}"); }
""", '1 80\n'),
    "guard_changes_a_field_beside_the_matched_one": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct Cx { v: V, log: Array[i64] }
fn vr(v: &V) &V { ret v; }
fn bump(k: &Array[i64]!) bool { k.push(1); ret false; }
fn main() void { var c = Cx { v: mk(1), log: Array.new() }; const n = match *vr(&c.v) { e if bump(&c.log!): 9, e: e.y }; io.println("{n} {c.log.len()}"); }
""", '4 1\n'),
    "guard_changes_a_local_only_a_number_came_from": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
fn at(a: &V, k: usize) &V { ret a; }
fn bump(k: &Array[i64]!) bool { k.push(1); ret false; }
fn main() void { const v = mk(1); var k: Array[i64] = Array.new(); const n = match *at(&v, k.len()) { e if bump(&k!): 9, e: e.y }; io.println("{n} {k.len()}"); }
""", '4 1\n'),
    "guarded_arms_share_copy_slots": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
fn f(v: V, k: i64) i64 { ret match v { e if k == 0: sum(e) + 0, e if k == 1: sum(e) + 1, e if k == 2: sum(e) + 2, e if k == 3: sum(e) + 3, e if k == 4: sum(e) + 4, e if k == 5: sum(e) + 5, e if k == 6: sum(e) + 6, e if k == 7: sum(e) + 7, e if k == 8: sum(e) + 8, e: 0 }; }
fn main() void { io.println("{f(mk(1), 1)}"); }
""", '5\n'),
    # C20go, C20he: a user `[]` result is an owner like a call's.
    "user_index_results_are_owned": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64 }
struct O { v: V, s: String }
struct G { n: i64 }
struct R { v: V }
struct Q { n: i64 }
enum E { S(String), N }
struct Z { n: i64 }
fn ls() String { ret String.from("a string that is longer than thirty two bytes"); }
impl Index[i64, O] for G { fn index(self: &G, i: i64) O { ret O { v: V { a: A { x: i, y: 2 }, x: 3 }, s: ls() }; } }
impl Index[i64, &V] for R { fn index(self: &R, i: i64) &V { ret &self.v; } }
impl Index[i64, Option[i64]] for Q { fn index(self: &Q, i: i64) Option[i64] { ret if i == 0 { Option.None } else { Option.Some(i) }; } }
impl Index[i64, E] for Z { fn index(self: &Z, i: i64) E { ret if i == 0 { E.N } else { E.S(ls()) }; } }
fn take(o: O) i64 { ret o.v.a.x; }
fn len(e: E) usize { ret match e { S(s): s.len(), N: 0 }; }
fn q(z: &Q, i: i64) Option[i64] { const a = z[i]?; ret Option.Some(a + 1); }
fn main() void {
    const g = G { n: 1 }; const q1 = Q { n: 1 }; const z = Z { n: 0 };
    const o = g[1]; g[2]; const v = g[3].v; const a = g[4].v.a; const n = g[5].v.a.x; const s = ls(); const l = g[7].s.len();
    io.println("{o.v.a.x} {v.a.x} {a.x} {n} {s.len()} {l} {take(g[8])} {g[9].s}");
    const m = match q1[3] { Some(k): k, None: 0 }; const m2 = match z[1] { S(t): t.len(), N: 0 };
    const u = [z[1], z[0]];
    var last = g[1]; last = g[2]; var tot: i64 = 0;
    for i : 0..3 { tot += g[i].v.x; tot += take(if i == 1 { g[i] } else { O { v: v, s: ls() } }); }
    const f = Option.Some(z[1]);
    io.println("{m} {m2} {len(z[1])} {last.v.a.x} {tot} {q(&q1, 0).is_none()} {q(&q1, 4).unwrap()} {q1[2].unwrap()} {q1[0].is_none()}");
}
""", '1 3 4 5 45 45 8 a string that is longer than thirty two bytes\n3 45 45 2 16 true 5 2 true\n'),
    # C20hq: a part of a `Copy` temporary moves out of it.
    "parts_of_copy_temporaries_move_out": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64 }
struct R { v: V }
impl R { fn g(self: &R) &V { ret &self.v; } }
fn arr() [V; 2] { ret [V { a: A { x: 1, y: 2 }, x: 3 }, V { a: A { x: 4, y: 5 }, x: 6 }]; }
fn id(v: V) V { ret v; }
fn two(a: A, b: A) i64 { ret a.x + b.y; }
fn main() void {
    const e = arr()[1]; const f = arr()[0].a; const i = 1; const h = arr()[i].a.x; const j = two(id(e).a, id(e).a);
    const r = R { v: e }; const k = r.g().a; const m = (id(e).a); const w = V { a: id(e).a, x: 1 }; id(e).a;
    const c = match id(e).a { b: b.x }; const t = if h == 4 { id(e).a } else { e.a };
    io.println("{e.x} {f.y} {h} {j} {k.x} {m.x} {w.a.y} {c} {t.x} {r.v.x}");
}
""", '6 2 4 9 4 4 5 4 4 6\n'),
    # Batch 10 review 2: a match arm lending a local trait object (C20hx); an
    # assignment has its target's type (C20hy).
    "match_receiver_lends_a_local_trait_object": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn eat(self: Self) usize; }
struct K { s: String }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn eat(self: K) usize { ret self.s.len(); } }
fn one() dyn Mu { ret K { s: String.from("cccc") }; }
fn main() void { const x = one(); for c : [true, false] {
    io.println((match c { true: x, _: one() }).nx());
    io.println((if c { (if c { one() } else { x }) } else { x }).nx()); }
  io.println(x.nx()); }
""", 'cccc\ncccc\ncccc\ncccc\ncccc\n'),
    "match_receiver_consumes_a_trait_object": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }

fn main() void { const c = true; const x = one(); const r = (match c { true: x, _: one() }).ea(); io.println("{r}"); }
""", '4\n'),
    "reordered_impl_parameter_is_copy": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct N { n: i64 }
struct P[X, Y] { a: X, b: Y }
struct Q[T] { v: T }
struct R[X, Y: Sh] { a: X, b: Y }
struct C2[X: Copy, Y] { a: X, b: Y }
impl C2[Y, X] { fn dup(self: &C2[Y, X]) i64 { const p = self.a; const q = self.a; ret 1; } }
fn main() void { const g = C2 { a: 1 as i64, b: String.from("a string that is long") }; io.println("{g.dup()}"); }
""", '1\n'),
    "reordered_impl_parameter_is_bounded": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct N { n: i64 }
struct P[X, Y] { a: X, b: Y }
struct Q[T] { v: T }
struct R[X, Y: Sh] { a: X, b: Y }
struct G[X: Sh, Y] { a: X, b: Y }
impl G[Y, X] { fn m[X2: Sh](self: &G[Y, X], z: &X2) i64 { ret self.a.sh() * 10 + z.sh(); } }
struct G2[X, Y: Conv2[X]] { a: X, b: Y }
trait Conv2[T] { fn cv(self: &Self, t: &T) i64; }
impl Conv2[i64] for A { fn cv(self: &A, t: &i64) i64 { ret *t + self.n; } }
impl G2[i64, Y] { fn m(self: &G2[i64, Y]) i64 { ret self.b.cv(&self.a); } }
fn main() void { const g = G { a: A { n: 4 }, b: 5 as i64 }; const a = A { n: 6 }; io.println("{g.m(&a)}"); const h = G2 { a: 3 as i64, b: A { n: 2 } }; io.println("{h.m()}"); }
""", '46\n5\n'),
    "assigned_trait_object_as_a_receiver": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }

fn main() void { const c = true; var x = one(); io.println((x = K { s: String.from("asg"), k: 1 }).nx()); io.println(x.nx()); }
""", 'asg\nasg\n'),
    "assignment_has_its_targets_type": ("""import std.io;
fn one(k: f64) f64 { ret k * 2.0; }
fn main() void { var x: i64 = 0; const n: i32 = 7; var f: f64 = 0.0; const h: f32 = 1.5; var b: u8 = 0;
  io.println("{(x = n)} {one((f = h))} {(b = 200)} {(x = 5) + 9000000000} {f}");
  var t: Option[i64] = None; const o = (t = Some(3)); io.println("{o.unwrap()} {t.is_some()}"); }
""", '7 3 200 9000000005 1.5\n3 true\n'),
    "partly_concrete_impl_in_generic_bodies": ("""import std.io;
struct Q[T] { v: T }
struct P[K, V] { k: K, v: V }
impl P[String, V] { fn kl(self: &P[String, V]) usize { ret self.k.len(); } fn wrap[X](self: &P[String, V], x: X) X { ret x; } }
fn gk[V](p: &P[String, V]) usize { ret p.kl() + p.wrap(1 as usize); }
fn gb[K, V](p: &P[K, V]) usize { ret p.kl(); }
fn main() void { const p = P { k: String.from("abc"), v: 1.5 }; io.println("{} {}", gk(&p), gb(&p)); }
""", '4 3\n'),
    "repeated_parameter_impl_in_a_generic_body": ("""import std.io;
struct P[A, B] { a: A, b: B }
impl P[X, X] { fn sm(self: &P[X, X]) &X { ret &self.b; } }
fn show[A, B](p: &P[A, B]) void { const r = p.sm(); io.println("{r}"); }
fn main() void { const p = P { a: String.from("s"), b: String.from("t") }; show(&p); }
""", "t\n"),
    "hooked_struct_pattern_parts_read_in_arms": ("""import std.io;
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free"); } }
fn hk(i: i64) Hk { ret Hk { s: String.from("hook"), id: i }; }
fn main() void {
    const a = match hk(1) { Hk { s, id }: id + s.len() as i64 }; io.println("{a}");
    const b = (match Some(hk(2)) { Some(Hk { s, id }): s.to_string(), None: String.from("x") }).len(); io.println("{b}");
   
}
""", 'free\n5\nfree\n4\n'),
    "parts_of_hooked_bindings_read_in_arms": ("""import std.io;
struct Hk { s: String, n: i64 }
impl Hk { fn free(self: Hk) void { io.println("free"); } fn nm(self: &Hk) usize { ret self.s.len(); } }
struct W { h: Hk, t: String }
fn hk() Hk { ret Hk { s: String.from("hook"), n: 3 }; }
fn w() W { ret W { h: hk(), t: String.from("tail") }; }
fn main() void {
    const a = match Some(hk()) { Some(v): v.n, None: 0 }; io.println("{a}");
    const b = match Some(hk()) { Some(v): v.s.len(), None: 0 }; io.println("{b}");
    io.println((match Some(w()) { Some(v): v.t, None: String.from("x") }).as_str());
    const c = (match Some(w()) { Some(v): v.h, None: hk() }).nm(); io.println("{c}");
}
""", "free\n3\nfree\n4\nfree\ntail\nfree\n4\n"),
    # Batch 14: fields and format values of a `match`, `Copy` bindings and unit
    # scrutinees (C20ii), concrete `Index` impls (C20im), `String` as
    # `Display` (C20ij), integer indexes through a bound (C20gc).
    "fields_of_a_match_result": ("""import std.io;
struct St { s: String, k: i64 }
impl St { fn g(self: &St) &str { ret self.s.as_str(); } }
fn ns(t: &str) St { ret St { s: String.from(t), k: 5 }; }
fn os(b: bool) Option[St] { if b { ret Some(ns("some")); } ret None; }
fn rs(b: bool) Result[St, String] { if b { ret Ok(ns("okst")); } ret Err(String.from("bad")); }
fn main() void { for c : [true, false] { const n = (match os(c) { Some(v): v, None: ns("none") }).k; io.println("{n}"); io.println((match os(c) { Some(v): v, None: ns("none") }).s.as_str()); const g = (match c { true: 1, _: 2 }); io.println("{g}"); } }
""", '5\nsome\n1\n5\nnone\n2\n'),
    "match_results_as_format_values": ("""import std.io;
struct St { s: String, k: i64 }
impl St { fn g(self: &St) &str { ret self.s.as_str(); } }
fn ns(t: &str) St { ret St { s: String.from(t), k: 5 }; }
fn os(b: bool) Option[St] { if b { ret Some(ns("some")); } ret None; }
fn rs(b: bool) Result[St, String] { if b { ret Ok(ns("okst")); } ret Err(String.from("bad")); }
fn main() void { for c : [true, false] { io.println("{(match rs(c) { Ok(v): v.s, Err(e): e })}"); io.println("{}", match rs(c) { Ok(v): v.s, Err(e): e }); const l = ns("loc"); const z = String.from("z"); io.println("{(match c { true: l.s, _: z })} {}", match c { true: z, _: l.s }); io.println("{l.s} {z}"); } }
""", 'okst\nokst\nloc z\nloc z\nbad\nbad\nz loc\nloc z\n'),
    "copy_binding_as_a_receiver": ("""import std.io;
@derive(Copy) struct Pc { x: i64, y: i64 }
impl Pc { fn sm(self: &Pc) i64 { ret self.x + self.y; } }
fn mk() Option[Pc] { ret Some(Pc { x: 4, y: 1 }); }
fn main() void { const a = (match mk() { Some(v): v, None: Pc { x: 0, y: 1 } }).sm(); io.println("{a}"); const o = mk(); const b = (match o { Some(v): v, None: Pc { x: 0, y: 1 } }).sm(); io.println("{b}"); }
""", '5\n5\n'),
    "unit_variants_as_scrutinees": ("""import std.io;
enum Tw { P(String, String), Q }
enum F { Y, N(String) }
fn main() void { const z = match Tw.Q { P(a, b): a.len(), Q: 7 }; io.println("{z}"); const y = match F.Y { Y: 1, N(s): 2 }; io.println("{y}"); }
""", '7\n1\n'),
    "concrete_index_impls_in_generic_bodies": ("""import std.io;
struct Q[T] { v: T }
struct R[A, B] { a: A, b: B }
impl Index[usize, usize] for Q[String] { fn index(self: &Q[String], i: usize) usize { ret i + self.v.len(); } }
impl Index[usize, i64] for R[Y, X] { fn index(self: &R[Y, X], i: usize) i64 { ret i as i64; } }
fn gq[T](q: Q[T]) usize { ret q[1]; }
fn gr[A, B](r: &R[B, A]) i64 { ret r[4]; }
fn main() void { io.println("{}", gq(Q { v: String.from("ab") })); const q = Q { v: String.from("abc") }; io.println("{q[1]}"); const r = R { a: String.from("x"), b: 2 }; io.println("{r[3]} {}", gr(&r)); }
""", '3\n4\n3 4\n'),
    "partly_concrete_index_impl": ("""import std.io;
struct P[A, B: Copy] { a: A, b: B }
impl Index[usize, V] for P[String, V] { fn index(self: &P[String, V], i: usize) V { ret self.b; } }
fn gp[B: Copy](p: &P[String, B]) B { ret p[0]; }
fn main() void { const p = P { a: String.from("x"), b: 2.5 }; io.println("{p[0]} {}", gp(&p)); }
""", '2.5 2.5\n'),
    "string_through_a_display_bound": ("""import std.io;
struct Bx[T: Display] { v: T }
impl Display for Bx[T] { fn to_string(self: &Bx[T]) String { ret "<{self.v}>"; } }
fn sh[T: Display](x: T) String { ret "[{x}]"; }
fn ts[T: Display](x: &T) String { ret x.to_string(); }
fn main() void { const s = String.from("own"); io.println("{} {} {s}", ts(&s), sh(&s)); io.println(sh(String.from("o")).as_str()); const b = Bx { v: String.from("in") }; io.println("{b}"); const t = s.to_string(); io.println("{t} {}", t.to_string().len()); const d: dyn Display = String.from("dd"); io.println("{}", d.to_string()); }
""", 'own [own] own\n[o]\n<in>\nown 3\ndd\n'),
    "integer_index_through_a_bound": ("""import std.io;
struct G { k: i64 }
impl Index[usize, i64] for G { fn index(self: &G, i: usize) i64 { ret self.k + i as i64; } }
struct N { k: i64 }
impl Index[isize, i64] for N { fn index(self: &N, i: isize) i64 { ret self.k + i as i64; } }
fn f[C: Index[usize, i64]](c: &C, i: i32, b: u8) i64 { ret c[i] * 100 + c[b]; }
fn g[C: Index[isize, i64]](c: &C, i: i32) i64 { ret c[i]; }
fn main() void { const a = G { k: 5 }; const n = N { k: 5 }; const m: i32 = -3; io.println("{} {}", f(&a, 2, 255), g(&n, m)); }
""", '960 2\n'),
    # Batch 14 review: nested matches resolve their scrutinee through the
    # enclosing arms (C20ii), arms yield copies of parts their end destroys
    # (C20in), assignments destroy what they replace behind a call (C20ip),
    # and raw storage taken by a `match` (C20gl).
    "inner_scrutinee_named_like_a_local": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
fn main() void { const o = Some(Pc { a: 1, b: 2 }); const s = Sf { o: Some(Pc { a: 3, b: 4 }), a: [None, None] }; const r = &s; const x = (match r.o { o: (match o { Some(v): v, None: Pc { a: 0, b: 0 } }) }).a; io.println("{x} {o.is_some()}"); }
""", '3 true\n'),
    "inner_scrutinee_of_an_owning_binding": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
fn main() void { const x = (match mwo() { Wo { o, k }: (match o { Some(v): v, None: hk(8) }) }).id; io.println("{x}"); const y = (match mwo() { Wo { o, k }: (match o { Some(v): v, None: hk(8) }) }).g().len(); io.println("{y}"); }
""", 'free 1 hook\n1\nfree 1 hook\n4\n'),
    "inner_scrutinee_strings": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
fn main() void { io.println("{(match mws() { Ws { o, a, n }: (match o { Some(v): v, None: n5() }) })}"); io.println((match mws() { Ws { o, a, n }: (match n.o { Some(v): v, None: n5() }) }).as_str()); io.println((match Some(Some(String.from("dd"))) { Some(o): (match o { Some(v): v, None: n5() }), None: n5() }).as_str()); }
""", 'one\nin\ndd\n'),
    "inner_scrutinee_elements": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
fn main() void { io.println((match mws() { Ws { o, a, n }: (match a[0] { Some(v): v, None: n5() }) }).as_str()); const a = [Some(String.from("out")), None]; io.println((match mws() { Ws { o, a, n }: (match a[1] { Some(v): v, None: n5() }) }).as_str()); io.println("{a[0].is_some()}"); }
""", 'a0\nnone\ntrue\n'),
    "inner_scrutinee_shadowing": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
fn main() void { const v = Pc { a: 9, b: 9 }; const o = Some(String.from("outer")); const x = (match mws() { Ws { o, a, n }: (match o { Some(o): (match Some(o) { Some(v): v, None: n5() }), None: n5() }) }).len(); io.println("{x} {v.a} {o.is_some()}"); }
""", '3 9 true\n'),
    "inner_scrutinee_of_a_copy_place": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
fn main() void { const s = Sf { o: Some(Pc { a: 3, b: 4 }), a: [None, None] }; const x = (match s.o { o: (match o { Some(v): v, None: Pc { a: 0, b: 0 } }) }).a; io.println("{x} {s.o.is_some()}"); }
""", '3 true\n'),
    "copy_part_of_a_hooked_value": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
fn main() void { const x = (match mcp() { Cp { p, s }: p }).is_some(); io.println("{x}"); const y = match mcp() { Cp { p, s }: p }; io.println("{match y { Some(v): v.a, None: 0 }}"); }
""", 'free cp cp\ntrue\nfree cp cp\n6\n'),
    "copy_part_of_a_hooked_value_nested": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
struct Hp { p: Pc, s: String } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s") }; }
fn main() void { const x = match mhp() { Hp { p, s }: p }; io.println("{x.a}"); const y = (match mhp() { Hp { p, s }: p }).a; io.println("{y}"); const z = match mhp() { q: q.p }; io.println("{z.a}"); const c = true; const w = match mhp() { Hp { p, s }: (match c { true: p, _: Pc { a: 1, b: 1 } }) }; io.println("{w.a}"); const u = match mhp() { Hp { p, s }: (match p { v: v }) }; io.println("{u.a}"); }
""", 'free hp\n6\nfree hp\n6\nfree hp\n6\nfree hp\n6\nfree hp\n6\n'),
    "copy_part_of_a_hooked_enum": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
enum He { A(Pc), B(Option[Pc]) } impl He { fn free(self: He) void { io.println("free he"); } }
fn mhe() He { ret He.B(Some(Pc { a: 6, b: 7 })); }
fn main() void { const w = match mhe() { He.A(p): p, He.B(o): (match o { Some(v): v, None: Pc { a: 1, b: 1 } }) }; io.println("{w.a}"); const u = (match mhe() { He.A(p): p, He.B(o): (match o { Some(v): v, None: Pc { a: 1, b: 1 } }) }).a; io.println("{u}"); const t = (match mhe() { He.A(p): Some(p), He.B(o): o }).is_some(); io.println("{t}"); }
""", 'free he\n6\nfree he\n6\nfree he\ntrue\n'),
    "copy_field_of_a_dying_binding": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
fn main() void { io.println("{(match mhp() { q: q.i.i }).a}"); io.println("{(match mnp() { q: q.i.i }).a}"); io.println("{(match opi() { Some(q): q.i, None: Pc { a: 1, b: 1 } }).a}"); io.println("{(match mhp() { q: q.y[0] }).a}"); io.println("{(match mnp() { q: q.y[0] }).a}"); }
""", 'free hp\n11\n11\n11\nfree hp\n31\n31\n'),
    "copy_array_element_of_a_dying_binding": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
fn main() void { io.println("{(match mhp() { q: q.f[1] }).a}"); io.println("{(match mnp() { q: q.f[1] }).a}"); io.println("{(match mhp() { q: q.f })[1].a}"); io.println("{(match mnp() { q: q.f })[1].a}"); io.println("{(match mnp() { Np { p, s, i, o, f, y }: f })[1].a}"); }
""", 'free hp\n42\n42\nfree hp\n42\n42\n42\n'),
    "match_value_as_a_scrutinee": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
fn main() void { io.println("{match (match mhp() { q: q.o }) { Some(v): v, None: 0 }}"); io.println("{match (match mnp() { q: q.o }) { Some(v): v, None: 0 }}"); io.println("{match (match mhp() { q: q.i }) { w: w.i.a }}"); io.println("{match (match mnp() { q: q.i }) { w: w.i.a }}"); io.println("{match (match opi() { Some(q): q, None: Pi { i: Pc { a: 1, b: 2 }, k: 1 } }) { w: w.i.a }}"); }
""", 'free hp\n21\n21\nfree hp\n11\n11\n11\n'),
    "match_value_as_a_try_operand": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
fn tr() Option[i64] { const a = (match mhp() { q: q.o })?; const b = (match mnp() { q: q.o })?; ret Some(a + b); }
fn main() void { io.println("{tr().is_some()}"); io.println("{pa(match mhp() { q: q.i.i })}"); io.println("{pa(match opi() { Some(q): q.i, None: Pc { a: 1, b: 1 } })}"); for n : 0..2 { io.println("{(match mhp() { Hp { p, s, i, o, f, y }: (match i { Pi { i, k }: i }) }).a}"); } const c = true; io.println("{(match c { true: (match opi() { Some(q): q.i, None: Pc { a: 1, b: 1 } }), _: Pc { a: 2, b: 2 } }).a}"); }
""", 'free hp\ntrue\nfree hp\n11\n11\nfree hp\n11\nfree hp\n11\n11\n'),
    "match_receivers_inside_arms": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
fn main() void { io.println("{match mwo() { Wo { o, k }: (match o { Some(v): v, None: hk(8) }).g().len() }}"); const o = Some(Pc { a: 1, b: 2 }); const s = Sf { o: Some(Pc { a: 3, b: 4 }), a: [None, None] }; const r = &s; io.println("{match r.o { o: (match o { Some(v): v, None: Pc { a: 0, b: 0 } }).a }}"); io.println("{match r.o { o: match (match o { Some(v): v, None: Pc { a: 0, b: 0 } }) { w: w.b } }} {o.is_some()}"); }
""", '4\nfree 1 hook\n3\n4 true\n'),
    "match_value_indexed": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
fn main() void { io.println("{(match mws() { Ws { o, a, n }: a })[0].is_some()}"); io.println("{(match mnp() { Np { p, s, i, o, f, y }: y })[0].a}"); io.println("{(match mnp() { q: q.y })[0].a}"); io.println("{(match mhp() { Hp { p, s, i, o, f, y }: f })[1].a}"); }
""", 'true\n31\n31\nfree hp\n42\n'),
    "field_of_a_binding_pending_during_try": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
fn two(s: String, n: i64) i64 { ret s.len() as i64 + n; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn go(b: bool) Result[i64, String] { const x = match mnp() { q: two(q.s, er(b)?) }; const y = match mnp() { Np { p, s, i, o, f, y }: two(s, er(b)?) + (match i { Pi { i, k }: i }).a }; ret Ok(x + y); }
fn main() void { io.println("{go(false).is_ok()} {go(true).is_ok()}"); }
""", 'true false\n'),
    "dying_values_in_guards_and_closures": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
fn hg() i64 { ret (match mhp() { Hp { p, s, i, o, f, y }: p }).a + (match mhp() { Hp { p, s, i, o, f, y } if p.a > 5: (match i { Pi { i, k } if k > 100: i, w: w.i }), z: z.p }).b; }
fn main() void { io.println("{hg()}"); const f = || (match mhp() { q: q.i.i }).a; io.println("{f()}"); var t = 0; t += (match mhp() { q: q.p }).b; io.println("{t}"); if (match mhp() { q: q.p }).a == 6 { io.println("six"); } const e = Pc { a: 6, b: 7 }; const g = [(match mhp() { q: q.p }), e]; io.println("{g[0].a}"); }
""", 'free hp\nfree hp\n18\nfree hp\n11\nfree hp\n7\nfree hp\nsix\nfree hp\n6\n'),
    "receiver_match_lends_an_outer_binding": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { const c = true; io.println("{match onp() { Some(v): (match c { true: v, _: mnp() }).len(), None: 0 }}"); io.println("{match opi() { Some(v): (match c { true: v, _: pi() }).i.a + v.k, None: 0 }}"); const w = match onp() { Some(v): "{(match c { true: v.s, _: n5() })} {v.s}", None: n5() }; io.println("{w}"); }
""", '1\n24\ns s\n'),
    "outer_binding_moves_through_a_match": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { const c = true; const x = match onp() { Some(v): (match c { true: v, _: mnp() }), None: mnp() }; io.println("{x.s}"); const y = match onp() { Some(v): match (match c { true: v.i, _: pi() }) { w: w.i.a + v.p.a }, None: 0 }; io.println("{y}"); const z = match onp() { Some(v): (match c { true: v.f, _: [Pc { a: 1, b: 1 }, Pc { a: 2, b: 1 }] })[1].a + v.f[0].a, None: 0 }; io.println("{z}"); }
""", 's\n17\n83\n'),
    "deref_into_a_dying_binding": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { io.println("{(match mnp() { q: *q.pr() }).a}"); io.println("{(match mhp() { q: *q.pr() }).a}"); io.println("{(match mnp() { q: *idr(&q.p) }).a}"); }
""", '6\nfree hp\n6\n6\n'),
    "field_behind_a_reference_into_a_dying_binding": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { io.println("{(match mnp() { q: q.gi().i }).a}"); io.println("{(match mhp() { q: q.gi().i }).a}"); io.println("{(match mnp() { q: q.gi().i }).b}"); }
""", '11\nfree hp\n11\n12\n'),
    "reference_payload_into_a_dying_binding": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { io.println("{(match mnp() { q: (match q.fi() { Some(r): *r, None: Pc { a: 1, b: 1 } }) }).a}"); io.println("{(match mhp() { q: (match q.gi() { r: r.i }) }).a}"); io.println("{(match mhp() { q: idr(&q.i.i).a })}"); }
""", '6\nfree hp\n11\nfree hp\n11\n'),
    "field_of_a_match_over_a_dying_binding": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { const c = true; io.println("{(match opi() { Some(q): (match c { true: q, _: pi() }).i, None: Pc { a: 1, b: 1 } }).a}"); io.println("{(match mhp() { q: (match c { true: q.i, _: pi() }).i }).a}"); }
""", '11\nfree hp\n11\n'),
    "stored_reference_outlives_its_binding": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Mr { m: &Pc!, k: i64 } fn go(m: &Pc!) i64 { const mr = Mr { m: m, k: 1 }; ret (match mr { q: *q.m }).a; } fn main() void { var p = Pc { a: 1, b: 2 }; io.println("{go(&p!)} {p.a}"); }
""", '1 1\n'),
    "match_values_as_operands": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
impl Add[Pc] for Pc { fn add(self: Pc, o: Pc) Pc { ret Pc { a: self.a + o.a, b: 0 }; } }
fn main() void { const w = (match mnp() { q: q.p }) + (match opi() { Some(q): q.i, None: Pc { a: 1, b: 1 } }); io.println("{w.a}"); const x = (match mhp() { q: q.p }) + (match mnp() { q: *q.pr() }); io.println("{x.a}"); }
""", '17\nfree hp\n12\n'),
    "loops_over_match_values": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn main() void { for v : (match mnp() { q: q.f }) { io.println("{v.a}"); } for v : (match mhp() { q: q.f }) { io.println("{v.a}"); } for v : (match mnp() { q: q.y }) { io.println("{v.a}"); } }
""", '41\n42\nfree hp\n41\n42\n31\n'),
    "assignment_through_a_returned_reference": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Nq { n: Np } fn rf(p: &Nq!) &Nq! { ret p; } fn main() void { var w = Nq { n: mnp() }; rf(&w!).n.s = String.from("ok"); rf(&w!).n.p = Pc { a: 1, b: 1 }; io.println("{w.n.s}"); }
""", 'ok\n'),
    "element_assignment_through_a_returned_reference": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct As { x: [String; 2], h: Hk } fn mas() As { ret As { x: [String.from("a"), String.from("b")], h: hk(5) }; } fn rf(p: &As!) &As! { ret p; } impl As { fn me(self: &As!) &As! { ret self; } }
fn main() void { var w = mas(); rf(&w!).x[0] = String.from("cc"); rf(&w!).h = hk(6); w.me().h.s = String.from("dd"); w.me().x[1] = String.from("ee"); io.println("{w.x[0]} {w.x[1]}"); mas().x[0] = String.from("q"); mas().h = hk(9); }
""", 'free 5 hook\ncc ee\nfree 5 hook\nfree 5 hook\nfree 9 hook\nfree 6 dd\n'),
    "assignment_through_a_dereference": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn go(r: &Pi!) void { (*r).i = Pc { a: 5, b: 5 }; (*r).i.a = 6; r.i = Pc { a: r.i.a + 1, b: 5 }; } fn main() void { var w = pi(); go(&w!); io.println("{w.i.a}"); var o = opi(); match &o! { Some(ref x): go(x), None: go(&w!) }; }
""", '7\n'),
    "assignment_through_a_returned_reference_and_try": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn rf(p: &Np!) &Np! { ret p; } fn er(b: bool) Result[String, String] { if b { ret Err(String.from("bad")); } ret Ok(String.from("good")); } fn go(w: &Np!, b: bool) Result[i64, String] { rf(w).s = er(b)?; ret Ok(1); } fn main() void { var w = mnp(); io.println("{go(&w!, true).is_ok()} {w.s}"); io.println("{go(&w!, false).is_ok()} {w.s}"); }
""", 'false s\ntrue good\n'),
    "field_assignments_through_mutable_places": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
fn rf(p: &Np!) &Np! { ret p; } fn pp(p: &Pc!) &Pc! { ret p; } fn wr(a: Array[Pc]) i64 { ret a[0].a; } fn main() void { var w = mnp(); rf(&w!).s = String.from("ok"); rf(&w!).p.a = 9; w.y[0].a = 5; w.f[1].b = 4; w.f[1].b += 4; pp(&w.p!).b = 8; var a = [Pc { a: 1, b: 1 }]; a[0].a = 6; for i : 0..1 { a[i].b = 7; } io.println("{w.s} {w.p.a} {w.p.b} {w.y[0].a} {w.f[1].b} {a[0].a} {a[0].b}"); const refs = [&w.p!]; refs[0].a = 3; io.println("{w.p.a}"); }
""", 'ok 9 8 5 8 6 7\n3\n'),
    "match_takes_a_copy_value_from_raw_storage": ("""import std.io;
import std.core;
@derive(Copy) struct P { a: i64, b: i64 }
struct N { s: String, k: i64 }
unsafe fn put[T](v: T) *u8 { const p: *u8 = core.malloc(64); *(p as *T!) = v; ret p; }
unsafe fn a1[T](v: T) T { const p = put(v); const r = match *(p as *T) { e: e }; core.free(p); ret r; }
unsafe fn a2[T](v: T) T { const p = put(v); const r: T = *(p as *T); core.free(p); ret r; }
unsafe fn a3[T](v: T, w: T, c: bool) T { const p = put(v); const r = match *(p as *T) { e if c: e, _: w }; core.free(p); ret r; }
fn main() void {
    unsafe {
        io.println("{a1(P { a: 1, b: 2 }).a}");
        io.println("{a2(P { a: 3, b: 2 }).a}");
        io.println("{a1(5 as i64)}");
        io.println("{a1(Some(P { a: 6, b: 2 })).is_some()}");
        io.println("{a1(Some(7 as i64)).is_some()}");
        io.println("{a3(P { a: 8, b: 2 }, P { a: 9, b: 2 }, true).a}");
        io.println("{a3(P { a: 8, b: 2 }, P { a: 9, b: 2 }, false).a}");
    }
}
""", '1\n3\n5\ntrue\ntrue\n8\n9\n'),
    "match_takes_an_owning_value_from_raw_storage": ("""import std.io;
import std.core;
struct N { s: String, k: i64 }
unsafe fn put[T](v: T) *u8 { const p: *u8 = core.malloc(64); *(p as *T!) = v; ret p; }
unsafe fn a1[T](v: T) T { const p = put(v); const r = match *(p as *T) { e: e }; core.free(p); ret r; }
unsafe fn a4[T](v: T) i64 { const p = put(v); const r = match *(p as *T) { _: 5 }; core.free(p); ret r; }
unsafe fn a5[T: Display](v: T) String { const p = put(v); const r = match *(p as *T) { e: e.to_string() }; core.free(p); ret r; }
fn mk() N { ret N { s: String.from("nn"), k: 4 }; }
fn main() void {
    unsafe {
        const x = a1(String.from("str")); io.println("{x}");
        io.println("{a1(mk()).s}"); io.println("{a4(mk())} {a4(3 as i64)}"); const z = a5(String.from("disp")); io.println("{z}");
        const y = a1(Some(String.from("s"))); io.println("{y.is_some()}");
    }
}
""", 'str\nnn\n5 5\ndisp\ntrue\n'),
    # Batch 14 review 2: casts of parts, arrays built by arms, references
    # yielded by a `match` as assignment targets.
    "cast_copy_part_of_a_dying_value": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
@derive(Copy) struct Pi { i: Pc, k: i64 }
@derive(Copy) enum Ec { X, Z(i64), P(Pc) }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } fn eat(self: Hk) i64 { ret self.id; } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Hp { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Hp { fn free(self: Hp) void { io.println("free hp"); } fn pr(self: &Hp) &Pc { ret &self.p; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } fn eat(self: Np) i64 { ret self.p.a; } }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); y.push(Pc { a: 32, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn pz() Pc { ret Pc { a: 0, b: 0 }; }
fn onp(b: bool) Option[Np] { if b { ret Some(mnp()); } ret None; }
fn ohk(b: bool, n: i64) Option[Hk] { if b { ret Some(hk(n)); } ret None; }
struct Wo { o: Option[Hk], h: Hk, k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), h: hk(2), k: 3 }; }
fn ns(s: &str) String { ret String.from(s); }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn boom(b: bool) i64 { if b { panic("boom"); } ret 3; }

fn main() void { const c = true; io.println("{(match mhp() { q: q.p as Pc }).a}"); const x = (match mnp() { q: q.i as Pi }).i.a; io.println("{x}"); const y = match mhp() { q: q.o as Option[Pc] }; io.println("{y.is_some()}"); io.println("{(match mhp() { q: (q.i as Pi).i }).a}"); }
""", 'free hp\n6\n11\nfree hp\ntrue\nfree hp\n11\n'),
    "cast_parts_of_dying_values": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
@derive(Copy) struct Pi { i: Pc, k: i64 }
@derive(Copy) enum Ec { X, Z(i64), P(Pc) }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } fn eat(self: Hk) i64 { ret self.id; } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Hp { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Hp { fn free(self: Hp) void { io.println("free hp"); } fn pr(self: &Hp) &Pc { ret &self.p; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } fn eat(self: Np) i64 { ret self.p.a; } }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); y.push(Pc { a: 32, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn pz() Pc { ret Pc { a: 0, b: 0 }; }
fn onp(b: bool) Option[Np] { if b { ret Some(mnp()); } ret None; }
fn ohk(b: bool, n: i64) Option[Hk] { if b { ret Some(hk(n)); } ret None; }
struct Wo { o: Option[Hk], h: Hk, k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), h: hk(2), k: 3 }; }
fn ns(s: &str) String { ret String.from(s); }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn boom(b: bool) i64 { if b { panic("boom"); } ret 3; }
fn tk(p: Pc, n: usize) i64 { ret p.a; }
fn main() void { const c = true; const x = (match mhp() { q: q.i.i as Pc }).b + (match mhp() { q: q.f as [Pc; 2] })[1].a; io.println("{x}"); const z = (match mhp() { q: (match c { true: q.p as Pc, _: pz() }) }).a; io.println("{z}"); const w = tk(match mhp() { q: q.p as Pc }, mnp().len()); io.println("{w}"); const h = (match mwo() { Wo { o, h, k }: h as Hk }).id; io.println("{h}"); const s = (match mnp() { q: q.s as String }).len(); io.println("{s}"); }
""", 'free hp\nfree hp\n54\nfree hp\n6\nfree hp\n6\nfree 1 hook\nfree 2 hook\n2\n1\n'),
    "assignment_through_a_reference_from_a_match": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
@derive(Copy) struct Pi { i: Pc, k: i64 }
@derive(Copy) enum Ec { X, Z(i64), P(Pc) }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } fn eat(self: Hk) i64 { ret self.id; } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Hp { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Hp { fn free(self: Hp) void { io.println("free hp"); } fn pr(self: &Hp) &Pc { ret &self.p; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[Pc], f: [Pc; 2], y: Array[Pc], e: Ec }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } fn eat(self: Np) i64 { ret self.p.a; } }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); y.push(Pc { a: 32, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(Pc { a: 21, b: 22 }), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya(), e: Ec.P(Pc { a: 61, b: 62 }) }; }
fn pz() Pc { ret Pc { a: 0, b: 0 }; }
fn onp(b: bool) Option[Np] { if b { ret Some(mnp()); } ret None; }
fn ohk(b: bool, n: i64) Option[Hk] { if b { ret Some(hk(n)); } ret None; }
struct Wo { o: Option[Hk], h: Hk, k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), h: hk(2), k: 3 }; }
fn ns(s: &str) String { ret String.from(s); }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn boom(b: bool) i64 { if b { panic("boom"); } ret 3; }
impl Pc { fn bump(self: &Pc!) void { self.a += 100; } }
fn main() void { const c = true; var w = mnp(); var v = mnp(); (match c { true: &w!, _: &v! }).p.a = 5; (match c { true: &w!, _: &v! }).s = ns("new"); (match c { true: &w!, _: &v! }).y[0].a = 8; io.println("{w.p.a} {v.p.a} {w.s} {v.s} {w.y[0].a}"); (match c { true: &w.p!, _: &v.p! }).a += 5; *(match c { true: &w.p!, _: &v.p! }) = Pc { a: 70, b: 2 }; io.println("{w.p.a} {w.p.b}"); }
""", '5 6 new s 8\n70 2\n'),
    "cast_arms_of_a_receiver": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Wn { h: Hk, t: Hk, a: [Hk; 2], s: String }
fn mwn() Wn { ret Wn { h: hk(1), t: hk(2), a: [hk(3), hk(4)], s: String.from("wn") }; }
fn h2() [Hk; 2] { ret [hk(7), hk(8)]; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(1); }
fn main() void { const c = true; const l = hk(9); io.println("{(match c { true: l as Hk, _: hk(3) }).id} {l.id}"); const y = (match mwn() { q: (q.h as Hk) }).g().len(); io.println("{y}"); }
""", '9 9\nfree 3 hook\nfree 4 hook\nfree 2 hook\nfree 1 hook\n4\nfree 9 hook\n'),
    "arrays_built_by_arms_indexed": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Wn { h: Hk, t: Hk, a: [Hk; 2], s: String }
fn mwn() Wn { ret Wn { h: hk(1), t: hk(2), a: [hk(3), hk(4)], s: String.from("wn") }; }
fn h2() [Hk; 2] { ret [hk(7), hk(8)]; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(1); }
fn main() void { const c = true; const n = (match c { true: h2(), _: [hk(3), hk(4)] })[0].id; io.println("{n}"); const m = (match mwn() { q: q.a as [Hk; 2] })[1].id; io.println("{m}"); }
""", 'free 7 hook\nfree 8 hook\n7\nfree 2 hook\nfree 1 hook\nfree 3 hook\nfree 4 hook\n4\n'),
    "arrays_lent_and_built_by_arms": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Wn { h: Hk, t: Hk, a: [Hk; 2], s: String }
fn mwn() Wn { ret Wn { h: hk(1), t: hk(2), a: [hk(3), hk(4)], s: String.from("wn") }; }
fn h2() [Hk; 2] { ret [hk(7), hk(8)]; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(1); }
fn main() void { const c = true; const l = [hk(1), hk(2)]; const n = (match c { true: l, _: h2() })[1].id; io.println("{n} {l[0].id}"); const f = (match c { false: l, _: h2() })[1].id; io.println("{f}"); }
""", '2 1\nfree 7 hook\nfree 8 hook\n8\nfree 1 hook\nfree 2 hook\n'),
    "arrays_built_by_arms_and_try": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Wn { h: Hk, t: Hk, a: [Hk; 2], s: String }
fn mwn() Wn { ret Wn { h: hk(1), t: hk(2), a: [hk(3), hk(4)], s: String.from("wn") }; }
fn h2() [Hk; 2] { ret [hk(7), hk(8)]; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(1); }
fn go(b: bool) Result[i64, String] { const c = true; ret Ok((match c { true: [hk(1), hk(2)], _: h2() })[er(b)? as usize].id + er(b)?); } fn main() void { io.println("{go(false).is_ok()}"); io.println("{go(true).is_ok()}"); }
""", 'free 1 hook\nfree 2 hook\ntrue\nfree 1 hook\nfree 2 hook\nfalse\n'),
    "arrays_built_by_arms_bound": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Wn { h: Hk, t: Hk, a: [Hk; 2], s: String }
fn mwn() Wn { ret Wn { h: hk(1), t: hk(2), a: [hk(3), hk(4)], s: String.from("wn") }; }
fn h2() [Hk; 2] { ret [hk(7), hk(8)]; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(1); }
fn main() void { const c = true; const a = match c { true: [hk(1), hk(2)], _: h2() }; io.println("{a[0].id}"); const s = (match c { true: [n5(), n5()], _: [n5(), n5()] })[0].len(); io.println("{s}"); }
""", '1\n4\nfree 1 hook\nfree 2 hook\n'),
    "copy_arrays_built_by_arms": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Wn { h: Hk, t: Hk, a: [Hk; 2], s: String }
fn mwn() Wn { ret Wn { h: hk(1), t: hk(2), a: [hk(3), hk(4)], s: String.from("wn") }; }
fn h2() [Hk; 2] { ret [hk(7), hk(8)]; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(1); }
fn main() void { const c = true; const p = [Pc { a: 1, b: 2 }, Pc { a: 3, b: 4 }]; const n = (match c { true: p, _: [Pc { a: 1, b: 2 }, Pc { a: 3, b: 4 }] })[1]; io.println("{n.a} {p[1].a}"); const k = (match c { false: p, _: [Pc { a: 5, b: 2 }, Pc { a: 6, b: 4 }] })[1].a; io.println("{k}"); const z = (match c { true: [1, 2], _: [3, 4] })[1]; io.println("{z}"); }
""", '3 3\n6\n2\n'),
    "element_assignments_to_mutable_places": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Wn { h: Hk, t: Hk, a: [Hk; 2], s: String }
fn mwn() Wn { ret Wn { h: hk(1), t: hk(2), a: [hk(3), hk(4)], s: String.from("wn") }; }
fn h2() [Hk; 2] { ret [hk(7), hk(8)]; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(1); }
fn f(a: [i64; 2]) i64 { a[0] = 9; ret a[0]; } fn main() void { var a = [1, 2]; a[1] = 7; for i : 0..2 { a[i] += 1; } var w = mnp(); w.f[0] = Pc { a: 3, b: 3 }; var n = [[1, 2], [3, 4]]; n[1][0] = 8; io.println("{f(a)} {a[0]} {a[1]} {w.f[0].a} {n[1][0]}"); const r = &a!; r[0] = 50; (*r)[1] = 51; io.println("{a[0]} {a[1]}"); }
""", '9 2 8 3 8\n50 51\n'),
    # Batch 14: an array used directly is destroyed once, by its use.
    "array_lengths_of_temporaries": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Wn { h: Hk, t: Hk, a: [Hk; 2], s: String }
fn mwn() Wn { ret Wn { h: hk(1), t: hk(2), a: [hk(3), hk(4)], s: String.from("wn") }; }
fn h2() [Hk; 2] { ret [hk(7), hk(8)]; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(1); }
fn main() void { const c = true; const n = [hk(1), hk(2)].len(); io.println("{n}"); const m = (match c { true: [hk(3), hk(4)], _: h2() }).len(); io.println("{m}"); const k = h2().len(); io.println("{k} {[hk(5), hk(6)][0].id} {h2()[1].id}"); }
""", 'free 1 hook\nfree 2 hook\n2\nfree 3 hook\nfree 4 hook\n2\nfree 7 hook\nfree 8 hook\nfree 6 hook\nfree 7 hook\n2 5 8\nfree 8 hook\nfree 5 hook\n'),
    "array_lengths_of_arms": ("""import std.io;
@derive(Copy) struct Pc { a: i64, b: i64 }
struct Sf { o: Option[Pc], a: [Option[Pc]; 2] }
struct Hk { s: String, id: i64 }
impl Hk { fn free(self: Hk) void { io.println("free {self.id} {self.s}"); } fn g(self: &Hk) &str { ret self.s.as_str(); } }
fn hk(n: i64) Hk { ret Hk { s: String.from("hook"), id: n }; }
struct Wo { o: Option[Hk], k: i64 }
fn mwo() Wo { ret Wo { o: Some(hk(1)), k: 2 }; }
struct Ws { o: Option[String], a: [Option[String]; 2], n: Inn }
struct Inn { o: Option[String] }
fn mws() Ws { ret Ws { o: Some(String.from("one")), a: [Some(String.from("a0")), None], n: Inn { o: Some(String.from("in")) } }; }
fn n5() String { ret String.from("none"); }
enum F { Y, N(String) }
impl F { fn nm(self: &F) i64 { ret match self { F.Y: 0, F.N(ref s): s.len() as i64 }; } }
fn take(f: F) i64 { ret f.nm(); }
struct Cp { p: Option[Pc], s: String }
impl Cp { fn free(self: Cp) void { io.println("free cp {self.s}"); } }
fn mcp() Cp { ret Cp { p: Some(Pc { a: 6, b: 7 }), s: String.from("cp") }; }
@derive(Copy) struct Pi { i: Pc, k: i64 } struct Hp { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] } impl Hp { fn free(self: Hp) void { io.println("free hp"); } }
struct Np { p: Pc, s: String, i: Pi, o: Option[i64], f: [Pc; 2], y: Array[Pc] }
fn ya() Array[Pc] { var y: Array[Pc] = Array.new(); y.push(Pc { a: 31, b: 1 }); ret y; }
fn mhp() Hp { ret Hp { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn mnp() Np { ret Np { p: Pc { a: 6, b: 7 }, s: String.from("s"), i: Pi { i: Pc { a: 11, b: 12 }, k: 13 }, o: Some(21), f: [Pc { a: 41, b: 1 }, Pc { a: 42, b: 1 }], y: ya() }; }
fn opi() Option[Pi] { ret Some(Pi { i: Pc { a: 11, b: 12 }, k: 13 }); }
fn pa(p: Pc) i64 { ret p.a; }
impl Hp { fn pr(self: &Hp) &Pc { ret &self.p; } fn gi(self: &Hp) &Pi { ret &self.i; } fn fi(self: &Hp) Option[&Pc] { ret Some(&self.p); } }
impl Np { fn pr(self: &Np) &Pc { ret &self.p; } fn gi(self: &Np) &Pi { ret &self.i; } fn fi(self: &Np) Option[&Pc] { ret Some(&self.p); } fn len(self: &Np) usize { ret self.s.len(); } }
fn idr(p: &Pc) &Pc { ret p; }
fn pi() Pi { ret Pi { i: Pc { a: 51, b: 52 }, k: 53 }; }
fn onp() Option[Np] { ret Some(mnp()); }
struct Wn { h: Hk, t: Hk, a: [Hk; 2], s: String }
fn mwn() Wn { ret Wn { h: hk(1), t: hk(2), a: [hk(3), hk(4)], s: String.from("wn") }; }
fn h2() [Hk; 2] { ret [hk(7), hk(8)]; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(1); }
fn main() void { const c = true; const n = (match mwn() { q: q.a }).len(); io.println("{n}"); const l = h2(); const m = (match c { true: l, _: [hk(3), hk(4)] }).len(); io.println("{m} {l.len()}"); const j = (match c { true: (match c { false: h2(), _: [hk(5), hk(6)] }), _: h2() })[0].id; io.println("{j}"); }
""", 'free 2 hook\nfree 1 hook\nfree 3 hook\nfree 4 hook\n2\n2 2\nfree 5 hook\nfree 6 hook\n5\nfree 7 hook\nfree 8 hook\n'),
    # Batch 15: false positives that are accepted now (plan C20hm, gn, hf, ir, it, iq).
    "alias_named_like_std_binder": ("""import std.io;
type T = i64;
fn main() void {
    var a: Array[i32] = Array.new();
    a.push(1);
    a.push(2);
    const x: T = 5;
    io.println("{a.len()} {a[1]} {x}");
}
""", '2 2 5\n'),
    "alias_named_like_method_binders": ("""import std.io;
type T = String;
type U = u8;
struct Bx[T] { v: T }
impl Bx[A] {
    fn make(v: A) Bx[A] { ret Bx { v: v }; }
    fn get(self: &Bx[A]) &A { ret &self.v; }
}
trait Conv[T] { fn conv(self: &Self) T; fn other[U](self: &Self, u: U) U; }
impl Conv[i32] for i64 { fn conv(self: &i64) i32 { ret (*self) as i32; } fn other[U](self: &i64, u: U) U { ret u; } }
fn id[T](v: T) T { ret v; }
fn dflt[T: Display](v: T) String { const s: String = v.to_string(); ret s; }
fn main() void {
    const b = Bx.make(7);
    const g = b.get();
    const s: T = String.from("alias");
    const n: i64 = 9;
    const u: U = 200;
    io.println("{*g} {s} {id(3)} {n.conv()} {n.other(4)} {dflt(12)} {u}");
}
""", '7 alias 3 9 4 12 200\n'),
    "aliases_named_k_v_e": ("""import std.io;
import std.collections.HashMap;
type K = i64;
type V = String;
type E = u8;
type T = E;
fn mk(ok: bool) Result[i32, String] { if ok { ret Ok(1); } ret Err(String.from("bad")); }
fn main() void {
    var m: HashMap[i32, i32] = HashMap.new();
    m.insert(1, 2);
    const k: K = 3;
    const v: V = String.from("v");
    const e: T = 4;
    match mk(false) { Ok(n): io.println("{n}"), Err(t): io.println("{t}") };
    io.println("{m.len()} {k} {v} {e}");
}
""", 'bad\n1 3 v 4\n'),
    "alias_beside_same_named_binder": ("""import std.io;
type R = i64;
type T = str;
struct B[T] { v: T }
impl B[T] { fn g(self: &B[T]) &T { ret &self.v; } }
fn main() void { const b = B { v: 3 }; const x: T = "q"; const r: R = 1; const o: Result[i64, String] = Ok(5); io.println("{} {x} {r} {}", b.g(), o.unwrap()); var m: Array[String] = Array.new(); m.push(String.from("z")); for s : m { io.println(s.as_str()); } }
""", '3 q 1 5\nz\n'),
    "alias_as_impl_argument": ("""import std.io;
type T = i64;
struct Q[A] { v: A }
impl Q[T] { fn only(self: &Q[T]) i64 { ret self.v; } }

fn main() void { const q = Q { v: 5 as i64 }; io.println("{q.only()}"); const p: T = 3; io.println("{p}"); }
""", '5\n3\n'),
    "alias_beside_derives": ("""import std.io;
import std.codec;
type T = i64;
type E = String;
@derive(Serialize) struct S[T: Serialize] { t: T, o: Option[T] }
@derive(Serialize, Deserialize) struct P { t: T, e: E, a: Array[T] }
fn main() void {
    const s = S { t: 4, o: Some(5) };
    io.println("{}", s.to_json().unwrap());
    const p = P.from_json("{{\\"t\\":3,\\"e\\":\\"q\\",\\"a\\":[1,2]}}").unwrap();
    io.println("{p.t} {p.e} {p.a.len()}");
}
""", '{"t":4,"o":5}\n3 q 2\n'),
    "closure_float_literal_results": ("""import std.io;
fn ap(f: fn(i64) f64) f64 { ret f(2); }
fn app[T](f: fn(i64) T) T { ret f(2); }
struct H { f: fn(i64) f64 }
fn mk() fn(i64) f64 { ret |n| 4; }
fn main() void {
    const f: fn(i64) f64 = |n| 1;
    io.println("{f(1)}");
    const g: fn(i64) f64 = |n| if n > 1 { 2 } else { 3 };
    io.println("{g(1)}");
    io.println("{ap(|n| 5)} {mk()(1)}");
    const h = H { f: |n| 6 };
    io.println("{(h.f)(1)}");
    const k: fn(i64) [f64; 2] = |n| [7, 8];
    io.println("{k(1)[1]}");
    const m: fn(i64) f64 = |n| match n { 1: 8, _: 9 };
    io.println("{m(1)}");
    const q: fn(i64) f32 = |n| -10;
    io.println("{q(1)} {app[f64](|n| 11)}");
}
""", '1\n3\n5 4\n6\n8\n8\n-10 11\n'),
    "closure_literal_array_results": ("""import std.io;
struct H { f: fn(i64) f64 }
fn app[T](f: fn(i64) T) T { ret f(2); }
fn main() void {
    const a: fn() f32 = || 1.5; const b: fn() u8 = || if true { 200 } else { 3 };
    const c: fn(i64) [[f64; 2]; 1] = |n| [[1, 2.5]]; const d: fn() [u8; 2] = || [1, 255];
    const e: fn(bool) f64 = |t| if t { 1 } else { 2.5 };
    io.println("{a()} {b()} {c(1)[0][0]} {c(1)[0][1]} {d()[1]} {e(true)} {e(false)}");
    io.println("{app(|n| 3)} {app[u64](|n| 3)}");
}
""", '1.5 200 1 2.5 255 1 2.5\n3 3\n'),
    "display_method_arguments": ("""import std.io;
struct L { k: i64 }
impl L {
    fn cnt(self: &L, t: str, ...xs: Display) usize { ret xs.len(); }
    fn sh(self: &L, t: str, ...xs: Display) void { io.println(t, ...xs); }
    fn vd(self: &L, t: str, ...xs: Display) void { self.sh(t, ...xs); }
    fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
}
fn main() void {
    const l = L { k: 1 }; const c = true;
    const n = l.cnt("{}", if c { 1 } else { 2 }); io.println("{n}");
    l.sh("{}", if c { 1 } else { 2 });
    l.vd("{} {}", 3, "x");
    io.println(L.mk("{}-{}", 9, 1).as_str());
    io.println(L.mk("{l.k}-{}", 9).as_str());
    io.println(L.mk("plain").as_str());
}
""", '1\n1\n3 x\n9-1\n1-9\nplain\n'),
    "display_forwarding_and_static": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
struct L { k: i64 }
impl L {
    fn sum(self: &L, ...xs: i64) i64 { var n = self.k; for x : xs { n += x; } ret n; }
    fn fwd(self: &L, ...xs: i64) i64 { ret self.sum(...xs); }
    fn all(self: &L, ...xs: Display) usize { ret xs.len(); }
    fn alf(self: &L, ...xs: Display) usize { ret self.all(...xs); }
    fn st(...xs: i64) i64 { var n: i64 = 0; for x : xs { n += x; } ret n; }
    fn sf(...xs: i64) i64 { ret L.st(...xs); }
    fn own(self: &L, ...xs: Hk) usize { ret xs.len(); }
    fn owf(self: &L, ...xs: Hk) usize { ret self.own(...xs); }
    fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
    fn mf(t: str, ...xs: Display) String { ret L.mk(t, ...xs); }
}
struct G[T] { v: T }
impl G[T] { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
  fn say(self: &G[T], t: str, n: T, ...xs: Display) void { io.println(t, ...xs); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn main() void {
    const l = L { k: 1 };
    io.println("{l.fwd(1, 2, 3)} {l.alf(1, true, 2.5)} {L.sf(4, 5)}");
    const n = l.owf(hk("a"), hk("b")); io.println("{n}");
    const h = hk("c");
    io.println(L.mf("{}|{}|{h}", h, hk("tmp")).as_str());
    io.println(L.mk("{{}} {l.k:x}", 1).as_str());
    io.println(L.mk("{{plain}}").as_str());
    const g = G { v: 3 as i64 };
    g.say("{} {}", 4, h, if g.v > 2 { "big" } else { "small" });
    const t = String.from("rt {{}}"); io.println(L.mk(t.as_str(), 5).as_str());
}
""", '7 3 9\nfree\nfree\n2\n<c>|<tmp>|<c>\nfree\n{} 1\n{plain}\n<c> big\nrt 5\nfree\n'),
    "static_display_moves_fixed": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
 fn ow(t: str, h: Hk, ...xs: Display) String { ret format(t, ...xs); }
 fn mu(t: str, n: &i64!, ...xs: Display) void { *n += 1; }
 fn pk(t: str, ...xs: Display) usize { ret xs.len(); } }
struct E { h: Hk }
impl E { fn eat(self: E, ...xs: Display) usize { ret xs.len(); } fn see(self: &E, ...xs: Display) usize { ret xs.len(); } }
fn main() void { const h = hk("a"); io.println(L.ow("{}", h, 5).as_str()); io.println("end"); }
""", 'free a\n5\nend\n'),
    "static_display_reads_values": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
 fn ow(t: str, h: Hk, ...xs: Display) String { ret format(t, ...xs); }
 fn mu(t: str, n: &i64!, ...xs: Display) void { *n += 1; }
 fn pk(t: str, ...xs: Display) usize { ret xs.len(); } }
struct E { h: Hk }
impl E { fn eat(self: E, ...xs: Display) usize { ret xs.len(); } fn see(self: &E, ...xs: Display) usize { ret xs.len(); } }
fn main() void { const h = hk("a"); const g = hk("g"); io.println(L.ow("{h} {}", g, h).as_str()); io.println("{h}"); }
""", 'free g\n<a> <a>\n<a>\nfree a\n'),
    "static_display_exclusive_fixed": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
 fn ow(t: str, h: Hk, ...xs: Display) String { ret format(t, ...xs); }
 fn mu(t: str, n: &i64!, ...xs: Display) void { *n += 1; }
 fn pk(t: str, ...xs: Display) usize { ret xs.len(); } }
struct E { h: Hk }
impl E { fn eat(self: E, ...xs: Display) usize { ret xs.len(); } fn see(self: &E, ...xs: Display) usize { ret xs.len(); } }
fn main() void { var n: i64 = 1; L.mu("{}", &n!, n); L.mu("x", &n!); io.println("{n}"); }
""", '3\n'),
    "qualified_display_receivers": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
 fn ow(t: str, h: Hk, ...xs: Display) String { ret format(t, ...xs); }
 fn mu(t: str, n: &i64!, ...xs: Display) void { *n += 1; }
 fn pk(t: str, ...xs: Display) usize { ret xs.len(); } }
struct E { h: Hk }
impl E { fn eat(self: E, ...xs: Display) usize { ret xs.len(); } fn see(self: &E, ...xs: Display) usize { ret xs.len(); } }
fn main() void { const e = E { h: hk("e") }; io.println("{E.see(&e, 1, e.h)}"); io.println("{E.eat(e, 2, 3)}"); io.println("end"); }
""", '2\nfree e\n2\nend\n'),
    "static_display_temporaries": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
 fn ow(t: str, h: Hk, ...xs: Display) String { ret format(t, ...xs); }
 fn mu(t: str, n: &i64!, ...xs: Display) void { *n += 1; }
 fn pk(t: str, ...xs: Display) usize { ret xs.len(); } }
struct E { h: Hk }
impl E { fn eat(self: E, ...xs: Display) usize { ret xs.len(); } fn see(self: &E, ...xs: Display) usize { ret xs.len(); } }
fn main() void { const h = hk("a"); io.println(L.mk(t="{{}}").as_str()); const n = L.pk("{h}", h, hk("t")); io.println("{n}"); }
""", '{}\nfree t\n3\nfree a\n'),
    "static_display_text_before_move": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
fn ts(s: String) i64 { ret 1; }
fn clr(s: &String!) i64 { s.clear(); s.push_str("zzzzzzzz"); ret 1; }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); } fn im(self: &L, t: str, ...xs: Display) String { ret format(t, ...xs); } }
fn main() void { const l = L { k: 1 }; const h = hk("a"); const r_ = L.mk("{} {}", h, take(h)); io.println("{r_}"); }
""", 'free a\n<a> 1\n'),
    "dyn_display_values": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mk(n: i64) dyn Display { ret hk("dyn"); }
fn sh(d: &dyn Display) void { io.println("{d}"); io.println("{}", d); }
fn main() void {
    const d: dyn Display = hk("a");
    io.println("{d}");
    io.println("{} {}", d, 1);
    sh(&d);
    io.println("{mk(1)}");
    var a: Array[dyn Display] = Array.new(); a.push(hk("e"));
    io.println("{a.get_ref(0)}");
    const s = format("{}", d); io.println("{s}");
    for x : a { io.println("{x}"); }
}
""", '<a>\n<a> 1\n<a>\n<a>\n<dyn>\nfree dyn\n<e>\n<a>\n<e>\nfree e\nfree a\n'),
    "dyn_display_early_return": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn fl(b: bool) Result[i64, String] { if b { ret Err(String.from("no")); } ret Ok(1); }
fn q(d: &dyn Display) Result[i64, String] { io.println("{} {}", d, fl(true)?); ret Ok(1); }
struct H { d: dyn Display }
fn main() void {
    const d: dyn Display = hk("a");
    const h = H { d: hk("f") };
    io.println("{h.d} {}", h.d);
    match q(&d) { Ok(v): io.println("{v}"), Err(e): io.println("{e}") };
    const o: Option[dyn Display] = Some(hk("o"));
    match o { Some(x): io.println("{x}"), None: io.println("none") };
}
""", '<f> <f>\nno\n<o>\nfree o\nfree f\nfree a\n'),
    "dereferenced_places": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct N { h: Hk, k: i64, a: Array[i64] }
fn f(r: &N!) void { (*r).h = hk("new"); (*r).k = 5; (*r).k += 1; (*r).a[0] = 9; (*r).a.push(4); (*r).h.s = String.from("in"); }
fn g(r: &N) i64 { ret (*r).k + (*r).a[0] + (*r).h.s.len() as i64; }
fn main() void { var n = N { h: hk("old"), k: 1, a: Array.new() }; n.a.push(3); f(&n!); io.println("{n.h.s} {n.k} {n.a[0]} {n.a.len()} {g(&n)}"); }
""", 'free old\nin 6 9 2 17\nfree in\n'),
    "dereferenced_bound_calls": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn f[T: Sh](r: &T!) i64 { (*r).up(); ret (*r).sh(); }
fn d(r: &dyn Sh) i64 { ret (*r).sh(); }
fn main() void { var n = nn(); const x = f(&n!); io.println("{x} {d(&n)}"); }
""", '2 2\nfree old\n'),
    "dereferenced_call_results": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn main() void { var n = nn(); (*pk(&n!)).k = 7; (*pk(&n!)).h = hk("x"); (*(&n!)).q[1] = 4; const r = &n!; ((*r)).q[0] = 3; io.println("{n.k} {n.h.s} {n.q[0]} {n.q[1]}"); }
""", 'free old\n7 x 3 4\nfree x\n'),
    "dereferenced_nested_places": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
struct O { n: N }
fn g(o: &O!) void { const p = &(*o).n!; (*p).k = 8; (*o).n.a.push(5); (*o).n.a.push((*o).n.a.len() as i64); }
fn main() void { var o = O { n: nn() }; g(&o!); io.println("{o.n.k} {o.n.a[1]}"); }
""", '8 1\nfree old\n'),
    "dereferenced_containers": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn e(r: &Array[Hk]) usize { ret (*r).len() + (*r).get_ref(0).len(); }
fn t(s: &String!) usize { (*s).push_str("yy"); ret (*s).len(); }
fn main() void { var a: Array[Hk] = Array.new(); a.push(hk("abc")); var s = String.from("a"); const x = e(&a); const y = t(&s!); io.println("{x} {y}"); }
""", '4 3\nfree abc\n'),
    "dereferenced_in_closures": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn main() void { var n = nn(); const g: fn(&N) i64 = |r| (*r).k + 1; io.println("{g(&n)}"); const u: fn(&N!) void = |r| (*r).k = 9; u(&n!); io.println("{n.k}"); }
""", '2\n9\nfree old\n'),
    "bound_index_of_type_parameter": ("""import std.io;
fn at[C: Index[usize, i64], I](c: C, i: I) i64 { ret c[i]; }
fn ky[K, C: Index[K, i64]](c: C, k: K) i64 { ret c[k]; }
struct W { q: Array[i64] }
impl Index[usize, i64] for W { fn index(self: &W, i: usize) i64 { ret self.q[i]; } }
fn mk() W { var q: Array[i64] = Array.new(); q.push(4); q.push(6); ret W { q: q }; }
fn main() void { io.println("{at(mk(), 1)}"); const u: u8 = 0; const l: i64 = 1; const z: usize = 1; io.println("{at(mk(), u)} {at(mk(), l)} {at(mk(), z)}"); io.println("{ky(mk(), z)}"); }
""", '6\n4 6 6\n6\n'),
    # Batch 16: false positives that are accepted now (plan C20hn, ha, gh, iv, is, fu) and the batch 15 review.
    "argument_typed_by_result": ("""import std.io;
fn f(r: &String) &String { ret Option.Some(r).unwrap(); }
fn g(x: i32) i64 { ret Option.Some(x).unwrap() as i64; }
fn main() void { const s = String.from("hn"); io.println("{f(&s)} {g(3)}"); }
""", 'hn 3\n'),
    "nested_generic_arguments_from_result": ("""import std.io;
struct Bx[T] { v: T }
impl Bx[T] { fn mk(v: T) Bx[T] { ret Bx { v: v }; } fn get(self: &Bx[T]) &T { ret &self.v; } }
fn wrap[T](x: T) Bx[T] { ret Bx { v: x }; }
fn size[T](x: Option[T]) i64 { ret match x { Some(v): 1, None: 0 }; }
fn opt[T](x: T) Option[T] { ret Some(x); }
fn a(r: &str) Option[i64] { ret Some(size(Option.Some(r))); }
fn b(r: &str) Option[i64] { ret if Option.Some(r).is_some() { Some(1) } else { None }; }
fn c(r: str) Option[i64] { ret opt(size(Some(r))); }
fn d(r: str) Option[i64] { ret Some(Some(r).unwrap().len() as i64); }
fn e(r: str) Option[i64] { const n = Some(r); ret Some(size(n)); }
fn f(r: str) Bx[i64] { ret Bx.mk(*Bx.mk(size(Some(r))).get()); }
fn g(r: str) Result[i64, str] { ret Ok(size(Some(r))); }
fn h(r: str) i64 { ret Some(Some(r)).unwrap().unwrap().len() as i64; }
fn main() void {
    const s = "abc";
    io.println("{a(&s).unwrap()} {b(&s).unwrap()} {c(s).unwrap()} {d(s).unwrap()} {e(s).unwrap()} {f(s).v} {g(s).unwrap()} {h(s)}");
}
""", '1 1 1 3 1 1 1 3\n'),
    "generic_receivers_from_result": ("""import std.io;
struct Bx[T] { v: T }
impl Bx[T] { fn mk(v: T) Bx[T] { ret Bx { v: v }; } fn get(self: &Bx[T]) &T { ret &self.v; } fn into(self: Bx[T]) T { ret self.v; } }
fn id[T](x: T) T { ret x; }
fn a() Array[i64] { ret id(Array.new()); }
fn b() Array[i64] { ret [Array.new()][0]; }
fn c() Array[i64] { ret Some(Array.new()).unwrap(); }
fn d() Option[Array[i64]] { const x: Option[Array[i64]] = Some(id(Array.new())); ret Some(Some(Array.new()).unwrap()); }
fn e() Result[Array[i64], str] { const x: Array[i64] = Bx.mk(Array.new()).into(); ret Ok(x); }
fn f() Array[i64] { ret Bx { v: Array.new() }.into(); }
fn g() Option[i64] { ret id(None); }
fn h() Option[i64] { ret id(id(Option.None)); }
fn main() void {
    io.println("{a().len()} {c().len()} {d().unwrap().len()} {e().unwrap().len()} {f().len()} {g().is_none()} {h().is_none()}");
}
""", '0 0 0 0 0 true true\n'),
    "literals_in_open_parameters": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { a: i64 }
impl Val for K { fn v(self: &K) i64 { ret self.a; } }
fn id[T](x: T) T { ret x; }
fn a(x: i32) i64 { ret Option.Some(x).unwrap(); }
fn b(x: u8) i64 { ret Some(x).unwrap(); }
fn c() f64 { ret Option.Some(1).unwrap(); }
fn d() dyn Val { ret Option.Some(K { a: 3 }).unwrap(); }
fn e() dyn Val { ret Some(K { a: 4 }).unwrap(); }
fn f() dyn Val { ret id(K { a: 5 }); }
fn g(x: i32) i64 { ret id(Option.Some(x)).unwrap_or(4); }
fn h(x: i32) Option[i64] { ret id(Some(x as i64)); }
fn main() void {
    io.println("{a(1)} {b(200)} {c()} {d().v()} {e().v()} {f().v()} {g(3)} {h(6).unwrap()}");
}
""", '1 200 1 3 4 5 3 6\n'),
    "bare_none_argument": ("""import std.io;
fn id[T](x: T) T { ret x; }
fn g() Option[i64] { ret id(None); }
fn main() void { io.println("{g().is_none()}"); }
""", 'true\n'),
    "open_payloads_from_result": ("""import std.io;
fn a(r: str) Option[i64] { ret Some(4 + Option.Some(r).unwrap().len() as i64); }
fn b(r: str) Option[i64] { ret Some([Option.Some(r)][0].unwrap().len() as i64); }
fn c(r: str) Option[Option[i64]] { ret Option.Some(Option.Some(Option.Some(r).unwrap().len() as i64)); }
fn d(r: str) str { ret Option.Some(Option.Some(r)).unwrap().unwrap(); }
fn main() void { const s = "x"; io.println("{a(s).unwrap()} {b(s).unwrap()} {c(s).unwrap().unwrap()} {d(s)}"); }
""", '5 1 1 x\n'),
    "receiver_behind_two_references": ("""import std.io;
struct Q[T] { v: T }
impl Q[T] { fn plain(self: &Q[T]) i64 { ret 7; } fn get(self: &Q[T]) &T { ret &self.v; } }
fn main() void {
    const q = Q { v: 3 as i32 };
    const rq = &q;
    const rrq = &rq;
    io.println("{rq.plain()} {rrq.plain()} {*rrq.get()}");
}
""", '7 7 3\n'),
    "receivers_behind_several_references": ("""import std.io;
struct P { s: String }
impl P { fn len(self: &P) i64 { ret self.s.len() as i64; } fn add(self: &P!) void { self.s.push_str("!"); } fn s(self: &P) &String { ret &self.s; } }
struct Q[T] { v: T, n: i64 }
impl Q[T] {
    fn plain(self: &Q[T]) i64 { ret self.n; }
    fn get(self: &Q[T]) &T { ret &self.v; }
    fn bump(self: &Q[T]!) void { self.n += 1; }
    fn with[U](self: &Q[T], u: U) U { ret u; }
}
fn deep(r: &&&Q[String]) i64 { ret r.plain() + r.get().len() as i64; }
fn ex(r: &&Q[String]!) i64 { ret r.plain() * 10; }
fn g[T](r: &&Q[T]) &T { ret r.get(); }
fn main() void {
    var p = P { s: String.from("ab") };
    const rp = &p; const rrp = &rp; const r3 = &rrp;
    io.println("{rrp.len()} {r3.len()} {rrp.s()}");
    var q = Q { v: String.from("abc"), n: 4 };
    if true { const e = &q!; e.bump(); const re = &e; io.println("{ex(re)}"); }
    const a = &q; const b = &a;
    io.println("{deep(&b)} {g(b)} {b.with(7)}");
    const arr = [&q, &q];
    for x : arr { io.println("{x.plain()}"); }
}
""", '2 2 ab\n50\n8 abc 7\n5\n5\n'),
    "mixed_trait_object_arms": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { a: i64 }
struct M { b: i64 }
impl Val for K { fn v(self: &K) i64 { ret self.a; } }
impl Val for M { fn v(self: &M) i64 { ret self.b * 10; } }
fn pick(c: bool, x: dyn Val) dyn Val { ret if c { K { a: 5 } } else { x }; }
fn main() void {
    const x: dyn Val = M { b: 2 };
    const d: [dyn Val; 2] = [K { a: 1 }, x];
    const e: [dyn Val; 2] = [K { a: 3 }, M { b: 4 }];
    io.println("{d[0].v()} {d[1].v()} {e[0].v()} {e[1].v()}");
    io.println("{pick(true, M { b: 6 }).v()} {pick(false, M { b: 6 }).v()}");
}
""", '1 20 3 40\n5 60\n'),
    "mixed_trait_object_places": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { a: i64 }
struct S { s: String }
struct H { s: String }
impl H { fn free(self: H) void { io.println("free {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret self.a; } }
impl Val for S { fn v(self: &S) i64 { ret self.s.len() as i64; } }
impl Val for H { fn v(self: &H) i64 { ret 100 + self.s.len() as i64; } }
enum E { A, B(String), C }
fn mk(e: E, x: dyn Val) dyn Val {
    ret match e { A: K { a: 1 }, B(s): S { s: s }, C: x };
}
fn three(n: i64) dyn Val {
    ret if n == 0 { K { a: 7 } } else if n == 1 { S { s: String.from("abcd") } } else if n == 2 { panic("no") } else { H { s: "h{n}" } };
}
fn named(c: bool) dyn Val {
    const k = K { a: 8 }; const h = H { s: String.from("named") };
    ret if c { k } else { h };
}
fn sum(a: [dyn Val; 3]) i64 { ret a[0].v() + a[1].v() + a[2].v(); }
struct Holder { d: dyn Val, ds: [dyn Val; 2] }
fn main() void {
    const p = mk(E.A, K { a: 9 }); const q = mk(E.B(String.from("xyz")), K { a: 9 }); const r = mk(E.C, H { s: String.from("q") });
    io.println("{p.v()} {q.v()} {r.v()}");
    io.println("{three(0).v()} {three(1).v()} {three(3).v()}");
    io.println("{named(true).v()}");
    io.println("{named(false).v()}");
    const u = sum([K { a: 1 }, S { s: String.from("ab") }, H { s: String.from("arr") }]);
    io.println("{u}");
    const h = Holder { d: if named(true).v() == 8 { K { a: 3 } } else { S { s: String.from("d") } }, ds: [S { s: String.from("e") }, K { a: 5 }] };
    io.println("{h.d.v()} {h.ds[0].v()} {h.ds[1].v()}");
    const nested: [[dyn Val; 1]; 2] = [[K { a: 6 }], [H { s: String.from("n") }]];
    io.println("{nested[0][0].v()} {nested[1][0].v()}");
    var o: Option[dyn Val] = Some(if h.d.v() == 3 { H { s: String.from("o") } } else { K { a: 1 } });
    io.println("{o.unwrap().v()}");
    var a: dyn Val = K { a: 0 };
    a = if h.d.v() == 3 { H { s: String.from("as") } } else { K { a: 1 } };
    io.println("{a.v()}");
}
""", '1 3 101\n7 4 102\nfree h3\nfree named\n8\n105\nfree named\nfree arr\n106\nfree named\n3 1 5\n6 101\n101\nfree o\n102\nfree as\nfree n\nfree q\n'),
    "trait_objects_from_any_order": ("""import std.io;
trait Val { fn get(self: &Self) i64; }
struct K { a: i64 }
struct M { b: i64 }
impl Val for K { fn get(self: &K) i64 { ret self.a; } }
impl Val for M { fn get(self: &M) i64 { ret self.b; } }
fn sum(d: [dyn Val; 2]) i64 { ret d[0].get() + d[1].get(); }
fn pick(c: bool) dyn Val { ret if c { K { a: 1 } } else { M { b: 2 } }; }
fn main() void {
    const x: dyn Val = K { a: 7 };
    const d: [dyn Val; 2] = [K { a: 2 }, x];
    const e: [dyn Val; 2] = [K { a: 2 }, M { b: 3 }];
    const f: dyn Val = if d[0].get() > 1 { M { b: 9 } } else { K { a: 1 } };
    io.println("{d[0].get()} {d[1].get()} {e[1].get()} {f.get()} {sum([M { b: 4 }, K { a: 5 }])} {pick(true).get()} {pick(false).get()}");
}
""", '2 7 3 9 9 1 2\n'),
    "identity_cast_moves": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct Q { h: Hk, k: i64 }
fn mk() Q { ret Q { h: Hk { s: String.from("a") }, k: 1 }; }
fn main() void {
    const h = match mk() { q: q.h as Hk };
    io.println("{h.s}");
    const g = mk().h as Hk;
    io.println("{g.s}");
}
""", 'a\na\nfree a\nfree a\n'),
    "identity_casts_of_places": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct Q { h: Hk, k: i64 }
type HA = Hk;
fn mk(t: str) Q { ret Q { h: Hk { s: String.from(t) }, k: 1 }; }
fn g[T](x: T) T { ret x as T; }
fn eat(h: Hk) i64 { ret h.s.len() as i64; }
fn main() void {
    const a = match mk("a") { q: q.h as Hk };
    const b = match mk("bb") { q: q.h as HA };
    const c = if a.s.len() == 1 { mk("c").h as Hk } else { mk("d").h };
    const d = g(mk("dd").h);
    const e = (d as Hk) as HA;
    const n = eat(mk("zzz").h as Hk);
    io.println("{a.s} {b.s} {c.s} {e.s} {n}");
    const o = Some(mk("opt").h) as Option[Hk];
    io.println("{o.unwrap().s}");
    const s = String.from("text") as String;
    io.println("{s} {(s as String).len()}");
}
""", 'free zzz\na bb c dd 3\nopt\nfree opt\ntext 4\nfree dd\nfree c\nfree bb\nfree a\n'),
    "identity_cast_of_a_field": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct Q { h: Hk, k: i64 }
fn mk() Q { ret Q { h: Hk { s: String.from("a") }, k: 1 }; }
fn main() void {
    const h = match mk() { q: (q.h) };
    io.println("{h.s}");
    const g = mk().h;
    io.println("{g.s}");
}
""", 'a\na\nfree a\nfree a\n'),
    "arm_binding_parts_move": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct In { h: Hk, t: String }
struct Q { i: In, k: i64 }
fn mk(t: str) Q { ret Q { i: In { h: Hk { s: String.from(t) }, t: String.from("t") }, k: 1 }; }
fn main() void {
    const a = match mk("a") { q: (q.i).h };
    const b = match mk("b") { q: ((q.i).h) };
    const q = mk("c");
    const c = (q.i).h;
    const d = (q.i.t);
    io.println("{a.s} {b.s} {c.s} {d} {q.k}");
}
""", 'a b c t 1\nfree c\nfree b\nfree a\n'),
    "identity_cast_through_alias": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct Q { h: Hk, k: i64 }
fn mk(t: str) Q { ret Q { h: Hk { s: String.from(t) }, k: 1 }; }
fn main() void {
    const a = match mk("a") { q: q.h };
    io.println("{a.s}");
}
""", 'a\nfree a\n'),
    "closure_returns_indexed_value": ("""import std.io;
struct E { s: String }
struct W { q: Array[i64] }
impl Index[usize, E] for W { fn index(self: &W, i: usize) E { ret E { s: "e{self.q.get(i)}" }; } }
struct O { q: W }
fn main() void {
    var a: Array[i64] = Array.new();
    a.push(4); a.push(5);
    const w = O { q: W { q: a } };
    const f: fn() E = || w.q[1];
    const e = f();
    io.println("{e.s}");
}
""", 'e5\n'),
    "function_returns_indexed_value": ("""import std.io;
struct E { s: String }
struct W { q: Array[i64] }
impl Index[usize, E] for W { fn index(self: &W, i: usize) E { ret E { s: "e{self.q.get(i)}" }; } }
impl W { fn at(self: &W, i: usize) E { ret E { s: "e{self.q.get(i)}" }; } }
struct O { q: W }
fn mk() O { var a: Array[i64] = Array.new(); a.push(4); a.push(5); ret O { q: W { q: a } }; }
fn f1() E { const w = mk(); ret w.q[1]; }
fn main() void {
    var w = mk();
    const e = w.q[0];
    w = mk();
    io.println("{e.s} {f1().s}");
    const g: fn() E = || w.q.at(1);
    io.println("{g().s}");
}
""", 'e4 e5\ne5\n'),
    "inference_through_alias_and_module": ("""import std.io;
import std.collections;
type Pair = [i64; 2];
type OI = Option[i64];
fn first[T](p: [T; 2]) T { ret p[0]; }
fn un[T](o: Option[T]) T { ret o.unwrap(); }
fn main() void {
    const p: Pair = [3, 4];
    const q: OI = Some(5);
    var m: collections.HashMap[i64, i64] = collections.HashMap.new();
    m.insert(1, 2);
    io.println("{first(p)} {un(q)} {m.len()}");
}
""", '3 5 1\n'),
    "inference_through_nested_aliases": ("""import std.io;
import std.collections.HashMap;
type Pair = [i64; 2];
type OI = Option[i64];
type SM = HashMap[str, i64];
type AI = Array[i64];
type PP = Pair;
type RP = &Pair;
type OP = Option[Pair];
type Num = i64;
struct Bx[T] { v: T }
impl Bx[T] { fn of(o: Option[T]) Bx[T] { ret Bx { v: o.unwrap() }; } fn put(self: &Bx[T]!, v: T) void { self.v = v; } fn both[U](self: &Bx[T], u: Option[U]) U { ret u.unwrap(); } }
type BN = Bx[Num];
fn first[T](p: [T; 2]) T { ret p[0]; }
fn un[T](o: Option[T]) T { ret o.unwrap(); }
fn fr[T](p: &[T; 2]) i64 { ret 2; }
fn len[T](a: &Array[T]) i64 { ret a.len() as i64; }
fn msz[K, V](m: &HashMap[K, V]) i64 { ret m.len() as i64; }
fn bv[T: Copy](b: &Bx[T]) T { ret b.v; }
fn main() void {
    const p: PP = [3, 4];
    const q: OI = Some(5);
    const r: RP = &p;
    const op: OP = Some([8, 9]);
    var a: AI = Array.new(); a.push(1);
    var m: SM = HashMap.new(); m.insert("k", 1);
    const o2: OI = Some(6);
    const b = Bx.of(o2);
    const n: Num = 7;
    var bn: BN = Bx { v: n };
    bn.put(n + 1);
    const o3: OI = Some(11);
    io.println("{first(p)} {un(q)} {fr(r)} {fr(&p)} {first(un(op))} {len(&a)} {msz(&m)} {b.v} {bv(&bn)} {bn.both(o3)}");
}
""", '3 5 2 2 8 1 1 6 8 11\n'),
    "qualified_call_from_declared_type": ("""import std.io;
import std.collections;
type MI = collections.HashMap[str, i64];
struct S { m: collections.HashMap[i64, str] }
fn mk() collections.HashMap[i64, i64] { ret collections.HashMap.new(); }
fn n(m: &collections.HashMap[i64, i64]) usize { ret m.len(); }
fn main() void {
    var m: collections.HashMap[i64, i64] = collections.HashMap.new();
    m.insert(1, 2);
    var a: MI = collections.HashMap.new();
    a.insert("x", 1); a.insert("y", 2);
    var s = S { m: collections.HashMap.new() };
    s.m.insert(3, "t");
    var k = mk();
    k.insert(9, 9);
    m = collections.HashMap.new();
    io.println("{m.len()} {a.len()} {s.m.len()} {k.len()} {n(&k)}");
}
""", '0 2 1 1 1\n'),
    "qualified_display_early_return": ("""import std.io;
struct L { k: i64 }
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret String.from(self.s.as_str()); } }
type LA = L;
impl L {
    fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
    fn own(t: str, h: Hk, ...xs: Display) String { ret format(t, ...xs); }
    fn im(self: &L, t: str, ...xs: Display) String { ret format(t, ...xs); }
    fn eat(self: L, t: str, ...xs: Display) String { ret format(t, ...xs); }
}
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn er(b: bool) Option[i64] { ret if b { None } else { Some(4) }; }
fn a(b: bool) Option[i64] { const s = L.mk("{} {}", hk("a"), er(b)?); io.println(s.as_str()); ret Some(1); }
fn c(b: bool) Option[i64] { const s = LA.own("{} {}", hk("o"), hk("c"), er(b)?); io.println(s.as_str()); ret Some(1); }
fn d(l: &L, b: bool) Option[i64] { const s = l.im("{} {}", hk("d"), er(b)?); io.println(s.as_str()); ret Some(1); }
fn e(b: bool) Option[i64] { const s = L { k: 1 }.eat("{} {}", hk("e"), er(b)?); io.println(s.as_str()); ret Some(1); }
fn f(b: bool) Option[i64] { const s = format("{} {}", hk("f"), er(b)?); io.println(s.as_str()); ret Some(1); }
fn main() void {
    const l = L { k: 2 };
    for b : [false, true] {
        io.println("{a(b).is_some()} {c(b).is_some()} {d(&l, b).is_some()} {e(b).is_some()} {f(b).is_some()}");
    }
}
""", 'free a\na 4\nfree o\nfree c\nc 4\nfree d\nd 4\nfree e\ne 4\nfree f\nf 4\ntrue true true true true\nfree a\nfree c\nfree o\nfree d\nfree e\nfree f\nfalse false false false false\n'),
    "static_display_forms_early_return": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(1); }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
 fn ow(t: str, h: Hk, ...xs: Display) String { ret format(t, ...xs); }
 fn mu(t: str, n: &i64!, ...xs: Display) i64 { *n += 1; ret *n; }
 fn vw(t: str, s: &String, ...xs: Display) str { ret s.as_str(); }
 fn pk(t: str, ...xs: Display) usize { ret xs.len(); }
 fn dl(...xs: Display) usize { ret xs.len(); }
 fn im(self: &L, t: str, ...xs: Display) String { ret format(t, ...xs); }
 fn sw(self: L, t: str, ...xs: Display) String { ret format(t, ...xs); } }
struct E { h: Hk }
impl E { fn eat(self: E, ...xs: Display) usize { ret xs.len(); } fn see(self: &E, ...xs: Display) usize { ret xs.len(); } fn bump(self: &E!, ...xs: Display) usize { self.h = hk("bumped"); ret xs.len(); } fn eatt(self: E, t: str, ...xs: Display) String { ret format(t, ...xs); } }
struct G[T] { v: T }
impl G[T] { fn mk(t: str, v: T, ...xs: Display) String { ret format(t, ...xs); } fn nw(v: T, ...xs: Display) G[T] { ret G { v: v }; } fn eat(self: G[T], t: str, ...xs: Display) T { io.println(t, ...xs); ret self.v; } fn see(self: &G[T], t: str, ...xs: Display) void { io.println(t, ...xs); } }

fn f() Result[i64, String] { const h = hk("own"); const s = L.ow("{} {}", h, hk("tmp"), er(true)?); io.println(s.as_str()); ret Ok(1); }
fn g() Result[i64, String] { const s = L.mk("{} {}", hk("tmp"), er(true)?); io.println(s.as_str()); ret Ok(1); }
fn k() Result[i64, String] { const s = L.ow("{} {}", hk("fix"), hk("tmp"), er(true)?); io.println(s.as_str()); ret Ok(1); }
fn main() void { match f() { Ok(v): io.println("{v}"), Err(e): io.println("{e}") }; match g() { Ok(v): io.println("{v}"), Err(e): io.println("{e}") }; match k() { Ok(v): io.println("{v}"), Err(e): io.println("{e}") }; }
""", 'free tmp\nfree own\nbad\nfree tmp\nbad\nfree tmp\nfree fix\nbad\n'),
    "renamed_binder_in_placeholder": ("""import std.io;
type Item = P;
trait Make { @associated fn make(n: i32) Self; fn val(self: &Self) i64; }
struct P { k: i64 }
struct R { k: i64 }
impl Make for P { fn make(n: i32) P { ret P { k: 100 }; } fn val(self: &P) i64 { ret self.k; } }
impl Make for R { fn make(n: i32) R { ret R { k: 7 }; } fn val(self: &R) i64 { ret self.k; } }
fn show[Item: Make]() void { const v = Item.make(1).val(); io.println("{v} {Item.make(1).val()}"); }
fn main() void { show[R](); }
""", '7 7\n'),
    "renamed_binders_in_placeholders": ("""import std.io;
type Zz = P;
trait Make { @associated fn make(n: i32) Self; fn val(self: &Self) i64; }
struct P { k: i64 }
struct R { k: i64 }
impl Make for P { fn make(n: i32) P { ret P { k: 100 }; } fn val(self: &P) i64 { ret self.k; } }
impl Make for R { fn make(n: i32) R { ret R { k: 7 }; } fn val(self: &R) i64 { ret self.k; } }
fn b1[Zz: Make](n: i32) i64 { ret Zz.make(n).val(); }
fn b2[Zz: Make](n: i32) void { io.println("{Zz.make(n).val()}"); }
fn b4[Zz: Make](n: i32) String { ret "{Zz.make(n).val()}"; }
fn main() void { io.println("{b1[R](1)}"); b2[R](1); io.println("{b4[R](1)}"); }
""", '7\n7\n7\n'),
    "renamed_binder_type_names": ("""import std.io;
type Zz = i64;
trait Nm { @associated fn nm() String; }
impl Nm for i64 { fn nm() String { ret String.from("i64"); } }
impl Nm for u8 { fn nm() String { ret String.from("u8"); } }
fn a[Zz: Nm]() String { ret Zz.nm(); }
fn b[Zz: Nm]() String { ret "[{Zz.nm()}]"; }
struct Bx[Zz] { v: Zz }
impl Bx[Zz] { fn w(self: &Bx[Zz]) String { ret "{size_of[Zz]()} {self.v}"; } }
fn main() void { io.println("{a[u8]()} {b[u8]()} {a[i64]()} {b[Zz]()}"); }
""", 'u8 [u8] i64 [i64]\n'),
    "renamed_binder_in_format": ("""import std.io;
type T = i64;
trait Nm { @associated fn nm() String; }
impl Nm for i64 { fn nm() String { ret String.from("i64"); } }
impl Nm for u8 { fn nm() String { ret String.from("u8"); } }
struct Rec { a: i64 }
impl Nm for Rec { fn nm() String { ret String.from("Rec"); } }
fn a[T: Nm](x: &T) void { const n = T.nm(); io.println("{n}"); }
fn b[T: Nm](x: &T) void { io.println("name={T.nm()}"); }
struct Bx[T] { v: T }
impl Bx[T] { fn make(v: T) Bx[T] { ret Bx { v: v }; } }
fn main() void { const r = Rec { a: 1 }; a(&r); b(&r); }
""", 'Rec\nname=Rec\n'),
    "dereferenced_call_of_const_length": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2], o: Option[Hk], hs: [Hk; 2], f: fn(i64) i64 }
impl N { fn me(self: &N) &N { ret self; } fn mm(self: &N!) &N! { ret self; } fn inc(self: &N!) i64 { self.k += 1; ret self.k; } fn get(self: &N) i64 { ret self.k; } }
fn nn() N { ret N { h: hk("h"), k: 1, a: Array.new(), q: [1, 2], o: Some(hk("o")), hs: [hk("h0"), hk("h1")], f: |x| x + 1 }; }
fn pk(n: &N!, c: &i64!) &N! { *c += 1; ret n; }
struct R { n: &N }
struct M { n: &N! }
const Z: usize = 2;
struct Q[T] { v: T }
struct E2 { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
fn e2(k: i64) E2 { ret E2 { h: hk("ee"), k: k, a: Array.new(), q: [k, 7] }; }
impl Q[[E2; 2]] { fn fst(self: &Q[[E2; 2]]) &E2 { ret &self.v[0]; } fn fm(self: &Q[[E2; 2]]!) &E2! { ret &self.v[0]!; } }

fn main() void { var q: Q[[E2; Z]] = Q { v: [e2(3), e2(4)] }; const h = (*q.fst()).h.s.as_str(); io.println(h); }
""", 'ee\nfree ee\nfree ee\n'),
    "dereferenced_places_of_const_length": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2], o: Option[Hk], hs: [Hk; 2], f: fn(i64) i64 }
impl N { fn me(self: &N) &N { ret self; } fn mm(self: &N!) &N! { ret self; } fn inc(self: &N!) i64 { self.k += 1; ret self.k; } fn get(self: &N) i64 { ret self.k; } }
fn nn() N { ret N { h: hk("h"), k: 1, a: Array.new(), q: [1, 2], o: Some(hk("o")), hs: [hk("h0"), hk("h1")], f: |x| x + 1 }; }
fn pk(n: &N!, c: &i64!) &N! { *c += 1; ret n; }
struct R { n: &N }
struct M { n: &N! }
const Z: usize = 2;
struct Q[T] { v: T }
impl Q[[Hk; 2]] { fn fst(self: &Q[[Hk; 2]]) &Hk { ret &self.v[0]; } fn fm(self: &Q[[Hk; 2]]!) &Hk! { ret &self.v[0]!; } }
fn main() void { var q: Q[[Hk; Z]] = Q { v: [hk("abc"), hk("d")] }; const n = (*q.fst()).s.len(); const m = (*q.fst()).len(); io.println("{n} {m}"); (*q.fm()).s = String.from("changed"); io.println(q.v[0].s.as_str()); }
""", '3 3\nchanged\nfree changed\nfree d\n'),
    "dereferenced_field_loans_other_struct": ("""import std.io;
struct I { x: i64, t: String }
struct N { h: String, k: i64, i: I, q: [i64; 2] }
fn nn() N { ret N { h: String.from("h"), k: 1, i: I { x: 5, t: String.from("tt") }, q: [1, 2] }; }
fn wr(k: &i64!) i64 { *k += 1; ret *k; }
fn f(r: &N!) void { const v = (*r).h.as_str(); (*r).i = I { x: 1, t: String.from("wi") }; io.println(v); }
fn main() void { var n = nn(); f(&n!); io.println("{n.k}"); }
""", 'h\n1\n'),
    "dereferenced_field_loans_other_scalar": ("""import std.io;
struct I { x: i64, t: String }
struct N { h: String, k: i64, i: I, q: [i64; 2] }
fn nn() N { ret N { h: String.from("h"), k: 1, i: I { x: 5, t: String.from("tt") }, q: [1, 2] }; }
fn wr(k: &i64!) i64 { *k += 1; ret *k; }
fn f(r: &N!) void { const v = (*r).h.as_str(); (*r).k = 4; io.println(v); }
fn main() void { var n = nn(); f(&n!); io.println("{n.k}"); }
""", 'h\n4\n'),
    "dereferenced_field_loans_exclusive": ("""import std.io;
struct I { x: i64, t: String }
struct N { h: String, k: i64, i: I, q: [i64; 2] }
fn nn() N { ret N { h: String.from("h"), k: 1, i: I { x: 5, t: String.from("tt") }, q: [1, 2] }; }
fn wr(k: &i64!) i64 { *k += 1; ret *k; }
fn f(r: &N!) void { const a = &(*r).i!; const b = (*r).h.as_str(); a.x = 6; io.println(b); }
fn main() void { var n = nn(); f(&n!); io.println("{n.i.x}"); }
""", 'h\n6\n'),
    "part_context_field_object": ("""import std.io;
@derive(Copy)
struct Pc { a: i64, b: i64 }
struct Wg[T] { t: T, s: i64 }
struct V2 { x: f64 }
impl Mul[V2] for V2 { fn mul(self: V2, k: V2) V2 { ret V2 { x: self.x * k.x }; } }
fn gt[T: Copy](w: Wg[T]) T { ret match w { q: q.t }; }
fn id[T](x: T) T { ret x; }
fn wo[T](w: Option[T]) Option[T] { ret w; }
fn pick[T](a: [T; 2]) [T; 2] { ret a; }

fn fst[T: Copy](a: Array[T]) Option[T] { ret Some(a[0]); }
fn mkbag[T](x: T) Wg[T] { ret Wg { t: x, s: 3 }; }
fn main() void { const s: i64 = gt(Wg { t: Pc { a: 5, b: 6 }, s: 1 }).a; const xo = Wg { t: "q", s: 1 }; const x: str = id(&xo).t; io.println("{gt(Wg { t: Pc { a: 7, b: 6 }, s: 1 }).a} {gt(Wg { t: 7 as i64, s: 1 })} {s} {x}"); }
""", '7 7 5 q\n'),
    "part_context_index_operands": ("""import std.io;
@derive(Copy)
struct Pc { a: i64, b: i64 }
struct Wg[T] { t: T, s: i64 }
struct V2 { x: f64 }
impl Mul[V2] for V2 { fn mul(self: V2, k: V2) V2 { ret V2 { x: self.x * k.x }; } }
fn gt[T: Copy](w: Wg[T]) T { ret match w { q: q.t }; }
fn id[T](x: T) T { ret x; }
fn wo[T](w: Option[T]) Option[T] { ret w; }
fn pick[T](a: [T; 2]) [T; 2] { ret a; }

fn fst[T: Copy](a: Array[T]) Option[T] { ret Some(a[0]); }
fn mkbag[T](x: T) Wg[T] { ret Wg { t: x, s: 3 }; }
fn main() void { const s: i64 = pick([5, 6])[0]; const t: str = pick(["a", "b"])[gt(Wg { t: 1 as usize, s: 1 })]; const a: [str; 2] = ["x", "y"]; const u: str = a[gt(Wg { t: 1 as usize, s: 1 })]; io.println("{s} {t} {u}"); }
""", '5 b y\n'),
    "part_context_comparison": ("""import std.io;
@derive(Copy)
struct Pc { a: i64, b: i64 }
struct Wg[T] { t: T, s: i64 }
struct V2 { x: f64 }
impl Mul[V2] for V2 { fn mul(self: V2, k: V2) V2 { ret V2 { x: self.x * k.x }; } }
fn gt[T: Copy](w: Wg[T]) T { ret match w { q: q.t }; }
fn id[T](x: T) T { ret x; }
fn wo[T](w: Option[T]) Option[T] { ret w; }
fn pick[T](a: [T; 2]) [T; 2] { ret a; }

fn fst[T: Copy](a: Array[T]) Option[T] { ret Some(a[0]); }
fn mkbag[T](x: T) Wg[T] { ret Wg { t: x, s: 3 }; }
fn main() void { const b: bool = gt(Wg { t: 5 as i64, s: 1 }) == 5; const c: bool = gt(Wg { t: "a", s: 1 }) == "a" && gt(Wg { t: 1.5, s: 1 }) < 2.0; const d: i64 = gt(Wg { t: 5 as i32, s: 1 }) as i64; const e: i64 = 1 << gt(Wg { t: 3 as i32, s: 1 }); io.println("{b} {c} {d} {e}"); }
""", 'true true 5 8\n'),
    "part_context_user_operator": ("""import std.io;
@derive(Copy)
struct Pc { a: i64, b: i64 }
struct Wg[T] { t: T, s: i64 }
struct V2 { x: f64 }
impl Mul[V2] for V2 { fn mul(self: V2, k: V2) V2 { ret V2 { x: self.x * k.x }; } }
fn gt[T: Copy](w: Wg[T]) T { ret match w { q: q.t }; }
fn id[T](x: T) T { ret x; }
fn wo[T](w: Option[T]) Option[T] { ret w; }
fn pick[T](a: [T; 2]) [T; 2] { ret a; }

fn fst[T: Copy](a: Array[T]) Option[T] { ret Some(a[0]); }
fn mkbag[T](x: T) Wg[T] { ret Wg { t: x, s: 3 }; }
fn main() void { const v: V2 = V2 { x: 2.0 } * id(V2 { x: 1.5 }) * id(Wg { t: V2 { x: 2.0 }, s: 1 }).t; const n: i64 = gt(Wg { t: 5, s: 1 }) + 1; const m: f64 = -gt(Wg { t: 2.5, s: 1 }); io.println("{v.x} {n} {m}"); }
""", '6 6 -2.5\n'),
    "part_context_try_operand": ("""import std.io;
@derive(Copy)
struct Pc { a: i64, b: i64 }
struct Wg[T] { t: T, s: i64 }
struct V2 { x: f64 }
impl Mul[V2] for V2 { fn mul(self: V2, k: V2) V2 { ret V2 { x: self.x * k.x }; } }
fn gt[T: Copy](w: Wg[T]) T { ret match w { q: q.t }; }
fn id[T](x: T) T { ret x; }
fn wo[T](w: Option[T]) Option[T] { ret w; }
fn pick[T](a: [T; 2]) [T; 2] { ret a; }

fn fst[T: Copy](a: Array[T]) Option[T] { ret Some(a[0]); }
fn mkbag[T](x: T) Wg[T] { ret Wg { t: x, s: 3 }; }
fn f() Option[i64] { const a: Array[i64] = Some(Array.new())?; const v: i64 = id(Some(5 as i64))?; const w: i64 = wo(Some(4))?; ret Some(v + w + a.len() as i64); }
fn main() void { io.println("{f().unwrap()}"); }
""", '9\n'),
    "part_context_index_target": ("""import std.io;
@derive(Copy)
struct Pc { a: i64, b: i64 }
struct Wg[T] { t: T, s: i64 }
struct V2 { x: f64 }
impl Mul[V2] for V2 { fn mul(self: V2, k: V2) V2 { ret V2 { x: self.x * k.x }; } }
fn gt[T: Copy](w: Wg[T]) T { ret match w { q: q.t }; }
fn id[T](x: T) T { ret x; }
fn wo[T](w: Option[T]) Option[T] { ret w; }
fn pick[T](a: [T; 2]) [T; 2] { ret a; }

fn fst[T: Copy](a: Array[T]) Option[T] { ret Some(a[0]); }
fn mkbag[T](x: T) Wg[T] { ret Wg { t: x, s: 3 }; }
fn f(c: bool) str { var n: i64 = 0; var a: [i64; 3] = [0, 0, 0]; for i : 0..2 { a[gt(Wg { t: 1 as usize, s: 1 })] = gt(Wg { t: 4, s: 1 }); n += gt(Wg { t: 2, s: 1 }); } io.println("{n} {a[1]}"); ret "z"; }
fn main() void { io.println(f(true)); }
""", '4 4\nz\n'),
    "part_context_dereference": ("""import std.io;
@derive(Copy)
struct Pc { a: i64, b: i64 }
struct Wg[T] { t: T, s: i64 }
struct V2 { x: f64 }
impl Mul[V2] for V2 { fn mul(self: V2, k: V2) V2 { ret V2 { x: self.x * k.x }; } }
fn gt[T: Copy](w: Wg[T]) T { ret match w { q: q.t }; }
fn id[T](x: T) T { ret x; }
fn wo[T](w: Option[T]) Option[T] { ret w; }
fn pick[T](a: [T; 2]) [T; 2] { ret a; }

fn fst[T: Copy](a: Array[T]) Option[T] { ret Some(a[0]); }
fn mkbag[T](x: T) Wg[T] { ret Wg { t: x, s: 3 }; }
fn main() void { const x: i64 = 4; const y: i64 = *id(&x); const p = Pc { a: 3, b: 4 }; const z: i64 = id(&p).a; const g: i64 = (*id(&p)).b; io.println("{y} {z} {g}"); }
""", '4 3 4\n'),
    "part_context_closure_result": ("""import std.io;
@derive(Copy)
struct Pc { a: i64, b: i64 }
struct Wg[T] { t: T, s: i64 }
struct V2 { x: f64 }
impl Mul[V2] for V2 { fn mul(self: V2, k: V2) V2 { ret V2 { x: self.x * k.x }; } }
fn gt[T: Copy](w: Wg[T]) T { ret match w { q: q.t }; }
fn id[T](x: T) T { ret x; }
fn wo[T](w: Option[T]) Option[T] { ret w; }
fn pick[T](a: [T; 2]) [T; 2] { ret a; }

fn fst[T: Copy](a: Array[T]) Option[T] { ret Some(a[0]); }
fn mkbag[T](x: T) Wg[T] { ret Wg { t: x, s: 3 }; }
fn main() void { const g: fn() str = || gt(Wg { t: "c", s: 1 }); const h: fn(i64) i64 = |x| gt(Wg { t: x, s: 1 }) + id(Wg { t: "zz", s: 4 }).s; io.println("{g()} {h(3)}"); }
""", 'c 7\n'),
    "part_context_condition": ("""import std.io;
@derive(Copy)
struct Pc { a: i64, b: i64 }
struct Wg[T] { t: T, s: i64 }
struct V2 { x: f64 }
impl Mul[V2] for V2 { fn mul(self: V2, k: V2) V2 { ret V2 { x: self.x * k.x }; } }
fn gt[T: Copy](w: Wg[T]) T { ret match w { q: q.t }; }
fn id[T](x: T) T { ret x; }
fn wo[T](w: Option[T]) Option[T] { ret w; }
fn pick[T](a: [T; 2]) [T; 2] { ret a; }

fn fst[T: Copy](a: Array[T]) Option[T] { ret Some(a[0]); }
fn mkbag[T](x: T) Wg[T] { ret Wg { t: x, s: 3 }; }
fn f(c: bool) str { ret if gt(Wg { t: c, s: 1 }) && c { "one" } else { "two" }; }
fn main() void { io.println(f(true)); io.println(f(false)); }
""", 'one\ntwo\n'),
    "part_context_cast": ("""import std.io;
fn main() void { var a = Array.new() as Array[u8]; a.push(3); var b: Array[i64] = Array.new() as Array[i64]; b.push(4); const c = Some(Array.new()) as Option[Array[i64]]; io.println("{a.len()} {b.len()} {c.is_some()} {(Array.new() as Array[str]).len()}"); }
""", '1 1 true 0\n'),
    "grouped_cast_field_returned": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn show(self: &Hk) void { io.println("show {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct Zs { h: Hk, k: Hk }
fn mz() Zs { ret Zs { h: hk("h"), k: hk("k") }; }
impl Zs { fn b(self: Zs) Hk { ret (self as Zs).h; } }
fn main() void { const y = mz().b(); y.show(); }
""", 'free k\nshow h\nfree h\n'),
    "grouped_cast_owner_used_after_part": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn show(self: &Hk) void { io.println("show {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct Zs { h: Hk, k: Hk }
fn mz() Zs { ret Zs { h: hk("h"), k: hk("k") }; }
fn main() void { const z = mz(); const y = (z as Zs).h; y.show(); z.k.show(); }
""", 'show h\nshow k\nfree h\nfree k\n'),
    "grouped_cast_field_moves": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn show(self: &Hk) void { io.println("show {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct Zs { h: Hk, k: Hk }
fn mz() Zs { ret Zs { h: hk("h"), k: hk("k") }; }
fn main() void { const z = mz(); const y = (z as Zs).h; y.show(); }
""", 'show h\nfree h\nfree k\n'),
    "grouped_cast_field_try": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn show(self: &Hk) void { io.println("show {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct Zs { h: Hk, k: Hk }
fn mz() Zs { ret Zs { h: hk("h"), k: hk("k") }; }
struct Op { o: Option[Hk], n: Hk }
fn f(b: bool) Option[i64] { const p = Op { o: if b { Some(hk("o")) } else { None }, n: hk("n") }; const h = (p as Op).o?; h.show(); ret Some(1); }
fn main() void { io.println("{f(true).is_some()} {f(false).is_some()}"); }
""", 'show o\nfree o\nfree n\nfree n\ntrue false\n'),
    "grouped_cast_text_field_moves": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn show(self: &Hk) void { io.println("show {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct Zs { h: Hk, k: Hk }
fn mz() Zs { ret Zs { h: hk("h"), k: hk("k") }; }
struct Ss { a: String, b: String }
fn main() void { const z = Ss { a: String.from("aaa"), b: String.from("bbb") }; const y = (z as Ss).a; io.println("{y} {z.b}"); }
""", 'aaa bbb\n'),
    "grouped_cast_in_arm": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn show(self: &Hk) void { io.println("show {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct Zs { h: Hk, k: Hk }
fn mz() Zs { ret Zs { h: hk("h"), k: hk("k") }; }
fn main() void { const z = Some(mz()); const y = match z { Some(q): ((q as Zs)).k, None: hk("n") }; y.show(); }
""", 'free h\nshow k\nfree k\n'),
    "grouped_cast_nested_field": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn show(self: &Hk) void { io.println("show {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct Zs { h: Hk, k: Hk }
fn mz() Zs { ret Zs { h: hk("h"), k: hk("k") }; }
struct O { z: Zs, t: String }
fn main() void { const o = O { z: mz(), t: String.from("t") }; const y = (o as O).z.h; y.show(); }
""", 'show h\nfree h\nfree k\n'),
    "grouped_cast_field_replaced": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn show(self: &Hk) void { io.println("show {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct Zs { h: Hk, k: Hk }
fn mz() Zs { ret Zs { h: hk("h"), k: hk("k") }; }
fn main() void { var z = mz(); const a = z.h; a.show(); (z as Zs).h = hk("new"); z.h.show(); }
""", 'show h\nshow new\nfree h\nfree k\nfree new\n'),
    "grouped_field_replaced_after_move": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn show(self: &Hk) void { io.println("show {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct Zs { h: Hk, k: Hk }
fn mz() Zs { ret Zs { h: hk("h"), k: hk("k") }; }
fn main() void { var z = mz(); const x = z.h; (z.h) = hk("n1"); z.h.show(); x.show(); }
""", 'show n1\nshow h\nfree h\nfree k\nfree n1\n'),
    "grouped_text_field_replaced_after_move": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn show(self: &Hk) void { io.println("show {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct Zs { h: Hk, k: Hk }
fn mz() Zs { ret Zs { h: hk("h"), k: hk("k") }; }
struct Ss { a: String, b: String }
fn main() void { var z = Ss { a: String.from("aaa"), b: String.from("bbb") }; const x = z.a; (z.a) = String.from("ccc"); io.println("{x} {z.a}"); }
""", 'aaa ccc\n'),
    "grouped_field_replaced_in_loop": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn show(self: &Hk) void { io.println("show {self.s}"); } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
struct Zs { h: Hk, k: Hk }
fn mz() Zs { ret Zs { h: hk("h"), k: hk("k") }; }
fn main() void { var z = mz(); var i = 0; for i < 3 { const x = (z.h); (z.h) = hk("n{i}".as_str()); x.show(); i += 1; } }
""", 'show h\nfree h\nshow n0\nfree n0\nshow n1\nfree n1\nfree k\nfree n2\n'),
    "converted_argument_early_return": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret self.s.len() as i64; } }
struct M { s: String, t: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
impl Val for i64 { fn v(self: &i64) i64 { ret *self; } }
struct Nv { a: i64 }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), t: String.from("t"), n: 77 }; }
fn d(s: str) dyn Val { ret k(s); }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn use(x: dyn Val) i64 { ret x.v(); }
fn rk(o: &dyn Val) i64 { ret o.v(); }
struct Ho { d: dyn Val, a: [dyn Val; 2] }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn f(b: bool) Option[i64] { const h = g(k("a"), op(b)?); io.println("{h}"); ret Some(1); }
fn main() void { io.println("{f(false).is_some()}"); }
""", 'free K a\nfalse\n'),
    "converted_field_early_return": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret self.s.len() as i64; } }
struct M { s: String, t: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
impl Val for i64 { fn v(self: &i64) i64 { ret *self; } }
struct Nv { a: i64 }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), t: String.from("t"), n: 77 }; }
fn d(s: str) dyn Val { ret k(s); }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn use(x: dyn Val) i64 { ret x.v(); }
fn rk(o: &dyn Val) i64 { ret o.v(); }
struct Ho { d: dyn Val, a: [dyn Val; 2] }
struct H2 { d: dyn Val, n: i64 }
fn f(b: bool) Option[i64] { const h = H2 { d: k("a"), n: op(b)? }; io.println("{h.d.v()}"); ret Some(1); }
fn main() void { io.println("{f(false).is_some()}"); }
""", 'free K a\nfalse\n'),
    "converted_arm_early_return": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret self.s.len() as i64; } }
struct M { s: String, t: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
impl Val for i64 { fn v(self: &i64) i64 { ret *self; } }
struct Nv { a: i64 }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), t: String.from("t"), n: 77 }; }
fn d(s: str) dyn Val { ret k(s); }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn use(x: dyn Val) i64 { ret x.v(); }
fn rk(o: &dyn Val) i64 { ret o.v(); }
struct Ho { d: dyn Val, a: [dyn Val; 2] }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn f(b: bool) Option[i64] { const c = true; const h = g(if c { k("a") } else { k("b") }, op(b)?); io.println("{h}"); ret Some(1); }
fn main() void { io.println("{f(false).is_some()}"); }
""", 'free K a\nfalse\n'),
    "converted_nested_early_return": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret self.s.len() as i64; } }
struct M { s: String, t: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
impl Val for i64 { fn v(self: &i64) i64 { ret *self; } }
struct Nv { a: i64 }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), t: String.from("t"), n: 77 }; }
fn d(s: str) dyn Val { ret k(s); }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn use(x: dyn Val) i64 { ret x.v(); }
fn rk(o: &dyn Val) i64 { ret o.v(); }
struct Ho { d: dyn Val, a: [dyn Val; 2] }
fn f(b: bool) Option[i64] { const h = Ho { d: k("a"), a: [m("b"), k(if op(b)? == 1 { "c" } else { "d" })] }; io.println("{h.a[1].v()}"); ret Some(1); }
fn main() void { io.println("{f(true).is_some()} {f(false).is_some()}"); }
""", '1\nfree M b\nfree K c\nfree K a\nfree M b\nfree K a\ntrue false\n'),
    "converted_sibling_arms_early_return": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret 1; } }
struct M { s: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
struct P { a: i64 }
impl Val for P { fn v(self: &P) i64 { ret self.a; } }
struct Q[T] { v: T }
impl Val for Q[T] { fn v(self: &Q[T]) i64 { ret 9; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), n: 5 }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn pn(b: bool) i64 { if !b { panic("boom"); } ret 2; }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn g3(x: dyn Val, y: dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn gg[T: Val](x: T, n: i64) i64 { const d: dyn Val = x; ret d.v() + n; }
fn gt[T: Val](x: T, b: bool) Option[i64] { ret Some(g(x, op(b)?)); }
struct Ho { d: dyn Val, n: i64 }
struct Bx { n: i64 }
impl Bx { fn ta(self: &Bx, x: dyn Val, n: i64) i64 { ret x.v() + n + self.n; } fn mk(x: dyn Val, n: i64) Bx { ret Bx { n: x.v() + n }; } }
fn f(b: bool) Option[i64] { ret Some(g3(k("a"), if op(b)? == 1 { m("b") } else { m("c") }, 1)); }
fn main() void { io.println("{f(true).is_some()}"); io.println("{f(false).is_some()}"); }
""", 'free M b\nfree K a\ntrue\nfree K a\nfalse\n'),
    "converted_named_argument": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret 1; } }
struct M { s: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
struct P { a: i64 }
impl Val for P { fn v(self: &P) i64 { ret self.a; } }
struct Q[T] { v: T }
impl Val for Q[T] { fn v(self: &Q[T]) i64 { ret 9; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), n: 5 }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn pn(b: bool) i64 { if !b { panic("boom"); } ret 2; }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn g3(x: dyn Val, y: dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn gg[T: Val](x: T, n: i64) i64 { const d: dyn Val = x; ret d.v() + n; }
fn gt[T: Val](x: T, b: bool) Option[i64] { ret Some(g(x, op(b)?)); }
struct Ho { d: dyn Val, n: i64 }
struct Bx { n: i64 }
impl Bx { fn ta(self: &Bx, x: dyn Val, n: i64) i64 { ret x.v() + n + self.n; } fn mk(x: dyn Val, n: i64) Bx { ret Bx { n: x.v() + n }; } }
fn f(b: bool) Option[i64] { ret Some(g(n = op(b)?, x = k("a"))); }
fn main() void { io.println("{f(true).is_some()}"); io.println("{f(false).is_some()}"); }
""", 'free K a\ntrue\nfalse\n'),
    "converted_local_in_arm": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret 1; } }
struct M { s: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
struct P { a: i64 }
impl Val for P { fn v(self: &P) i64 { ret self.a; } }
struct Q[T] { v: T }
impl Val for Q[T] { fn v(self: &Q[T]) i64 { ret 9; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), n: 5 }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn pn(b: bool) i64 { if !b { panic("boom"); } ret 2; }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn g3(x: dyn Val, y: dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn gg[T: Val](x: T, n: i64) i64 { const d: dyn Val = x; ret d.v() + n; }
fn gt[T: Val](x: T, b: bool) Option[i64] { ret Some(g(x, op(b)?)); }
struct Ho { d: dyn Val, n: i64 }
struct Bx { n: i64 }
impl Bx { fn ta(self: &Bx, x: dyn Val, n: i64) i64 { ret x.v() + n + self.n; } fn mk(x: dyn Val, n: i64) Bx { ret Bx { n: x.v() + n }; } }
fn f(b: bool) Option[i64] { const c = !b; const l = k("loc"); ret Some(g(if c { l } else { m("b") }, op(b)?)); }
fn main() void { io.println("{f(true).is_some()}"); io.println("{f(false).is_some()}"); }
""", 'free M b\nfree K loc\ntrue\nfree K loc\nfalse\n'),
    "converted_arguments_in_loop": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret 1; } }
struct M { s: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
struct P { a: i64 }
impl Val for P { fn v(self: &P) i64 { ret self.a; } }
struct Q[T] { v: T }
impl Val for Q[T] { fn v(self: &Q[T]) i64 { ret 9; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), n: 5 }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn pn(b: bool) i64 { if !b { panic("boom"); } ret 2; }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn g3(x: dyn Val, y: dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn gg[T: Val](x: T, n: i64) i64 { const d: dyn Val = x; ret d.v() + n; }
fn gt[T: Val](x: T, b: bool) Option[i64] { ret Some(g(x, op(b)?)); }
struct Ho { d: dyn Val, n: i64 }
struct Bx { n: i64 }
impl Bx { fn ta(self: &Bx, x: dyn Val, n: i64) i64 { ret x.v() + n + self.n; } fn mk(x: dyn Val, n: i64) Bx { ret Bx { n: x.v() + n }; } }
fn f(b: bool) Option[i64] { var t: i64 = 0; for i : 0..3 { t += g(k("l"), op(b || i < 2)?); } ret Some(t); }
fn main() void { io.println("{f(true).is_some()}"); io.println("{f(false).is_some()}"); }
""", 'free K l\nfree K l\nfree K l\ntrue\nfree K l\nfree K l\nfree K l\nfalse\n'),
    "converted_replacement_early_return": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret 1; } }
struct M { s: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
struct P { a: i64 }
impl Val for P { fn v(self: &P) i64 { ret self.a; } }
struct Q[T] { v: T }
impl Val for Q[T] { fn v(self: &Q[T]) i64 { ret 9; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), n: 5 }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn pn(b: bool) i64 { if !b { panic("boom"); } ret 2; }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn g3(x: dyn Val, y: dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn gg[T: Val](x: T, n: i64) i64 { const d: dyn Val = x; ret d.v() + n; }
fn gt[T: Val](x: T, b: bool) Option[i64] { ret Some(g(x, op(b)?)); }
struct Ho { d: dyn Val, n: i64 }
struct Bx { n: i64 }
impl Bx { fn ta(self: &Bx, x: dyn Val, n: i64) i64 { ret x.v() + n + self.n; } fn mk(x: dyn Val, n: i64) Bx { ret Bx { n: x.v() + n }; } }
fn f(b: bool) Option[i64] { var h = Ho { d: k("a"), n: 1 }; h.d = if op(b)? == 1 { k("x") } else { m("y") }; ret Some(h.d.v()); }
fn main() void { io.println("{f(true).is_some()}"); io.println("{f(false).is_some()}"); }
""", 'free K a\nfree K x\ntrue\nfree K a\nfalse\n'),
    "converted_nested_calls": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret 1; } }
struct M { s: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
struct P { a: i64 }
impl Val for P { fn v(self: &P) i64 { ret self.a; } }
struct Q[T] { v: T }
impl Val for Q[T] { fn v(self: &Q[T]) i64 { ret 9; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), n: 5 }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn pn(b: bool) i64 { if !b { panic("boom"); } ret 2; }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn g3(x: dyn Val, y: dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn gg[T: Val](x: T, n: i64) i64 { const d: dyn Val = x; ret d.v() + n; }
fn gt[T: Val](x: T, b: bool) Option[i64] { ret Some(g(x, op(b)?)); }
struct Ho { d: dyn Val, n: i64 }
struct Bx { n: i64 }
impl Bx { fn ta(self: &Bx, x: dyn Val, n: i64) i64 { ret x.v() + n + self.n; } fn mk(x: dyn Val, n: i64) Bx { ret Bx { n: x.v() + n }; } }
fn f(b: bool) Option[i64] { ret Some(g(k("a"), g3(k("b"), m("c"), op(b)?)) + g(m("d"), 1)); }
fn main() void { io.println("{f(true).is_some()}"); io.println("{f(false).is_some()}"); }
""", 'free M c\nfree K b\nfree K a\nfree M d\ntrue\nfree M c\nfree K b\nfree K a\nfalse\n'),
    "receiver_built_through_alias": ("""import std.io;
import std.collections.HashMap;
struct Bd[T] { a: Array[T], n: i64 }
type BA[T] = Bd[T]; type Bi = Bd[i64];
impl Bd[T] { fn new() Bd[T] { ret Bd { a: Array.new(), n: 0 }; } fn tag(self: Bd[T], n: i64) Bd[T] { const a = self.a; ret Bd { a: a, n: n }; } fn ad(self: Bd[T], x: T) Bd[T] { var a = self.a; a.push(x); ret Bd { a: a, n: self.n + 1 }; } fn done(self: Bd[T]) Array[T] { const a = self.a; ret a; } fn opt(self: Bd[T]) Option[T] { ret None; } fn cnt(self: &Bd[T]) i64 { ret self.a.len() as i64 * 10 + self.n; } fn rf(self: &Bd[T]) &Bd[T] { ret self; } fn mt(self: &Bd[T]!) &Bd[T]! { self.n = 5; ret self; } fn pr[U](self: Bd[T], b: Bd[U]) Pr[T, U] { const s = self; ret Pr { a: s, b: b }; } }
struct Pr[A, B] { a: Bd[A], b: Bd[B] }
impl Pr[A, B] { fn fst(self: Pr[A, B]) Bd[A] { const x = self.a; ret x; } fn snd(self: Pr[A, B]) Bd[B] { const x = self.b; ret x; } fn swp(self: Pr[A, B]) Pr[B, A] { const x = self.a; const y = self.b; ret Pr { a: y, b: x }; } }
enum Tr[T] { Leaf, Node(T, i64), Two(Bd[T]) }
impl Tr[T] { fn lf() Tr[T] { ret Tr.Leaf; } fn me(self: Tr[T]) Tr[T] { ret self; } fn dp(self: &Tr[T]) i64 { ret match self { Leaf: 0, _: 1 }; } fn o(self: Tr[T]) Option[T] { ret None; } }
impl Add[Bd[i64]] for Bd[i64] { fn add(self: Bd[i64], o: Bd[i64]) Bd[i64] { ret Bd { a: self.a, n: self.n + o.n + 100 }; } }
fn idd[T](x: T) T { ret x; }
fn two[T](x: T, y: T) T { ret y; }
fn un[T](x: Option[T]) T { ret x.unwrap(); }
fn wrp[T](x: T) Bd[T] { ret Bd.new().ad(x); }
fn nw[T](n: i64) Bd[T] { ret Bd.new(); }
fn c(b: &Bd[i64]) i64 { ret b.cnt(); }
fn cb(b: Bd[i64]) i64 { ret b.cnt(); }
fn ob(b: Option[Bd[i64]]) i64 { ret b.unwrap().cnt(); }
struct Ho { b: Bd[i64], t: Tr[i64] }
fn main() void { const s: Bi = Bi.new().tag(4); io.println("{s.cnt()}"); }
""", '4\n'),
    "receiver_unit_variant": ("""import std.io;
import std.collections.HashMap;
struct Bd[T] { a: Array[T], n: i64 }
type BA[T] = Bd[T]; type Bi = Bd[i64];
impl Bd[T] { fn new() Bd[T] { ret Bd { a: Array.new(), n: 0 }; } fn tag(self: Bd[T], n: i64) Bd[T] { const a = self.a; ret Bd { a: a, n: n }; } fn ad(self: Bd[T], x: T) Bd[T] { var a = self.a; a.push(x); ret Bd { a: a, n: self.n + 1 }; } fn done(self: Bd[T]) Array[T] { const a = self.a; ret a; } fn opt(self: Bd[T]) Option[T] { ret None; } fn cnt(self: &Bd[T]) i64 { ret self.a.len() as i64 * 10 + self.n; } fn rf(self: &Bd[T]) &Bd[T] { ret self; } fn mt(self: &Bd[T]!) &Bd[T]! { self.n = 5; ret self; } fn pr[U](self: Bd[T], b: Bd[U]) Pr[T, U] { const s = self; ret Pr { a: s, b: b }; } }
struct Pr[A, B] { a: Bd[A], b: Bd[B] }
impl Pr[A, B] { fn fst(self: Pr[A, B]) Bd[A] { const x = self.a; ret x; } fn snd(self: Pr[A, B]) Bd[B] { const x = self.b; ret x; } fn swp(self: Pr[A, B]) Pr[B, A] { const x = self.a; const y = self.b; ret Pr { a: y, b: x }; } }
enum Tr[T] { Leaf, Node(T, i64), Two(Bd[T]) }
impl Tr[T] { fn lf() Tr[T] { ret Tr.Leaf; } fn me(self: Tr[T]) Tr[T] { ret self; } fn dp(self: &Tr[T]) i64 { ret match self { Leaf: 0, _: 1 }; } fn o(self: Tr[T]) Option[T] { ret None; } }
impl Add[Bd[i64]] for Bd[i64] { fn add(self: Bd[i64], o: Bd[i64]) Bd[i64] { ret Bd { a: self.a, n: self.n + o.n + 100 }; } }
fn idd[T](x: T) T { ret x; }
fn two[T](x: T, y: T) T { ret y; }
fn un[T](x: Option[T]) T { ret x.unwrap(); }
fn wrp[T](x: T) Bd[T] { ret Bd.new().ad(x); }
fn nw[T](n: i64) Bd[T] { ret Bd.new(); }
fn c(b: &Bd[i64]) i64 { ret b.cnt(); }
fn cb(b: Bd[i64]) i64 { ret b.cnt(); }
fn ob(b: Option[Bd[i64]]) i64 { ret b.unwrap().cnt(); }
struct Ho { b: Bd[i64], t: Tr[i64] }
fn main() void { const s: Tr[i64] = Tr.Leaf.me(); io.println("{s.dp()}"); }
""", '0\n'),
    "receiver_unit_variant_argument": ("""import std.io;
import std.collections.HashMap;
struct Bd[T] { a: Array[T], n: i64 }
type BA[T] = Bd[T]; type Bi = Bd[i64];
impl Bd[T] { fn new() Bd[T] { ret Bd { a: Array.new(), n: 0 }; } fn tag(self: Bd[T], n: i64) Bd[T] { const a = self.a; ret Bd { a: a, n: n }; } fn ad(self: Bd[T], x: T) Bd[T] { var a = self.a; a.push(x); ret Bd { a: a, n: self.n + 1 }; } fn done(self: Bd[T]) Array[T] { const a = self.a; ret a; } fn opt(self: Bd[T]) Option[T] { ret None; } fn cnt(self: &Bd[T]) i64 { ret self.a.len() as i64 * 10 + self.n; } fn rf(self: &Bd[T]) &Bd[T] { ret self; } fn mt(self: &Bd[T]!) &Bd[T]! { self.n = 5; ret self; } fn pr[U](self: Bd[T], b: Bd[U]) Pr[T, U] { const s = self; ret Pr { a: s, b: b }; } }
struct Pr[A, B] { a: Bd[A], b: Bd[B] }
impl Pr[A, B] { fn fst(self: Pr[A, B]) Bd[A] { const x = self.a; ret x; } fn snd(self: Pr[A, B]) Bd[B] { const x = self.b; ret x; } fn swp(self: Pr[A, B]) Pr[B, A] { const x = self.a; const y = self.b; ret Pr { a: y, b: x }; } }
enum Tr[T] { Leaf, Node(T, i64), Two(Bd[T]) }
impl Tr[T] { fn lf() Tr[T] { ret Tr.Leaf; } fn me(self: Tr[T]) Tr[T] { ret self; } fn dp(self: &Tr[T]) i64 { ret match self { Leaf: 0, _: 1 }; } fn o(self: Tr[T]) Option[T] { ret None; } }
impl Add[Bd[i64]] for Bd[i64] { fn add(self: Bd[i64], o: Bd[i64]) Bd[i64] { ret Bd { a: self.a, n: self.n + o.n + 100 }; } }
fn idd[T](x: T) T { ret x; }
fn two[T](x: T, y: T) T { ret y; }
fn un[T](x: Option[T]) T { ret x.unwrap(); }
fn wrp[T](x: T) Bd[T] { ret Bd.new().ad(x); }
fn nw[T](n: i64) Bd[T] { ret Bd.new(); }
fn c(b: &Bd[i64]) i64 { ret b.cnt(); }
fn cb(b: Bd[i64]) i64 { ret b.cnt(); }
fn ob(b: Option[Bd[i64]]) i64 { ret b.unwrap().cnt(); }
struct Ho { b: Bd[i64], t: Tr[i64] }
fn main() void { const s: Tr[i64] = idd(Tr.Leaf).me(); io.println("{s.dp()}"); }
""", '0\n'),
    "indexed_literal_of_built_values": ("""import std.io;
import std.collections.HashMap;
struct Bd[T] { a: Array[T], n: i64 }
type BA[T] = Bd[T]; type Bi = Bd[i64];
impl Bd[T] { fn new() Bd[T] { ret Bd { a: Array.new(), n: 0 }; } fn tag(self: Bd[T], n: i64) Bd[T] { const a = self.a; ret Bd { a: a, n: n }; } fn ad(self: Bd[T], x: T) Bd[T] { var a = self.a; a.push(x); ret Bd { a: a, n: self.n + 1 }; } fn done(self: Bd[T]) Array[T] { const a = self.a; ret a; } fn opt(self: Bd[T]) Option[T] { ret None; } fn cnt(self: &Bd[T]) i64 { ret self.a.len() as i64 * 10 + self.n; } fn rf(self: &Bd[T]) &Bd[T] { ret self; } fn mt(self: &Bd[T]!) &Bd[T]! { self.n = 5; ret self; } fn pr[U](self: Bd[T], b: Bd[U]) Pr[T, U] { const s = self; ret Pr { a: s, b: b }; } }
struct Pr[A, B] { a: Bd[A], b: Bd[B] }
impl Pr[A, B] { fn fst(self: Pr[A, B]) Bd[A] { const x = self.a; ret x; } fn snd(self: Pr[A, B]) Bd[B] { const x = self.b; ret x; } fn swp(self: Pr[A, B]) Pr[B, A] { const x = self.a; const y = self.b; ret Pr { a: y, b: x }; } }
enum Tr[T] { Leaf, Node(T, i64), Two(Bd[T]) }
impl Tr[T] { fn lf() Tr[T] { ret Tr.Leaf; } fn me(self: Tr[T]) Tr[T] { ret self; } fn dp(self: &Tr[T]) i64 { ret match self { Leaf: 0, _: 1 }; } fn o(self: Tr[T]) Option[T] { ret None; } }
impl Add[Bd[i64]] for Bd[i64] { fn add(self: Bd[i64], o: Bd[i64]) Bd[i64] { ret Bd { a: self.a, n: self.n + o.n + 100 }; } }
fn idd[T](x: T) T { ret x; }
fn two[T](x: T, y: T) T { ret y; }
fn un[T](x: Option[T]) T { ret x.unwrap(); }
fn wrp[T](x: T) Bd[T] { ret Bd.new().ad(x); }
fn nw[T](n: i64) Bd[T] { ret Bd.new(); }
fn c(b: &Bd[i64]) i64 { ret b.cnt(); }
fn cb(b: Bd[i64]) i64 { ret b.cnt(); }
fn ob(b: Option[Bd[i64]]) i64 { ret b.unwrap().cnt(); }
struct Ho { b: Bd[i64], t: Tr[i64] }
fn main() void { const s: Array[i64] = [Array.new()][0]; io.println("{s.len()}"); }
""", '0\n'),
    "unit_variant_cast": ("""import std.io;
import std.collections.HashMap;
struct Bd[T] { a: Array[T], n: i64 }
type BA[T] = Bd[T]; type Bi = Bd[i64];
impl Bd[T] { fn new() Bd[T] { ret Bd { a: Array.new(), n: 0 }; } fn tag(self: Bd[T], n: i64) Bd[T] { const a = self.a; ret Bd { a: a, n: n }; } fn ad(self: Bd[T], x: T) Bd[T] { var a = self.a; a.push(x); ret Bd { a: a, n: self.n + 1 }; } fn done(self: Bd[T]) Array[T] { const a = self.a; ret a; } fn opt(self: Bd[T]) Option[T] { ret None; } fn cnt(self: &Bd[T]) i64 { ret self.a.len() as i64 * 10 + self.n; } fn rf(self: &Bd[T]) &Bd[T] { ret self; } fn mt(self: &Bd[T]!) &Bd[T]! { self.n = 5; ret self; } fn pr[U](self: Bd[T], b: Bd[U]) Pr[T, U] { const s = self; ret Pr { a: s, b: b }; } }
struct Pr[A, B] { a: Bd[A], b: Bd[B] }
impl Pr[A, B] { fn fst(self: Pr[A, B]) Bd[A] { const x = self.a; ret x; } fn snd(self: Pr[A, B]) Bd[B] { const x = self.b; ret x; } fn swp(self: Pr[A, B]) Pr[B, A] { const x = self.a; const y = self.b; ret Pr { a: y, b: x }; } }
enum Tr[T] { Leaf, Node(T, i64), Two(Bd[T]) }
impl Tr[T] { fn lf() Tr[T] { ret Tr.Leaf; } fn me(self: Tr[T]) Tr[T] { ret self; } fn dp(self: &Tr[T]) i64 { ret match self { Leaf: 0, _: 1 }; } fn o(self: Tr[T]) Option[T] { ret None; } }
impl Add[Bd[i64]] for Bd[i64] { fn add(self: Bd[i64], o: Bd[i64]) Bd[i64] { ret Bd { a: self.a, n: self.n + o.n + 100 }; } }
fn idd[T](x: T) T { ret x; }
fn two[T](x: T, y: T) T { ret y; }
fn un[T](x: Option[T]) T { ret x.unwrap(); }
fn wrp[T](x: T) Bd[T] { ret Bd.new().ad(x); }
fn nw[T](n: i64) Bd[T] { ret Bd.new(); }
fn c(b: &Bd[i64]) i64 { ret b.cnt(); }
fn cb(b: Bd[i64]) i64 { ret b.cnt(); }
fn ob(b: Option[Bd[i64]]) i64 { ret b.unwrap().cnt(); }
struct Ho { b: Bd[i64], t: Tr[i64] }
fn main() void { const s: Option[i64] = Option.None as Option[i64]; io.println("{s.is_none()}"); }
""", 'true\n'),
    "built_receiver_in_closure": ("""import std.io;
import std.collections.HashMap;
struct Bd[T] { a: Array[T], n: i64 }
type BA[T] = Bd[T]; type Bi = Bd[i64];
impl Bd[T] { fn new() Bd[T] { ret Bd { a: Array.new(), n: 0 }; } fn tag(self: Bd[T], n: i64) Bd[T] { const a = self.a; ret Bd { a: a, n: n }; } fn ad(self: Bd[T], x: T) Bd[T] { var a = self.a; a.push(x); ret Bd { a: a, n: self.n + 1 }; } fn done(self: Bd[T]) Array[T] { const a = self.a; ret a; } fn opt(self: Bd[T]) Option[T] { ret None; } fn cnt(self: &Bd[T]) i64 { ret self.a.len() as i64 * 10 + self.n; } fn rf(self: &Bd[T]) &Bd[T] { ret self; } fn mt(self: &Bd[T]!) &Bd[T]! { self.n = 5; ret self; } fn pr[U](self: Bd[T], b: Bd[U]) Pr[T, U] { const s = self; ret Pr { a: s, b: b }; } }
struct Pr[A, B] { a: Bd[A], b: Bd[B] }
impl Pr[A, B] { fn fst(self: Pr[A, B]) Bd[A] { const x = self.a; ret x; } fn snd(self: Pr[A, B]) Bd[B] { const x = self.b; ret x; } fn swp(self: Pr[A, B]) Pr[B, A] { const x = self.a; const y = self.b; ret Pr { a: y, b: x }; } }
enum Tr[T] { Leaf, Node(T, i64), Two(Bd[T]) }
impl Tr[T] { fn lf() Tr[T] { ret Tr.Leaf; } fn me(self: Tr[T]) Tr[T] { ret self; } fn dp(self: &Tr[T]) i64 { ret match self { Leaf: 0, _: 1 }; } fn o(self: Tr[T]) Option[T] { ret None; } }
impl Add[Bd[i64]] for Bd[i64] { fn add(self: Bd[i64], o: Bd[i64]) Bd[i64] { ret Bd { a: self.a, n: self.n + o.n + 100 }; } }
fn idd[T](x: T) T { ret x; }
fn two[T](x: T, y: T) T { ret y; }
fn un[T](x: Option[T]) T { ret x.unwrap(); }
fn wrp[T](x: T) Bd[T] { ret Bd.new().ad(x); }
fn nw[T](n: i64) Bd[T] { ret Bd.new(); }
fn c(b: &Bd[i64]) i64 { ret b.cnt(); }
fn cb(b: Bd[i64]) i64 { ret b.cnt(); }
fn ob(b: Option[Bd[i64]]) i64 { ret b.unwrap().cnt(); }
struct Ho { b: Bd[i64], t: Tr[i64] }
fn main() void { const f: fn() Bd[i64] = || idd(Bd.new()).tag(3); io.println("{f().cnt()}"); }
""", '3\n'),
    "built_receivers_pushed": ("""import std.io;
import std.collections.HashMap;
struct Bd[T] { a: Array[T], n: i64 }
type BA[T] = Bd[T]; type Bi = Bd[i64];
impl Bd[T] { fn new() Bd[T] { ret Bd { a: Array.new(), n: 0 }; } fn tag(self: Bd[T], n: i64) Bd[T] { const a = self.a; ret Bd { a: a, n: n }; } fn ad(self: Bd[T], x: T) Bd[T] { var a = self.a; a.push(x); ret Bd { a: a, n: self.n + 1 }; } fn done(self: Bd[T]) Array[T] { const a = self.a; ret a; } fn opt(self: Bd[T]) Option[T] { ret None; } fn cnt(self: &Bd[T]) i64 { ret self.a.len() as i64 * 10 + self.n; } fn rf(self: &Bd[T]) &Bd[T] { ret self; } fn mt(self: &Bd[T]!) &Bd[T]! { self.n = 5; ret self; } fn pr[U](self: Bd[T], b: Bd[U]) Pr[T, U] { const s = self; ret Pr { a: s, b: b }; } }
struct Pr[A, B] { a: Bd[A], b: Bd[B] }
impl Pr[A, B] { fn fst(self: Pr[A, B]) Bd[A] { const x = self.a; ret x; } fn snd(self: Pr[A, B]) Bd[B] { const x = self.b; ret x; } fn swp(self: Pr[A, B]) Pr[B, A] { const x = self.a; const y = self.b; ret Pr { a: y, b: x }; } }
enum Tr[T] { Leaf, Node(T, i64), Two(Bd[T]) }
impl Tr[T] { fn lf() Tr[T] { ret Tr.Leaf; } fn me(self: Tr[T]) Tr[T] { ret self; } fn dp(self: &Tr[T]) i64 { ret match self { Leaf: 0, _: 1 }; } fn o(self: Tr[T]) Option[T] { ret None; } }
impl Add[Bd[i64]] for Bd[i64] { fn add(self: Bd[i64], o: Bd[i64]) Bd[i64] { ret Bd { a: self.a, n: self.n + o.n + 100 }; } }
fn idd[T](x: T) T { ret x; }
fn two[T](x: T, y: T) T { ret y; }
fn un[T](x: Option[T]) T { ret x.unwrap(); }
fn wrp[T](x: T) Bd[T] { ret Bd.new().ad(x); }
fn nw[T](n: i64) Bd[T] { ret Bd.new(); }
fn c(b: &Bd[i64]) i64 { ret b.cnt(); }
fn cb(b: Bd[i64]) i64 { ret b.cnt(); }
fn ob(b: Option[Bd[i64]]) i64 { ret b.unwrap().cnt(); }
struct Ho { b: Bd[i64], t: Tr[i64] }
fn main() void { var a: Array[Bd[i64]] = Array.new(); a.push(Bd.new().tag(3)); a.push(idd(Bd.new())); a.push(idd(Bd.new()).tag(3)); io.println("{a.len()}"); }
""", '3\n'),
    "built_receiver_from_arms": ("""import std.io;
import std.collections.HashMap;
struct Bd[T] { a: Array[T], n: i64 }
type BA[T] = Bd[T]; type Bi = Bd[i64];
impl Bd[T] { fn new() Bd[T] { ret Bd { a: Array.new(), n: 0 }; } fn tag(self: Bd[T], n: i64) Bd[T] { const a = self.a; ret Bd { a: a, n: n }; } fn ad(self: Bd[T], x: T) Bd[T] { var a = self.a; a.push(x); ret Bd { a: a, n: self.n + 1 }; } fn done(self: Bd[T]) Array[T] { const a = self.a; ret a; } fn opt(self: Bd[T]) Option[T] { ret None; } fn cnt(self: &Bd[T]) i64 { ret self.a.len() as i64 * 10 + self.n; } fn rf(self: &Bd[T]) &Bd[T] { ret self; } fn mt(self: &Bd[T]!) &Bd[T]! { self.n = 5; ret self; } fn pr[U](self: Bd[T], b: Bd[U]) Pr[T, U] { const s = self; ret Pr { a: s, b: b }; } }
struct Pr[A, B] { a: Bd[A], b: Bd[B] }
impl Pr[A, B] { fn fst(self: Pr[A, B]) Bd[A] { const x = self.a; ret x; } fn snd(self: Pr[A, B]) Bd[B] { const x = self.b; ret x; } fn swp(self: Pr[A, B]) Pr[B, A] { const x = self.a; const y = self.b; ret Pr { a: y, b: x }; } }
enum Tr[T] { Leaf, Node(T, i64), Two(Bd[T]) }
impl Tr[T] { fn lf() Tr[T] { ret Tr.Leaf; } fn me(self: Tr[T]) Tr[T] { ret self; } fn dp(self: &Tr[T]) i64 { ret match self { Leaf: 0, _: 1 }; } fn o(self: Tr[T]) Option[T] { ret None; } }
impl Add[Bd[i64]] for Bd[i64] { fn add(self: Bd[i64], o: Bd[i64]) Bd[i64] { ret Bd { a: self.a, n: self.n + o.n + 100 }; } }
fn idd[T](x: T) T { ret x; }
fn two[T](x: T, y: T) T { ret y; }
fn un[T](x: Option[T]) T { ret x.unwrap(); }
fn wrp[T](x: T) Bd[T] { ret Bd.new().ad(x); }
fn nw[T](n: i64) Bd[T] { ret Bd.new(); }
fn c(b: &Bd[i64]) i64 { ret b.cnt(); }
fn cb(b: Bd[i64]) i64 { ret b.cnt(); }
fn ob(b: Option[Bd[i64]]) i64 { ret b.unwrap().cnt(); }
struct Ho { b: Bd[i64], t: Tr[i64] }
fn t() Bd[i64] { ret (if true { Bd.new() } else { Bd.new() }).tag(2); } fn main() void { const r = t(); const s: Bd[i64] = (if true { Bd.new() } else { Bd.new() }).tag(2); var u: Bd[i64] = Bd.new(); u = (if true { Bd.new() } else { Bd.new() }).tag(2); io.println("{r.cnt()} {s.cnt()} {u.cnt()}"); const w = cb((if true { Bd.new() } else { Bd.new() }).tag(2)); io.println("{w}"); }
""", '2 2 2\n2\n'),
    "built_operands": ("""import std.io;
import std.collections.HashMap;
struct Bd[T] { a: Array[T], n: i64 }
type BA[T] = Bd[T]; type Bi = Bd[i64];
impl Bd[T] { fn new() Bd[T] { ret Bd { a: Array.new(), n: 0 }; } fn tag(self: Bd[T], n: i64) Bd[T] { const a = self.a; ret Bd { a: a, n: n }; } fn ad(self: Bd[T], x: T) Bd[T] { var a = self.a; a.push(x); ret Bd { a: a, n: self.n + 1 }; } fn done(self: Bd[T]) Array[T] { const a = self.a; ret a; } fn opt(self: Bd[T]) Option[T] { ret None; } fn cnt(self: &Bd[T]) i64 { ret self.a.len() as i64 * 10 + self.n; } fn rf(self: &Bd[T]) &Bd[T] { ret self; } fn mt(self: &Bd[T]!) &Bd[T]! { self.n = 5; ret self; } fn pr[U](self: Bd[T], b: Bd[U]) Pr[T, U] { const s = self; ret Pr { a: s, b: b }; } }
struct Pr[A, B] { a: Bd[A], b: Bd[B] }
impl Pr[A, B] { fn fst(self: Pr[A, B]) Bd[A] { const x = self.a; ret x; } fn snd(self: Pr[A, B]) Bd[B] { const x = self.b; ret x; } fn swp(self: Pr[A, B]) Pr[B, A] { const x = self.a; const y = self.b; ret Pr { a: y, b: x }; } }
enum Tr[T] { Leaf, Node(T, i64), Two(Bd[T]) }
impl Tr[T] { fn lf() Tr[T] { ret Tr.Leaf; } fn me(self: Tr[T]) Tr[T] { ret self; } fn dp(self: &Tr[T]) i64 { ret match self { Leaf: 0, _: 1 }; } fn o(self: Tr[T]) Option[T] { ret None; } }
impl Add[Bd[i64]] for Bd[i64] { fn add(self: Bd[i64], o: Bd[i64]) Bd[i64] { ret Bd { a: self.a, n: self.n + o.n + 100 }; } }
fn idd[T](x: T) T { ret x; }
fn two[T](x: T, y: T) T { ret y; }
fn un[T](x: Option[T]) T { ret x.unwrap(); }
fn wrp[T](x: T) Bd[T] { ret Bd.new().ad(x); }
fn nw[T](n: i64) Bd[T] { ret Bd.new(); }
fn c(b: &Bd[i64]) i64 { ret b.cnt(); }
fn cb(b: Bd[i64]) i64 { ret b.cnt(); }
fn ob(b: Option[Bd[i64]]) i64 { ret b.unwrap().cnt(); }
struct Ho { b: Bd[i64], t: Tr[i64] }
fn t() Bd[i64] { ret idd(Bd.new()) + idd(Bd.new()); } fn main() void { const r = t(); const s: Bd[i64] = idd(Bd.new()) + idd(Bd.new()); var u: Bd[i64] = Bd.new(); u = idd(Bd.new()) + idd(Bd.new()); io.println("{r.cnt()} {s.cnt()} {u.cnt()}"); const w = cb(idd(Bd.new()) + idd(Bd.new())); io.println("{w}"); }
""", '100 100 100\n100\n'),
    "value_named_like_parameter": ("""import std.io;
type T = u16; type U = String; type Key = i64; type É = i32;
struct Bx[T] { v: T }
impl Bx[T] { fn mk(v: T) Bx[T] { ret Bx { v: v }; } fn n(self: &Bx[T]) i64 { ret 4; } }
fn sz[T](x: T) i64 { ret 3; }
fn cst[T](x: i64) i64 { ret x; }
fn f[T](x: T) void { const T = 5; io.println("{T}"); } fn main() void { f(3); }
""", '5\n'),
    "field_named_like_parameter": ("""import std.io;
type T = u16; type U = String; type Key = i64; type É = i32;
struct Bx[T] { v: T }
impl Bx[T] { fn mk(v: T) Bx[T] { ret Bx { v: v }; } fn n(self: &Bx[T]) i64 { ret 4; } }
fn sz[T](x: T) i64 { ret 3; }
fn cst[T](x: i64) i64 { ret x; }
struct S { T: i64 } fn f[T](x: T, s: S) i64 { io.println("{s.T} {S { T: 4 }.T}"); ret s.T; } fn main() void { io.println("{f(3, S { T: 5 })}"); }
""", '5 4\n5\n'),
    "closure_parameter_named_like_parameter": ("""import std.io;
type T = u16; type U = String; type Key = i64; type É = i32;
struct Bx[T] { v: T }
impl Bx[T] { fn mk(v: T) Bx[T] { ret Bx { v: v }; } fn n(self: &Bx[T]) i64 { ret 4; } }
fn sz[T](x: T) i64 { ret 3; }
fn cst[T](x: i64) i64 { ret x; }
fn f[T](x: T) i64 { const g: fn(i64) i64 = |T| T + 1; io.println("{g(1)}"); const h: fn(i64) void = |T| io.println("{T}"); h(4); ret 1; } fn main() void { f(3); }
""", '2\n4\n'),
    "argument_named_like_parameter": ("""import std.io;
type T = u16; type U = String; type Key = i64; type É = i32;
struct Bx[T] { v: T }
impl Bx[T] { fn mk(v: T) Bx[T] { ret Bx { v: v }; } fn n(self: &Bx[T]) i64 { ret 4; } }
fn sz[T](x: T) i64 { ret 3; }
fn cst[T](x: i64) i64 { ret x; }
fn f[T](x: T, T: i64) i64 { io.println("{T}"); ret T; } fn main() void { f(3, 4); }
""", '4\n'),
    "argument_of_called_field": ("""import std.io;
struct Bx[T] { v: T, n: i64 }
impl Bx[T] { fn mk(v: T) Bx[T] { ret Bx { v: v, n: 1 }; } fn sz(self: &Bx[T]) i64 { ret self.n; } fn as_i(self: &Bx[T]) Bx[i64] { ret Bx { v: self.n, n: self.n }; } fn same(self: Bx[T]) Bx[T] { ret self; } fn take[U](self: &Bx[T], u: U) Bx[T] { ret panic("no"); } fn st(b: Bx[T]) Bx[i64] { ret Bx { v: 4, n: 2 }; } }
enum En[T] { A(T), B }
impl En[T] { fn cnv(self: &En[T]) Bx[i64] { ret Bx { v: 3, n: 3 }; } }
struct H { b: Bx[str], f: fn(Bx[str]) Bx[i64] }
impl H { fn out(self: &H) Bx[i64] { ret Bx { v: 9, n: 9 }; } }
trait Tr { fn m(self: &Self, b: Bx[str]) Bx[i64]; }
impl Tr for H { fn m(self: &H, b: Bx[str]) Bx[i64] { ret Bx { v: 8, n: 8 }; } }
impl Tr for i64 { fn m(self: &i64, b: Bx[str]) Bx[i64] { ret Bx { v: 8, n: 8 }; } }
fn cv(b: Bx[str]) Bx[i64] { ret Bx { v: b.n, n: 2 }; }
fn cvr(b: &Bx[str]) Bx[i64] { ret Bx { v: b.n, n: 2 }; }
fn cvg[T](b: Bx[T]) Bx[i64] { ret Bx { v: b.n, n: 2 }; }
fn cva[T](b: T) Bx[i64] { ret Bx { v: 1, n: 2 }; }
fn cvv(...b: Bx[str]) Bx[i64] { ret Bx { v: 1, n: 2 }; }
fn cvo[T](b: Option[Bx[T]]) Bx[i64] { ret Bx { v: 1, n: 2 }; }
fn cvw[T](b: Array[T]) Bx[i64] { ret Bx { v: 1, n: 2 }; }
fn trb[T: Tr](t: T) Bx[i64] { const e: Bx[str] = Bx { v: "s", n: 1 }; ret t.m(e); }
fn mki(n: i64) Bx[i64] { ret Bx { v: n, n: n }; }
fn mks(n: String) Bx[i64] { ret Bx { v: n.len() as i64, n: 1 }; }
fn idd[T](x: T) T { ret x; }
fn hh() H { ret H { b: Bx { v: "s", n: 1 }, f: |b| cv(b) }; }
fn t() Bx[i64] { ret (hh().f)(Bx { v: "s", n: 1 }); } fn main() void { const r = t(); const s: Bx[i64] = (hh().f)(Bx { v: "s", n: 1 }); io.println("{r.v} {s.v}"); }
""", '1 1\n'),
    "payload_of_open_parameter": ("""import std.io;
struct Bx[T] { v: T, n: i64 }
impl Bx[T] { fn mk(v: T) Bx[T] { ret Bx { v: v, n: 1 }; } fn sz(self: &Bx[T]) i64 { ret self.n; } fn as_i(self: &Bx[T]) Bx[i64] { ret Bx { v: self.n, n: self.n }; } fn same(self: Bx[T]) Bx[T] { ret self; } fn take[U](self: &Bx[T], u: U) Bx[T] { ret panic("no"); } fn st(b: Bx[T]) Bx[i64] { ret Bx { v: 4, n: 2 }; } }
enum En[T] { A(T), B }
impl En[T] { fn cnv(self: &En[T]) Bx[i64] { ret Bx { v: 3, n: 3 }; } }
struct H { b: Bx[str], f: fn(Bx[str]) Bx[i64] }
impl H { fn out(self: &H) Bx[i64] { ret Bx { v: 9, n: 9 }; } }
trait Tr { fn m(self: &Self, b: Bx[str]) Bx[i64]; }
impl Tr for H { fn m(self: &H, b: Bx[str]) Bx[i64] { ret Bx { v: 8, n: 8 }; } }
impl Tr for i64 { fn m(self: &i64, b: Bx[str]) Bx[i64] { ret Bx { v: 8, n: 8 }; } }
fn cv(b: Bx[str]) Bx[i64] { ret Bx { v: b.n, n: 2 }; }
fn cvr(b: &Bx[str]) Bx[i64] { ret Bx { v: b.n, n: 2 }; }
fn cvg[T](b: Bx[T]) Bx[i64] { ret Bx { v: b.n, n: 2 }; }
fn cva[T](b: T) Bx[i64] { ret Bx { v: 1, n: 2 }; }
fn cvv(...b: Bx[str]) Bx[i64] { ret Bx { v: 1, n: 2 }; }
fn cvo[T](b: Option[Bx[T]]) Bx[i64] { ret Bx { v: 1, n: 2 }; }
fn cvw[T](b: Array[T]) Bx[i64] { ret Bx { v: 1, n: 2 }; }
fn trb[T: Tr](t: T) Bx[i64] { const e: Bx[str] = Bx { v: "s", n: 1 }; ret t.m(e); }
fn mki(n: i64) Bx[i64] { ret Bx { v: n, n: n }; }
fn mks(n: String) Bx[i64] { ret Bx { v: n.len() as i64, n: 1 }; }
fn idd[T](x: T) T { ret x; }
fn hh() H { ret H { b: Bx { v: "s", n: 1 }, f: |b| cv(b) }; }
fn t() Bx[i64] { ret cvo(Some(Bx { v: "s", n: 1 })); } fn main() void { const r = t(); const s: Bx[i64] = cvo(Some(Bx { v: "s", n: 1 })); io.println("{r.v} {s.v}"); }
""", '1 1\n'),
    "try_of_an_error_constructor": ("""import std.io;
fn a() Result[i32, i32] { ret Ok(Result.Err(7)?); }
fn b() Result[str, String] { const s: str = Result.Err(String.from("bad"))?; ret Ok(s); }
fn c() Result[i64, str] { const n: i64 = Err("no")?; ret Ok(n + 1); }
fn main() void {
    match a() { Ok(n): io.println("ok {n}"), Err(e): io.println("err {e}") };
    match b() { Ok(n): io.println("ok {n}"), Err(e): io.println("err {e}") };
    match c() { Ok(n): io.println("ok {n}"), Err(e): io.println("err {e}") };
}
""", 'err 7\nerr bad\nerr no\n'),
    # Batch 17 (plan C20iy, ja, fm, hk, hs) and the second review of batch 16.
    "converted_store_with_panicking_hook": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret 1; } }
struct M { s: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
struct P { a: i64 }
impl Val for P { fn v(self: &P) i64 { ret self.a; } }
struct Q[T] { v: T }
impl Val for Q[T] { fn v(self: &Q[T]) i64 { ret 9; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), n: 5 }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn pn(b: bool) i64 { if !b { panic("boom"); } ret 2; }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn g3(x: dyn Val, y: dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn gg[T: Val](x: T, n: i64) i64 { const d: dyn Val = x; ret d.v() + n; }
fn gt[T: Val](x: T, b: bool) Option[i64] { ret Some(g(x, op(b)?)); }
struct Ho { d: dyn Val, n: i64 }
struct Bx { n: i64 }
impl Bx { fn ta(self: &Bx, x: dyn Val, n: i64) i64 { ret x.v() + n + self.n; } fn mk(x: dyn Val, n: i64) Bx { ret Bx { n: x.v() + n }; } }
@derive(Copy)
struct C1 { a: i64, b: i64 }
impl Val for C1 { fn v(self: &C1) i64 { ret self.a + self.b; } }
impl Val for i64 { fn v(self: &i64) i64 { ret *self; } }
impl Val for str { fn v(self: &str) i64 { ret 3; } }
enum En { Ea(String), Eb }
impl Val for En { fn v(self: &En) i64 { ret 8; } }
fn gb(x: &dyn Val, n: i64) i64 { ret x.v() + n; }
fn gmix(x: dyn Val, y: &dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn mkd(s: str) dyn Val { ret k(s); }
fn rs(b: bool) Result[i64, String] { ret if b { Ok(1) } else { Err(String.from("er")) }; }
struct Ne { h: Ho, t: String }
enum Pe { Pa(dyn Val, i64), Pb }
fn t(b: bool) void { io.println("{f(b).is_some()}"); }
struct Bad { s: String, p: bool }
impl Bad { fn free(self: Bad) void { io.println("free Bad {self.s}"); if self.p { panic("hook"); } } }
impl Val for Bad { fn v(self: &Bad) i64 { ret 1; } }
fn w(b: bool) i64 { var h = Ho { d: Bad { s: String.from("old"), p: !b }, n: 1 }; h.d = k("a"); var a: [dyn Val; 1] = [Bad { s: String.from("arr"), p: !b }]; a[0] = k("aa"); ret 3; }
fn f(b: bool) Option[i64] { const h = qo w(b); ret match h.join() { Ok(n): Some(n), Err(e): None }; }
fn main() void { t(true); t(false); }
""", 'free Bad old\nfree Bad arr\nfree K aa\nfree K a\ntrue\nfree Bad old\nfree K a\nfalse\n'),
    "replaced_owner_with_panicking_hook": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret 1; } }
struct M { s: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
struct P { a: i64 }
impl Val for P { fn v(self: &P) i64 { ret self.a; } }
struct Q[T] { v: T }
impl Val for Q[T] { fn v(self: &Q[T]) i64 { ret 9; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), n: 5 }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn pn(b: bool) i64 { if !b { panic("boom"); } ret 2; }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn g3(x: dyn Val, y: dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn gg[T: Val](x: T, n: i64) i64 { const d: dyn Val = x; ret d.v() + n; }
fn gt[T: Val](x: T, b: bool) Option[i64] { ret Some(g(x, op(b)?)); }
struct Ho { d: dyn Val, n: i64 }
struct Bx { n: i64 }
impl Bx { fn ta(self: &Bx, x: dyn Val, n: i64) i64 { ret x.v() + n + self.n; } fn mk(x: dyn Val, n: i64) Bx { ret Bx { n: x.v() + n }; } }
@derive(Copy)
struct C1 { a: i64, b: i64 }
impl Val for C1 { fn v(self: &C1) i64 { ret self.a + self.b; } }
impl Val for i64 { fn v(self: &i64) i64 { ret *self; } }
impl Val for str { fn v(self: &str) i64 { ret 3; } }
enum En { Ea(String), Eb }
impl Val for En { fn v(self: &En) i64 { ret 8; } }
fn gb(x: &dyn Val, n: i64) i64 { ret x.v() + n; }
fn gmix(x: dyn Val, y: &dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn mkd(s: str) dyn Val { ret k(s); }
fn rs(b: bool) Result[i64, String] { ret if b { Ok(1) } else { Err(String.from("er")) }; }
struct Ne { h: Ho, t: String }
enum Pe { Pa(dyn Val, i64), Pb }
fn t(b: bool) void { io.println("{f(b).is_some()}"); }
struct Bad { s: String, p: bool }
impl Bad { fn free(self: Bad) void { io.println("free Bad {self.s}"); if self.p { panic("hook"); } } }
fn w(b: bool) i64 { var a: [Bad; 1] = [Bad { s: String.from("arr"), p: !b }]; a[0] = Bad { s: String.from("new"), p: false }; ret 3; }
fn f(b: bool) Option[i64] { const h = qo w(b); ret match h.join() { Ok(n): Some(n), Err(e): None }; }
fn main() void { t(true); t(false); }
""", 'free Bad arr\nfree Bad new\ntrue\nfree Bad arr\nfree Bad new\nfalse\n'),
    "store_through_reference_with_panicking_hook": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret 1; } }
struct M { s: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
struct P { a: i64 }
impl Val for P { fn v(self: &P) i64 { ret self.a; } }
struct Q[T] { v: T }
impl Val for Q[T] { fn v(self: &Q[T]) i64 { ret 9; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), n: 5 }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn pn(b: bool) i64 { if !b { panic("boom"); } ret 2; }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn g3(x: dyn Val, y: dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn gg[T: Val](x: T, n: i64) i64 { const d: dyn Val = x; ret d.v() + n; }
fn gt[T: Val](x: T, b: bool) Option[i64] { ret Some(g(x, op(b)?)); }
struct Ho { d: dyn Val, n: i64 }
struct Bx { n: i64 }
impl Bx { fn ta(self: &Bx, x: dyn Val, n: i64) i64 { ret x.v() + n + self.n; } fn mk(x: dyn Val, n: i64) Bx { ret Bx { n: x.v() + n }; } }
@derive(Copy)
struct C1 { a: i64, b: i64 }
impl Val for C1 { fn v(self: &C1) i64 { ret self.a + self.b; } }
impl Val for i64 { fn v(self: &i64) i64 { ret *self; } }
impl Val for str { fn v(self: &str) i64 { ret 3; } }
enum En { Ea(String), Eb }
impl Val for En { fn v(self: &En) i64 { ret 8; } }
fn gb(x: &dyn Val, n: i64) i64 { ret x.v() + n; }
fn gmix(x: dyn Val, y: &dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn mkd(s: str) dyn Val { ret k(s); }
fn rs(b: bool) Result[i64, String] { ret if b { Ok(1) } else { Err(String.from("er")) }; }
struct Ne { h: Ho, t: String }
enum Pe { Pa(dyn Val, i64), Pb }
fn t(b: bool) void { io.println("{f(b).is_some()}"); }
struct Bad { s: String, p: bool }
impl Bad { fn free(self: Bad) void { io.println("free Bad {self.s}"); if self.p { panic("hook"); } } }
impl Val for Bad { fn v(self: &Bad) i64 { ret 1; } }
fn mb(s: str, p: bool) Bad { ret Bad { s: String.from(s), p: p }; }
fn set(d: &dyn Val!) void { *d = k("new"); }
fn w(b: bool) i64 { var d: dyn Val = mb("old", !b); set(&d!); ret 3; }
fn f(b: bool) Option[i64] { const h = qo w(b); ret match h.join() { Ok(n): Some(n), Err(e): None }; }
fn main() void { t(true); t(false); }
""", 'free Bad old\nfree K new\ntrue\nfree Bad old\nfree K new\nfalse\n'),
    "early_return_with_panicking_hook": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret 1; } }
struct M { s: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
struct P { a: i64 }
impl Val for P { fn v(self: &P) i64 { ret self.a; } }
struct Q[T] { v: T }
impl Val for Q[T] { fn v(self: &Q[T]) i64 { ret 9; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), n: 5 }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn pn(b: bool) i64 { if !b { panic("boom"); } ret 2; }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn g3(x: dyn Val, y: dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn gg[T: Val](x: T, n: i64) i64 { const d: dyn Val = x; ret d.v() + n; }
fn gt[T: Val](x: T, b: bool) Option[i64] { ret Some(g(x, op(b)?)); }
struct Ho { d: dyn Val, n: i64 }
struct Bx { n: i64 }
impl Bx { fn ta(self: &Bx, x: dyn Val, n: i64) i64 { ret x.v() + n + self.n; } fn mk(x: dyn Val, n: i64) Bx { ret Bx { n: x.v() + n }; } }
@derive(Copy)
struct C1 { a: i64, b: i64 }
impl Val for C1 { fn v(self: &C1) i64 { ret self.a + self.b; } }
impl Val for i64 { fn v(self: &i64) i64 { ret *self; } }
impl Val for str { fn v(self: &str) i64 { ret 3; } }
enum En { Ea(String), Eb }
impl Val for En { fn v(self: &En) i64 { ret 8; } }
fn gb(x: &dyn Val, n: i64) i64 { ret x.v() + n; }
fn gmix(x: dyn Val, y: &dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn mkd(s: str) dyn Val { ret k(s); }
fn rs(b: bool) Result[i64, String] { ret if b { Ok(1) } else { Err(String.from("er")) }; }
struct Ne { h: Ho, t: String }
enum Pe { Pa(dyn Val, i64), Pb }
fn t(b: bool) void { io.println("{f(b).is_some()}"); }
struct Bad { s: String, p: bool }
impl Bad { fn free(self: Bad) void { io.println("free Bad {self.s}"); if self.p { panic("hook"); } } }
fn mb(s: str, p: bool) Bad { ret Bad { s: String.from(s), p: p }; }
fn gx(x: Bad, n: i64) i64 { ret n; }
fn w(b: bool) Option[i64] { ret Some(gx(mb("1", !b), op(b)?)); }
fn f(b: bool) Option[i64] { const h = qo w(b); ret match h.join() { Ok(n): n, Err(e): None }; }
fn main() void { t(true); t(false); }
""", 'free Bad 1\ntrue\nfree Bad 1\nfalse\n'),
    "converted_early_return_with_panicking_hook": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.println("free K {self.s}"); } }
impl Val for K { fn v(self: &K) i64 { ret 1; } }
struct M { s: String, n: i64 }
impl M { fn free(self: M) void { io.println("free M {self.s}"); } }
impl Val for M { fn v(self: &M) i64 { ret self.n; } }
struct P { a: i64 }
impl Val for P { fn v(self: &P) i64 { ret self.a; } }
struct Q[T] { v: T }
impl Val for Q[T] { fn v(self: &Q[T]) i64 { ret 9; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn m(s: str) M { ret M { s: String.from(s), n: 5 }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn pn(b: bool) i64 { if !b { panic("boom"); } ret 2; }
fn g(x: dyn Val, n: i64) i64 { ret x.v() + n; }
fn g3(x: dyn Val, y: dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn gg[T: Val](x: T, n: i64) i64 { const d: dyn Val = x; ret d.v() + n; }
fn gt[T: Val](x: T, b: bool) Option[i64] { ret Some(g(x, op(b)?)); }
struct Ho { d: dyn Val, n: i64 }
struct Bx { n: i64 }
impl Bx { fn ta(self: &Bx, x: dyn Val, n: i64) i64 { ret x.v() + n + self.n; } fn mk(x: dyn Val, n: i64) Bx { ret Bx { n: x.v() + n }; } }
@derive(Copy)
struct C1 { a: i64, b: i64 }
impl Val for C1 { fn v(self: &C1) i64 { ret self.a + self.b; } }
impl Val for i64 { fn v(self: &i64) i64 { ret *self; } }
impl Val for str { fn v(self: &str) i64 { ret 3; } }
enum En { Ea(String), Eb }
impl Val for En { fn v(self: &En) i64 { ret 8; } }
fn gb(x: &dyn Val, n: i64) i64 { ret x.v() + n; }
fn gmix(x: dyn Val, y: &dyn Val, n: i64) i64 { ret x.v() + y.v() + n; }
fn mkd(s: str) dyn Val { ret k(s); }
fn rs(b: bool) Result[i64, String] { ret if b { Ok(1) } else { Err(String.from("er")) }; }
struct Ne { h: Ho, t: String }
enum Pe { Pa(dyn Val, i64), Pb }
fn t(b: bool) void { io.println("{f(b).is_some()}"); }
struct Bad { s: String, p: bool }
impl Bad { fn free(self: Bad) void { io.println("free Bad {self.s}"); if self.p { panic("hook"); } } }
impl Val for Bad { fn v(self: &Bad) i64 { ret 1; } }
fn mb(s: str, p: bool) Bad { ret Bad { s: String.from(s), p: p }; }
fn w(b: bool) Option[i64] { ret Some(g(mb("1", !b), op(b)?)); }
fn f(b: bool) Option[i64] { const h = qo w(b); ret match h.join() { Ok(n): n, Err(e): None }; }
fn main() void { t(true); t(false); }
""", 'free Bad 1\ntrue\nfree Bad 1\nfalse\n'),
    "nested_payload_of_same_named_parameter": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn f[T](o: Option[Option[T]]) i64 { ret 1; }
fn outer[T](x: Option[T]) i64 { ret f(Some(x)); }
fn main() void { pi(outer(Some(4))); pi(outer(Some("s"))); }
""", '1\n1\n'),
    "payload_function_type_completed": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn f[T](o: Option[fn(T) T], x: T) i64 { ret 1; }
fn outer[T](x: T) i64 { ret f(None, x); }
fn main() void { pi(outer(4)); }
""", '1\n'),
    "error_type_from_success_type": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn f[T](o: Result[T, Option[T]]) i64 { ret 1; }
fn outer[T](x: T, y: T) i64 { ret f(Ok(x)) + f(Err(Some(y))); }
fn main() void { pi(outer(5, 4)); pi(outer("a", "b")); }
""", '2\n2\n'),
    "nested_payloads_completed": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.print("{self.s} "); } }
fn f[T](o: Option[Option[T]], x: T) i64 { ret match o { Some(i): match i { Some(v): 2, None: 1 }, None: 0 }; }
fn g[T](o: Result[T, Option[T]], x: T) i64 { ret match o { Ok(v): 5, Err(e): match e { Some(v): 6, None: 7 } }; }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn main() void {
    const a = f(Some(None), hk("a")); const b = f(Some(Some(hk("b1"))), hk("b2")); const c = f(None, hk("c"));
    const d = g(Ok(hk("d1")), hk("d2")); const e = g(Err(None), hk("e")); const h = g(Err(Some(hk("h1"))), hk("h2"));
    const i = f((Some((None))), "s"); io.println("{a} {b} {c} {d} {e} {h} {i}");
}
""", 'a b1 b2 c d1 d2 e h1 h2 1 2 0 5 7 6 1\n'),
    "try_of_none": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn g() Option[i64] { const a: i64 = None?; ret Some(a); }
fn main() void { so(g()); }
""", 'none\n'),
    "indexed_literal_of_guessed_numbers": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn main() void { const b: Bag[i64] = [Bag.of(4), Bag.of(5)][0]; sb(&b); }
""", 'bag 1 1\n'),
    "literal_argument_of_open_type": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn main() void { const b: Bag[i64] = frb(Bag { v: Array.new(), n: 2 }); sb(&b); }
""", 'bag 1 1\n'),
    "literal_receiver_of_open_type": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn main() void { const b: Bag[i64] = idd(Bag { v: Array.new(), n: 2 }).tagged(4); sb(&b); }
""", 'bag 4 0\n'),
    "cast_operand_of_guessed_numbers": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }

struct Wg[T] { b: T, n: i64 }
struct Wb { b: Bag[i64], n: i64 }
struct Wo { b: Option[i64], n: i64 }
struct Wm { b: Mb[i64], n: i64 }
struct Hf { f: fn(Bag[i64]) Bag[i64], g: fn(Option[i64]) Option[i64], h: fn(Mb[i64]) Mb[i64] }
fn hf() Hf { ret Hf { f: |x| x, g: |x| x, h: |x| x }; }
fn two[T](a: T, b: T) T { ret b; }
fn arr[T](a: [T; 1]) [T; 1] { ret a; }
fn opt[T](a: T) Option[T] { ret Some(a); }
fn tt() bool { ret true; }
fn shb(b: Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn sho(b: Option[i64]) void { match b { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn shm(b: Mb[i64]) void { match b { Non: io.println("non"), One(n): io.println("one {n}"), Two(n, k): io.println("two {n} {k}") }; }
fn main() void { const r: Bag[i64] = (idd(Bag.of(4)) as Bag[i64]); shb(r); }
""", 'bag 1 1\n'),
    "closure_body_of_open_result": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn run[T](f: fn() T) Bag[i64] { const t = f(); ret Bag.of(4); }
fn main() void { const b: Bag[i64] = run(|| Bag.of("s")); sb(&b); }
""", 'bag 1 1\n'),
    "argument_beside_a_closure": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn run[T](f: fn(T) i64, x: T) Bag[i64] { ret Bag.of(f(x)); }
fn main() void { const b: Bag[i64] = run(|x| x.n, Bag.of("s")); sb(&b); }
""", 'bag 1 1\n'),
    "bound_method_argument": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
trait Tc { fn go(self: &Self, m: Mb[str]) Mb[i64]; }
struct Tt { n: i64 }
impl Tc for Tt { fn go(self: &Tt, m: Mb[str]) Mb[i64] { ret Mb.One(cntm(m)); } }
fn u[T: Tc](t: T) Mb[i64] { ret t.go(Mb.One("abc")); }
fn main() void { const m: Mb[i64] = u(Tt { n: 1 }); pi(cntm(m)); }
""", '1\n'),
    "payload_beside_a_closure": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn run[T](x: T, f: fn(T) i64) Option[i64] { ret Some(f(x)); }
fn main() void { const s: Option[i64] = run(Some("s"), |o| if o.is_some() { 1 } else { 2 }); so(s); const t: Option[i64] = run(Option.Some("s"), |o| if o.is_some() { 1 } else { 2 }); so(t); }
""", 'some 1\nsome 1\n'),
    "type_argument_named_like_a_value": ("""import std.io;
type T = str;
fn wide[T](x: i64) i64 { ret size_of[T]() as i64 + x; }
fn f[T: Copy](x: T, T: i64) void { io.println("{wide[T](T)}"); const n = wide[T](T); io.println("{n}"); }
fn g[T: Copy](x: T, y: i64) void { io.println("{wide[T](y)}"); const n = wide[T](y); io.println("{n}"); }
fn main() void { f(7 as i64, 100); g(7 as i64, 100); }
""", '108\n108\n108\n108\n'),
    "type_argument_in_placeholder": ("""import std.io;
type T = u16; type Key = i64; type N = String;
struct Bx[T] { v: T }
impl Bx[T] { fn mk(v: T) Bx[T] { ret Bx { v: v }; } fn n(self: &Bx[T]) i64 { ret 4; } }
fn sz[T](x: T) i64 { ret 3; }
fn cst[T](x: i64) i64 { ret x; }
fn idd[T](x: T) T { ret x; }
fn same[T](x: T, y: T) i64 { ret 5; }
fn w(T: i64, u: i64) i64 { ret T * 10 + u; }
struct P { T: i64, u: i64 }
fn f[T: Display + Copy](x: T) void { const T = 4; io.println("{T} {idd[T](x)}"); }
fn main() void { f(7 as i64); }
""", '4 7\n'),
    "closure_scrutinee": ("""import std.io;
struct P { a: i64 }
fn main() void { const x = (match || 5 { f: P { a: f() } }).a; io.println("{x}"); }
""", '5\n'),
    "copy_field_returned": ("""import std.io;
struct O { t: Option[str], n: i64 }
struct I { t: Option[i64], n: i64 }
struct S { t: Option[i64], s: String }
struct U { t: Option[str], s: String }
fn f(w: S) Option[i64] { ret w.t; } fn main() void { const o = f(S { t: Some(4), s: String.from("a") }); io.println("{o.is_some()}"); }
""", 'true\n'),
    "view_field_returned": ("""import std.io;
struct O { t: Option[str], n: i64 }
struct I { t: Option[i64], n: i64 }
struct S { t: Option[i64], s: String }
struct U { t: Option[str], s: String }
fn f(w: U) Option[str] { ret w.t; } fn main() void { const o = f(U { t: Some("s"), s: String.from("a") }); io.println("{o.is_some()}"); }
""", 'true\n'),
    "copy_field_of_temporary_returned": ("""import std.io;
struct O { t: Option[str], n: i64 }
struct I { t: Option[i64], n: i64 }
struct S { t: Option[i64], s: String }
struct U { t: Option[str], s: String }
fn f(w: S) Option[i64] { ret w.t; } fn main() void { io.println("{f(S { t: Some(4), s: String.new() }).is_some()}"); }
""", 'true\n'),
    "moved_part_lends_itself": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
fn main() void { var w = mw("v"); const i = w.i; const t = i.tx(); use(t); use(w.s.as_str()); }
""", 'h\ns\nfree h\nfree z1\nfree z2\nfree o\n'),
    "copied_part_outlives_change": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
fn main() void { var w = mw("v"); const c = w.i.c; w.i.c.set("n"); use(c.v); use(w.i.c.v); }
""", 'v\nn\nfree z1\nfree z2\nfree o\nfree h\n'),
    "copied_part_returned": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
fn f(w: W) Cp { ret w.i.c; } fn main() void { const s = String.from("text"); const c = f(mw(s.as_str())); use(c.v); }
""", 'free z1\nfree z2\nfree o\nfree h\ntext\n'),
    "option_part_returned": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
fn f(w: W) Option[str] { ret w.i.t; } fn main() void { const s = String.from("text"); const c = f(mw(s.as_str())); match c { Some(x): use(x), None: use("n") }; }
""", 'free z1\nfree z2\nfree o\nfree h\ntext\n'),
    "generic_option_part_returned": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
fn f[T: Copy](w: G[T]) Option[T] { ret w.o; } fn main() void { const s = String.from("text"); const c = f(mg(s.as_str())); match c { Some(x): use(x), None: use("n") }; }
""", 'text\n'),
    "generic_array_part_returned": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
fn f[T: Copy](w: G[T]) [T; 2] { ret w.a; } fn main() void { const s = String.from("text"); const c = f(mg(s.as_str())); use(c[1]); }
""", 'text\n'),
    "trait_object_part_returned": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
struct D { d: dyn Fmt2 } trait Fmt2 { fn t(self: &Self) str; } impl Fmt2 for Cp { fn t(self: &Cp) str { ret self.v; } } fn f(d: D) dyn Fmt2 { ret d.d; } fn main() void { const s = String.from("text"); const g = f(D { d: Cp { a: 1, v: s.as_str() } }); use(g.t()); }
""", 'text\n'),
    "closure_part_returned": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
struct F { f: fn() str } fn f(x: F) fn() str { ret x.f; } fn main() void { const s = String.from("text"); const v = s.as_str(); const h = f(F { f: || v }); use(h()); }
""", 'text\n'),
    "opaque_exclusive_parameters": ("""import std.io;
fn both[T](a: &T!, b: &T!) void {} fn main() void { var s = "a"; var t = "b"; both(&s!, &t!); both(&s!, &t!); io.println(s); }
""", 'a\n'),
    "opaque_exclusive_options": ("""import std.io;
fn both[T](a: &T!, b: &T!) void {} fn main() void { var s: Option[str] = Some("a"); var t: Option[str] = None; both(&s!, &t!); both(&s!, &t!); io.println("{s.is_some()}"); }
""", 'true\n'),
    "opaque_parameters_of_two_types": ("""import std.io;
fn both[T, U](a: &T!, b: &U!) void {} fn main() void { var s = "a"; var t = "b"; both(&s!, &t!); both(&s!, &t!); io.println(s); }
""", 'a\n'),
    "opaque_exclusive_containers": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn main() void { var a: Array[str] = Array.new(); var b: Array[str] = Array.new(); both(&a!, &b!); both(&a!, &b!); a.push("x"); b.push("y"); io.println("{a.len()} {b[0]}"); }
""", '1 y\n'),
    "swaps_in_a_loop": ("""import std.io;
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn main() void { var s: str = "a"; var t: str = "b"; sw(&s!, &t!); sw(&s!, &t!); sw(&s!, &t!); io.println(s); var x = 1; var y = 2; for var i : 0..3 { sw(&x!, &y!); sw(&s!, &t!); } io.println("{x} {y} {s} {t}"); }
""", 'b\n2 1 a b\n'),
    "text_put_twice": ("""import std.io;
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn put(a: &str!, b: &str!) void { *a = *b; }
fn cpy(a: &str!, b: &str) void { *a = *b; }
fn sw(a: &str!, b: &str!) void { const x = *a; *a = *b; *b = x; }
struct H { r: &str!, t: str } fn keep(h: &H!, r: &str!) void { h.r = r; }
struct J { t: str } fn setj(j: &J!, t: &str) void { j.t = *t; }
fn main() void { var s = "a"; var t = "b"; put(&s!, &t!); put(&s!, &t!); t = "c"; io.println("{s} {t}"); }
""", 'b c\n'),
    "text_source_changed_after_copy": ("""import std.io;
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn put(a: &str!, b: &str!) void { *a = *b; }
fn cpy(a: &str!, b: &str) void { *a = *b; }
fn sw(a: &str!, b: &str!) void { const x = *a; *a = *b; *b = x; }
struct H { r: &str!, t: str } fn keep(h: &H!, r: &str!) void { h.r = r; }
struct J { t: str } fn setj(j: &J!, t: &str) void { j.t = *t; }
fn main() void { var s = "a"; var t = "b"; cpy(&s!, &t); t = "c"; io.println("{s} {t}"); }
""", 'b c\n'),
    "text_swaps": ("""import std.io;
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn put(a: &str!, b: &str!) void { *a = *b; }
fn cpy(a: &str!, b: &str) void { *a = *b; }
fn sw(a: &str!, b: &str!) void { const x = *a; *a = *b; *b = x; }
struct H { r: &str!, t: str } fn keep(h: &H!, r: &str!) void { h.r = r; }
struct J { t: str } fn setj(j: &J!, t: &str) void { j.t = *t; }
fn main() void { var s = "a"; var t = "b"; sw(&s!, &t!); sw(&s!, &t!); sw(&s!, &t!); io.println("{s} {t}"); }
""", 'b a\n'),
    "local_view_in_parameter_copy": ("""import std.io;
struct H { a: Array[str], n: i64 } struct V { t: str }
fn f(a: Array[str]) void { var b = a; const s = String.from("loc"); b.push(s.as_str()); io.println(b[0]); } fn main() void { f(Array.new()); }
""", 'loc\n'),
    "local_view_in_parameter_field": ("""import std.io;
struct H { a: Array[str], n: i64 } struct V { t: str }
fn f(h: H) void { const s = String.from("loc"); var b = h.a; b.push(s.as_str()); io.println(b[0]); } fn main() void { f(H { a: Array.new(), n: 1 }); }
""", 'loc\n'),
    "many_printing_arms": ("""import std.io;
fn f(n: i64, x: i64) void { match n { 0: io.println("n0 {x}"), 1: io.println("n1 {x}"), 2: io.println("n2 {x}"), 3: io.println("n3 {x}"), 4: io.println("n4 {x}"), 5: io.println("n5 {x}"), 6: io.println("n6 {x}"), 7: io.println("n7 {x}"), 8: io.println("n8 {x}"), 9: io.println("n9 {x}"), 10: io.println("n10 {x}"), 11: io.println("n11 {x}"), 12: io.println("n12 {x}"), 13: io.println("n13 {x}"), 14: io.println("n14 {x}"), 15: io.println("n15 {x}"), 16: io.println("n16 {x}"), 17: io.println("n17 {x}"), 18: io.println("n18 {x}"), 19: io.println("n19 {x}"), 20: io.println("n20 {x}"), 21: io.println("n21 {x}"), 22: io.println("n22 {x}"), 23: io.println("n23 {x}"), 24: io.println("n24 {x}"), 25: io.println("n25 {x}"), 26: io.println("n26 {x}"), 27: io.println("n27 {x}"), 28: io.println("n28 {x}"), 29: io.println("n29 {x}"), 30: io.println("n30 {x}"), 31: io.println("n31 {x}"), 32: io.println("n32 {x}"), 33: io.println("n33 {x}"), 34: io.println("n34 {x}"), 35: io.println("n35 {x}"), 36: io.println("n36 {x}"), 37: io.println("n37 {x}"), 38: io.println("n38 {x}"), 39: io.println("n39 {x}"), 40: io.println("n40 {x}"), 41: io.println("n41 {x}"), 42: io.println("n42 {x}"), 43: io.println("n43 {x}"), 44: io.println("n44 {x}"), 45: io.println("n45 {x}"), 46: io.println("n46 {x}"), 47: io.println("n47 {x}"), 48: io.println("n48 {x}"), 49: io.println("n49 {x}"), 50: io.println("n50 {x}"), 51: io.println("n51 {x}"), 52: io.println("n52 {x}"), 53: io.println("n53 {x}"), 54: io.println("n54 {x}"), 55: io.println("n55 {x}"), 56: io.println("n56 {x}"), 57: io.println("n57 {x}"), 58: io.println("n58 {x}"), 59: io.println("n59 {x}"), _: io.println("z") }; }
fn main() void { f(7, 5); }
""", 'n7 5\n'),
    "many_owned_arms": ("""import std.io;
fn f(n: i64) String { ret match n { 0: String.from("s0"), 1: String.from("s1"), 2: String.from("s2"), 3: String.from("s3"), 4: String.from("s4"), 5: String.from("s5"), 6: String.from("s6"), 7: String.from("s7"), 8: String.from("s8"), 9: String.from("s9"), 10: String.from("s10"), 11: String.from("s11"), 12: String.from("s12"), 13: String.from("s13"), 14: String.from("s14"), 15: String.from("s15"), 16: String.from("s16"), 17: String.from("s17"), 18: String.from("s18"), 19: String.from("s19"), 20: String.from("s20"), 21: String.from("s21"), 22: String.from("s22"), 23: String.from("s23"), 24: String.from("s24"), 25: String.from("s25"), 26: String.from("s26"), 27: String.from("s27"), 28: String.from("s28"), 29: String.from("s29"), 30: String.from("s30"), 31: String.from("s31"), 32: String.from("s32"), 33: String.from("s33"), 34: String.from("s34"), 35: String.from("s35"), 36: String.from("s36"), 37: String.from("s37"), 38: String.from("s38"), 39: String.from("s39"), 40: String.from("s40"), 41: String.from("s41"), 42: String.from("s42"), 43: String.from("s43"), 44: String.from("s44"), 45: String.from("s45"), 46: String.from("s46"), 47: String.from("s47"), 48: String.from("s48"), 49: String.from("s49"), 50: String.from("s50"), 51: String.from("s51"), 52: String.from("s52"), 53: String.from("s53"), 54: String.from("s54"), 55: String.from("s55"), 56: String.from("s56"), 57: String.from("s57"), 58: String.from("s58"), 59: String.from("s59"), _: String.from("z") }; }
fn main() void { const r = f(7); io.println(r.as_str()); }
""", 's7\n'),
    "many_payload_arms": ("""import std.io;
enum E { A0(String), A1(String), A2(String), A3(String), A4(String), A5(String), A6(String), A7(String), A8(String), A9(String), A10(String), A11(String), A12(String), A13(String), A14(String), A15(String), A16(String), A17(String), A18(String), A19(String), A20(String), A21(String), A22(String), A23(String), A24(String), A25(String), A26(String), A27(String), A28(String), A29(String), A30(String), A31(String), A32(String), A33(String), A34(String), A35(String), A36(String), A37(String), A38(String), A39(String), A40(String), A41(String), A42(String), A43(String), A44(String), A45(String), A46(String), A47(String), A48(String), A49(String), A50(String), A51(String), A52(String), A53(String), A54(String), A55(String), A56(String), A57(String), A58(String), A59(String) }
fn f(e: E) String { ret match e { A0(s): s, A1(s): s, A2(s): s, A3(s): s, A4(s): s, A5(s): s, A6(s): s, A7(s): s, A8(s): s, A9(s): s, A10(s): s, A11(s): s, A12(s): s, A13(s): s, A14(s): s, A15(s): s, A16(s): s, A17(s): s, A18(s): s, A19(s): s, A20(s): s, A21(s): s, A22(s): s, A23(s): s, A24(s): s, A25(s): s, A26(s): s, A27(s): s, A28(s): s, A29(s): s, A30(s): s, A31(s): s, A32(s): s, A33(s): s, A34(s): s, A35(s): s, A36(s): s, A37(s): s, A38(s): s, A39(s): s, A40(s): s, A41(s): s, A42(s): s, A43(s): s, A44(s): s, A45(s): s, A46(s): s, A47(s): s, A48(s): s, A49(s): s, A50(s): s, A51(s): s, A52(s): s, A53(s): s, A54(s): s, A55(s): s, A56(s): s, A57(s): s, A58(s): s, A59(s): s }; }
fn main() void { const r = f(E.A7(String.from("q"))); io.println(r.as_str()); }
""", 'q\n'),
    "many_calling_arms": ("""import std.io;
fn g(a: i64, b: i64) i64 { ret a + b; }
fn f(n: i64, x: i64) i64 { ret match n { 0: g(0, x), 1: g(1, x), 2: g(2, x), 3: g(3, x), 4: g(4, x), 5: g(5, x), 6: g(6, x), 7: g(7, x), 8: g(8, x), 9: g(9, x), 10: g(10, x), 11: g(11, x), 12: g(12, x), 13: g(13, x), 14: g(14, x), 15: g(15, x), 16: g(16, x), 17: g(17, x), 18: g(18, x), 19: g(19, x), 20: g(20, x), 21: g(21, x), 22: g(22, x), 23: g(23, x), 24: g(24, x), 25: g(25, x), 26: g(26, x), 27: g(27, x), 28: g(28, x), 29: g(29, x), 30: g(30, x), 31: g(31, x), 32: g(32, x), 33: g(33, x), 34: g(34, x), 35: g(35, x), 36: g(36, x), 37: g(37, x), 38: g(38, x), 39: g(39, x), 40: g(40, x), 41: g(41, x), 42: g(42, x), 43: g(43, x), 44: g(44, x), 45: g(45, x), 46: g(46, x), 47: g(47, x), 48: g(48, x), 49: g(49, x), 50: g(50, x), 51: g(51, x), 52: g(52, x), 53: g(53, x), 54: g(54, x), 55: g(55, x), 56: g(56, x), 57: g(57, x), 58: g(58, x), 59: g(59, x), 60: g(60, x), 61: g(61, x), 62: g(62, x), 63: g(63, x), 64: g(64, x), 65: g(65, x), 66: g(66, x), 67: g(67, x), 68: g(68, x), 69: g(69, x), 70: g(70, x), 71: g(71, x), 72: g(72, x), 73: g(73, x), 74: g(74, x), 75: g(75, x), 76: g(76, x), 77: g(77, x), 78: g(78, x), 79: g(79, x), 80: g(80, x), 81: g(81, x), 82: g(82, x), 83: g(83, x), 84: g(84, x), 85: g(85, x), 86: g(86, x), 87: g(87, x), 88: g(88, x), 89: g(89, x), 90: g(90, x), 91: g(91, x), 92: g(92, x), 93: g(93, x), 94: g(94, x), 95: g(95, x), 96: g(96, x), 97: g(97, x), 98: g(98, x), 99: g(99, x), 100: g(100, x), 101: g(101, x), 102: g(102, x), 103: g(103, x), 104: g(104, x), 105: g(105, x), 106: g(106, x), 107: g(107, x), 108: g(108, x), 109: g(109, x), 110: g(110, x), 111: g(111, x), 112: g(112, x), 113: g(113, x), 114: g(114, x), 115: g(115, x), 116: g(116, x), 117: g(117, x), 118: g(118, x), 119: g(119, x), _: 0 }; }
fn main() void { const r = f(7, 5) + f(119, 1); io.println("{r}"); }
""", '132\n'),
    "many_trait_object_elements": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.print("{self.s} "); } }
impl Val for K { fn v(self: &K) i64 { ret self.s.len() as i64; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn main() void { const a: [dyn Val; 20] = [k("e0"), k("e1"), k("e2"), k("e3"), k("e4"), k("e5"), k("e6"), k("e7"), k("e8"), k("e9"), k("e10"), k("e11"), k("e12"), k("e13"), k("e14"), k("e15"), k("e16"), k("e17"), k("e18"), k("e19")]; io.println("{a[0].v()} {a[19].v()}"); }
""", '2 3\ne0 e1 e2 e3 e4 e5 e6 e7 e8 e9 e10 e11 e12 e13 e14 e15 e16 e17 e18 e19 '),
    "many_owned_elements": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.print("{self.s} "); } }
impl Val for K { fn v(self: &K) i64 { ret self.s.len() as i64; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn main() void { const a = [k("e0"), k("e1"), k("e2"), k("e3"), k("e4"), k("e5"), k("e6"), k("e7"), k("e8"), k("e9"), k("e10"), k("e11"), k("e12"), k("e13"), k("e14"), k("e15"), k("e16"), k("e17"), k("e18"), k("e19"), k("e20"), k("e21"), k("e22"), k("e23"), k("e24"), k("e25"), k("e26"), k("e27"), k("e28"), k("e29"), k("e30"), k("e31"), k("e32"), k("e33"), k("e34"), k("e35"), k("e36"), k("e37"), k("e38"), k("e39"), k("e40"), k("e41"), k("e42"), k("e43"), k("e44"), k("e45"), k("e46"), k("e47"), k("e48"), k("e49"), k("e50"), k("e51"), k("e52"), k("e53"), k("e54"), k("e55"), k("e56"), k("e57"), k("e58"), k("e59")]; io.println("{a[0].v()} {a[59].v()}"); }
""", '2 3\ne0 e1 e2 e3 e4 e5 e6 e7 e8 e9 e10 e11 e12 e13 e14 e15 e16 e17 e18 e19 e20 e21 e22 e23 e24 e25 e26 e27 e28 e29 e30 e31 e32 e33 e34 e35 e36 e37 e38 e39 e40 e41 e42 e43 e44 e45 e46 e47 e48 e49 e50 e51 e52 e53 e54 e55 e56 e57 e58 e59 '),
    "many_elements_early_return": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.print("{self.s} "); } }
impl Val for K { fn v(self: &K) i64 { ret self.s.len() as i64; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn f(b: bool) Option[i64] { const a: [dyn Val; 20] = [k("e0"), k("e1"), k("e2"), k("e3"), k("e4"), k("e5"), k("e6"), k("e7"), k("e8"), k("e9"), k(if op(b)? == 1 { "y" } else { "n" }), k("e11"), k("e12"), k("e13"), k("e14"), k("e15"), k("e16"), k("e17"), k("e18"), k("e19")]; ret Some(a[19].v()); }
fn main() void { io.println("{f(true).is_some()}"); io.println("{f(false).is_some()}"); }
""", 'e0 e1 e2 e3 e4 e5 e6 e7 e8 e9 y e11 e12 e13 e14 e15 e16 e17 e18 e19 true\ne9 e8 e7 e6 e5 e4 e3 e2 e1 e0 false\n'),
    "nested_array_elements": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { s: String }
impl K { fn free(self: K) void { io.print("{self.s} "); } }
impl Val for K { fn v(self: &K) i64 { ret self.s.len() as i64; } }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn op(b: bool) Option[i64] { ret if b { Some(1) } else { None }; }
fn main() void { const a = [[k("a"), k("b")], [k("c"), k("d")]]; io.println("{a[1][0].s}"); const l = k("l"); const c = true; const b = [l, if c { k("t") } else { k("e") }, k("z")]; io.println("{b[1].s}"); var m = [k("m")]; m[0] = k("n"); io.println("{m[0].s}"); const s = ["x", "y", "z"]; io.println("{s[2]}"); }
""", 'c\nt\nm n\nz\nn l t z a b c d '),
    # Batch 17: a view stored through one reference into another variable (plan C20jh).
    "stored_reference_then_assigned": ("""import std.io;
type V = &i64;
fn cp[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn cr[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn cv[T: Copy](a: &T!, b: T) void { *a = b; }
fn nn[T: Copy](a: &T!, b: &T!, n: i64) void { *a = *b; }
fn vp(a: &V!, b: &V!) void { *a = *b; }
struct Q { n: i64 } impl Q { fn m[T: Copy](self: &Q, a: &T!, b: &T!) void { *a = *b; } }
struct H { v: V }
fn hp(a: &H!, b: &H!) void { a.v = b.v; }
fn main() void {
  const base: i64 = 19;
  var o0: i64 = 10;
  var v0: &i64 = &base;
  var v1: &i64 = &base;
  var o1: i64 = 11;
  const q = Q { n: 1 }; var k = 0;
  cp(&v1!, &v0!);
  v1 = v0;
  o0 = 82;
  io.println("{*v1}");
  io.println("{*v0}");
}
""", '19\n19\n'),
    "stored_reference_reassigned": ("""import std.io;
type V = &i64;
fn cp[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn cr[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn cv[T: Copy](a: &T!, b: T) void { *a = b; }
fn nn[T: Copy](a: &T!, b: &T!, n: i64) void { *a = *b; }
fn vp(a: &V!, b: &V!) void { *a = *b; }
struct Q { n: i64 } impl Q { fn m[T: Copy](self: &Q, a: &T!, b: &T!) void { *a = *b; } }
struct H { v: V }
fn hp(a: &H!, b: &H!) void { a.v = b.v; }
fn main() void {
  const base: i64 = 19;
  var o0: i64 = 10;
  var v1: &i64 = &base;
  var v0: &i64 = &base;
  const q = Q { n: 1 }; var k = 0;
  v1 = &o0;
  v0 = &o0;
  cp(&v0!, &v1!);
  v0 = v1;
  v0 = &o0;
  io.println("{*v1}");
}
""", '10\n'),
    "stored_text_then_assigned": ("""import std.io;
type V = str;
fn cp[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn cr[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn cv[T: Copy](a: &T!, b: T) void { *a = b; }
fn nn[T: Copy](a: &T!, b: &T!, n: i64) void { *a = *b; }
fn vp(a: &V!, b: &V!) void { *a = *b; }
struct Q { n: i64 } impl Q { fn m[T: Copy](self: &Q, a: &T!, b: &T!) void { *a = *b; } }
struct H { v: V }
fn hp(a: &H!, b: &H!) void { a.v = b.v; }
fn main() void {
  var v0: str = "lit0";
  var v2: str = "lit2";
  var v1: str = "lit1";
  var o0: String = "owner0-{1}";
  const q = Q { n: 1 }; var k = 0;
  v0 = o0.as_str();
  nn(&v1!, &v2!, 1);
  v0 = o0.as_str();
  v0 = o0.as_str();
  v1 = v2;
  io.println("{v2}");
  io.println("{v1}");
}
""", 'lit2\nlit2\n'),
    "stored_literal_then_assigned": ("""import std.io;
type V = &str;
fn cp[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn cr[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn cv[T: Copy](a: &T!, b: T) void { *a = b; }
fn nn[T: Copy](a: &T!, b: &T!, n: i64) void { *a = *b; }
fn vp(a: &V!, b: &V!) void { *a = *b; }
struct Q { n: i64 } impl Q { fn m[T: Copy](self: &Q, a: &T!, b: &T!) void { *a = *b; } }
struct H { v: V }
fn hp(a: &H!, b: &H!) void { a.v = b.v; }
fn main() void {
  var v1: &str = "lit1";
  var o0: String = "owner0-{1}";
  var v0: &str = "lit0";
  var o1: String = "owner1-{1}";
  const q = Q { n: 1 }; var k = 0;
  nn(&v1!, &v0!, 1);
  v0 = v1;
  o1 = "new{2}";
  io.println("{v0}");
  io.println("{v1}");
}
""", 'lit0\nlit0\n'),
    "stored_reference_twice": ("""import std.io;
type V = &i64;
fn cp[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn cr[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn cv[T: Copy](a: &T!, b: T) void { *a = b; }
fn nn[T: Copy](a: &T!, b: &T!, n: i64) void { *a = *b; }
fn vp(a: &V!, b: &V!) void { *a = *b; }
struct Q { n: i64 } impl Q { fn m[T: Copy](self: &Q, a: &T!, b: &T!) void { *a = *b; } }
struct H { v: V }
fn hp(a: &H!, b: &H!) void { a.v = b.v; }
fn main() void {
  const base: i64 = 19;
  var v1: &i64 = &base;
  var o1: i64 = 11;
  var v0: &i64 = &base;
  var v2: &i64 = &base;
  var o0: i64 = 10;
  const q = Q { n: 1 }; var k = 0;
  v0 = &o1;
  v0 = &o0;
  nn(&v0!, &v1!, 1);
  if q.n == 1 { io.println("{*v2}"); cr(&v0!, &v1); }
  io.println("{*v0}");
}
""", '19\n19\n'),
    "stored_text_reassigned": ("""import std.io;
type V = &str;
fn cp[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn cr[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn cv[T: Copy](a: &T!, b: T) void { *a = b; }
fn nn[T: Copy](a: &T!, b: &T!, n: i64) void { *a = *b; }
fn vp(a: &V!, b: &V!) void { *a = *b; }
struct Q { n: i64 } impl Q { fn m[T: Copy](self: &Q, a: &T!, b: &T!) void { *a = *b; } }
struct H { v: V }
fn hp(a: &H!, b: &H!) void { a.v = b.v; }
fn main() void {
  var o1: String = "owner1-{1}";
  var v1: &str = "lit1";
  var v0: &str = "lit0";
  var o0: String = "owner0-{1}";
  const q = Q { n: 1 }; var k = 0;
  q.m(&v1!, &v0!);
  v0 = o0.as_str();
  if q.n == 1 { io.println("{v1}"); }
  cr(&v0!, &v1);
  v1 = o1.as_str();
  io.println("{v1}");
}
""", 'lit0\nowner1-1\n'),
    "stored_text_chain": ("""import std.io;
type V = &str;
fn cp[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn cr[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn cv[T: Copy](a: &T!, b: T) void { *a = b; }
fn nn[T: Copy](a: &T!, b: &T!, n: i64) void { *a = *b; }
fn vp(a: &V!, b: &V!) void { *a = *b; }
struct Q { n: i64 } impl Q { fn m[T: Copy](self: &Q, a: &T!, b: &T!) void { *a = *b; } }
struct H { v: V }
fn hp(a: &H!, b: &H!) void { a.v = b.v; }
fn main() void {
  var v1: &str = "lit1";
  var o0: String = "owner0-{1}";
  var v0: &str = "lit0";
  var v3: &str = "lit3";
  var v2: &str = "lit2";
  const q = Q { n: 1 }; var k = 0;
  v2 = v1;
  v1 = o0.as_str();
  q.m(&v3!, &v1!);
  q.m(&v1!, &v2!);
  nn(&v2!, &v0!, 1);
  io.println("{v0}");
  io.println("{v1}");
}
""", 'lit0\nlit1\n'),
    # Batch 17: the constructor `?` reads keeps its owner in an argument.
    "try_of_open_constructors": ("""import std.io;
fn failed() Result[i32, i32] { ret Err(7); }
fn bad() Option[i32] { ret Some(Option.None?); }
fn b2() Option[String] { ret Some(None?); }
fn b3(c: bool) Result[i32, i32] { const n: i32 = if c { Err(4)? } else { 5 }; ret Ok(n + 1); }
fn b4() Result[i32, i32] { ret Ok(failed()? + 1); }
fn main() void {
  io.println("{bad().is_none()} {b2().is_none()}");
  match b3(true) { Ok(n): io.println("ok {n}"), Err(e): io.println("err {e}") };
  match b3(false) { Ok(n): io.println("ok {n}"), Err(e): io.println("err {e}") };
  match b4() { Ok(n): io.println("ok {n}"), Err(e): io.println("err {e}") };
}
""", 'true true\nerr 4\nok 6\nerr 7\n'),
    "try_of_none_in_argument": ("""import std.io;
fn take(s: String) i64 { ret s.len() as i64; }
fn b() Option[i64] { ret Some(take(None?)); }
fn main() void { io.println("{b().is_none()}"); }
""", 'true\n'),
    "try_of_none_array_in_argument": ("""import std.io;
fn b() Option[Array[i64]] { ret Some(None?); }
fn main() void { io.println("{b().is_none()}"); }
""", 'true\n'),
    "try_of_none_in_branch": ("""import std.io;
fn b(c: bool) Option[String] { ret Some(match c { true: None?, false: "k{3}" }); }
fn main() void { io.println("{b(true).is_none()} {b(false).is_none()}"); }
""", 'true false\n'),
    "try_of_owned_argument": ("""import std.io;
fn boom(n: i64) Option[i64] { ret if n > 0 { None } else { Some(n) }; }
fn two(s: String, n: i64) i64 { ret s.len() as i64 + n; }
fn ow(n: i64) Option[String] { ret Some("ab{n}"); }
fn b(o: Option[String], n: i64) Option[i64] { ret Some(two(o?, boom(n)?)); }
fn main() void { io.println("{b(ow(1), 1).is_none()} {b(ow(1), 0).is_none()} {b(None, 0).is_none()}"); }
""", 'true false true\n'),
    "try_of_none_in_literals": ("""import std.io;
fn c() Option[Q] { ret Some(Q { s: "q{1}", n: None? }); }
struct Q { s: String, n: i64 }
fn d() Option[Q] { ret Some(Q { s: None?, n: 4 }); }
fn e() Option[[i64; 2]] { const a: [i64; 2] = [None?, 2]; ret Some(a); }
fn main() void { io.println("{c().is_none()} {d().is_none()} {e().is_none()}"); }
""", 'true true true\n'),
    "try_of_branch_in_argument": ("""import std.io;
fn boom(n: i64) Option[i64] { ret if n > 0 { None } else { Some(n) }; }
fn two(s: String, n: i64) i64 { ret s.len() as i64 + n; }
fn ow(n: i64) Option[String] { ret Some("ab{n}"); }
fn b(c: bool, o: Option[i64], n: i64) Option[i64] { ret Some(two(ow(n)?, (match c { true: o, false: boom(1) })?)); }
fn main() void { const o: Option[i64] = Some(4); io.println("{b(true, o, 1).is_none()} {b(true, o, 0).is_none()} {b(false, o, 0).is_none()}"); }
""", 'false false true\n'),
    # Batch 18 (plan C20jd, C20je, C20jf, C20ji).
    "named_arguments_in_placeholders": ("""import std.io;
struct K { s: String }
impl K {
  fn free(self: K) void { io.print("~{self.s} "); }
  fn pick(self: &K, a: i64, b: i64) i64 { ret a * 10 + b; }
  fn of(s: str, n: i64) K { ret K { s: "{s}{n}" }; }
}
fn w(a: i64, b: i64) i64 { ret a * 10 + b; }
fn g[T: Display](a: T, b: i64) String { ret "{a}-{b}"; }
fn two(k: K, n: i64) String { ret "{k.s}/{n}"; }
fn main() void {
  io.println("{w(a=1, b=2)} {w(b=1, a=2)}");
  const k = K.of(n=4, s="k");
  const t = "x{k.pick(b=3, a=5)}y{w(3, b=w(b=6, a=0))}";
  io.println("{t} {g(b=7, a=true)} {g[i64](b=8, a=9)}");
  io.println("{} {w(b=5, a=6)}", w(b=7, a=8));
  const f: fn(i64) String = |n| "{w(b=n, a=1)}";
  io.println("{f(9)}");
  io.println("{two(n=1, k=k)}");
  const l = K { s: "l".to_string() };
  io.println("{match 3 { n if n > 2: w(b=n, a=n), _: w(b=0, a=9) }}");
  io.println("{two(n=2, k=K { s: g(b=1, a=2) })} {l.s}");
}
""", '12 21\nx53y36 true-7 9-8\n87 65\n19\n~k4 k4/1\n33\n~2-1 2-1/2 l\n~l '),
    "bounded_methods_behind_references": ("""import std.io;
struct W { a: i64, s: String }
impl W { fn free(self: W) void { io.print("~{self.s} "); } }
trait Val { fn v(self: &Self) i64; fn set(self: &Self!, n: i64) void; fn eat(self: Self) i64; }
impl Val for W { fn v(self: &W) i64 { ret self.a + 1; } fn set(self: &W!, n: i64) void { self.a = n; } fn eat(self: W) i64 { ret self.a; } }
impl Val for i64 { fn v(self: &i64) i64 { ret *self * 2; } fn set(self: &i64!, n: i64) void { *self = n; } fn eat(self: i64) i64 { ret self; } }
fn w(n: i64) W { ret W { a: n, s: "s{n}" }; }
fn f[T: Val](x: &T) i64 { const r = &x; const q = &r; ret r.v() * 1000 + q.v() * 10 + (&q).v(); }
fn g[T: Val](x: &T!) i64 { x.set(7); const r = &x; ret r.v(); }
fn h[T: Val](x: T) i64 { const r = &x; const q = &r; ret "{q.v()}".len() as i64 + q.v(); }
fn main() void {
  const x = w(4); io.println("{f(&x)}"); const n: i64 = 6; io.println("{f(&n)}");
  var y = w(5); io.println("{g(&y!)}"); io.println("{h(w(9))} {h(11 as i64)}");
}
""", '5055\n12132\n8\n~s9 12 24\n~s5 ~s4 '),
    "cast_targets_in_closures": ("""import std.io;
struct K { s: String }
impl K { fn free(self: K) void { io.print("~{self.s} "); } }
struct A { b: K, n: i64 }
struct D { a: A, xs: [i64; 3] }
fn k(s: str) K { ret K { s: String.from(s) }; }
fn main() void {
  var x = D { a: A { b: k("b"), n: 1 }, xs: [1, 2, 3] };
  const c: fn() void = || (x.a as A).b = k("cl"); c(); c();
  io.println("{x.a.b.s}");
  const e: fn(i64) void = |i| (x.a as A).n = (x.a as A).n + i; e(4); e(5);
  io.println("{x.a.n}");
  const h: fn() i64 = || (x.a as A).n + 1; io.println("{h()}");
}
""", '~b ~cl cl\n10\n11\n~cl '),
    "aliases_of_references": ("""import std.io;
struct K { s: String, n: i64 }
impl K { fn free(self: K) void { io.print("~{self.s} "); } }
type V = &i64; type E = &i64!; type KR = &K; type KE = &K!; type VV = &V; type P = *i64; type T = &str; type D = &dyn Tr;
trait Tr { fn v(self: &Self) i64; } impl Tr for K { fn v(self: &K) i64 { ret self.n; } }
struct H { v: V, k: KR }
fn f(v: V, e: E) i64 { *e = *v + *e; ret *e; }
fn g(k: KR) i64 { ret (*k).n + k.n + k.v(); }
fn s(k: KE) void { (*k).n = 8; k.s = "new{1}"; *k = K { s: "w{2}", n: (*k).n }; }
fn w(v: VV) i64 { ret **v; }
fn main() void {
  var a: i64 = 1; const b: i64 = 2; const v: V = &b;
  io.println("{f(v, &a!)} {*v}"); io.println("{a}");
  var k = K { s: "k{1}", n: 3 }; io.println("{g(&k)}"); s(&k!); io.println("{k.s} {k.n}");
  const kr: KR = &k; const y1 = (*kr).n; const y2 = (*kr).s.len(); io.println("{y1} {y2}"); io.println("{w(&v)}");
  const h = H { v: v, k: kr }; const y3 = (*h.k).n; io.println("{*h.v} {y3} {*h.v + 1}");
  const t: T = "lit"; io.println("{*t} {t}");
  const m = match *v { 2: "two", _: "other" }; io.println(m);
  const c: fn() i64 = || *v * 2; io.println("{c()}");
  if *v == 2 { io.println("eq"); }
}
""", '3 2\n3\n9\n~new1 w2 8\n8 2\n2\n2 8 3\nlit lit\ntwo\n4\neq\n~w2 '),
    "text_reference_swap": ("""import std.io;
type V = &str;
fn f(a: &V!, b: &V!) void { const x: &str = *a; *a = *b; *b = x; }
fn main() void { var s: &str = "a"; var t: &str = "b"; f(&s!, &t!); io.println("{s}{t}"); }
""", 'ba\n'),
    "generic_text_reference_swap": ("""import std.io;
fn f[T: Copy](a: &T!, b: &T!) T { const x = *a; *a = *b; *b = x; ret x; }
fn main() void { var s: &str = "1"; var t: &str = "2"; const r = f(&s!, &t!); io.println("{r}"); io.println("{s}{t}"); }
""", '1\n21\n'),
    "text_reference_swap_in_loop": ("""import std.io;
type V = &str;
fn f(a: &V!) void { var k: &str = "k"; var i = 0; for i < 2 { i += 1; const x: &str = *a; *a = k; k = x; } io.println("{*a}{k}"); }
fn main() void { var t: &str = "a"; f(&t!); }
""", 'ak\n'),
    "text_reference_copied_in_branch": ("""import std.io;
type V = &str;
fn f(a: &V!, c: bool) &str { const x: &str = if c { *a } else { "lit" }; *a = "new"; ret x; }
fn main() void { var t: &str = "old"; const r = f(&t!, true); io.println("{r}"); }
""", 'old\n'),
    "text_reference_copied_into_option": ("""import std.io;
type V = &str;
fn f(a: &V!) Option[&str] { const x: Option[&str] = Some(*a); *a = "new"; ret x; }
fn main() void { var t: &str = "old"; const r = f(&t!); match r { Some(v): io.println("{v}"), None: io.println("none") }; }
""", 'old\n'),
    # Batch 18 (plan C20jk, C20jl, C20jm, C20jn).
    "element_loan_released": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { var q: [i64; 2] = [1, 2]; const r = pi(&q[0]); io.println("{*r}"); q[0] = 9; io.println("{q[0]}"); }
""", '1\n9\n'),
    "element_reference_replaced": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { const x: i64 = 1; const y: i64 = 2; var q: [&i64; 2] = [&x, &y]; const r = pi(q[0]); q[0] = &y; io.println("{*r} {*q[0]}"); }
""", '1 2\n'),
    "grouped_references_stored": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { const w = 5 as i64; var a: Array[&i64] = Array.new(); a.push((&w)); a.push([&w][0]); a.push(hold(&w).r); io.println("{*a[0]} {*a[1]} {*a[2]}"); }
""", '5 5 5\n'),
    "temporary_holder_reference_stored": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { const w = 5 as i64; var b = B { r: &w }; if true { const t = hold(&w); setb(&b!, t.r); setb(&b!, (hold(&w)).r); } io.println("{*b.r}"); }
""", '5\n'),
    "element_loan_in_block": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { var q: [i64; 2] = [1, 2]; var s = 0 as i64; if true { const r = pi(&q[0]); s = *r; } q[0] = 9; io.println("{s} {q[0]}"); }
""", '1 9\n'),
    "element_value_copied": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { var q: [i64; 2] = [1, 2]; const n = *pi(&q[0]); q[0] = 9; io.println("{n} {q[0]}"); }
""", '1 9\n'),
    "grouped_views_stored": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { const o = "own{1}"; var out: Array[str] = Array.new(); if true { const s = S { t: o.as_str() }; out.push((s.t)); out.push([s.t][0]); out.push(S { t: o.as_str() }.t); } io.println("{out[0]} {out[1]} {out[2]}"); }
""", 'own1 own1 own1\n'),
    "unretained_element_reference": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { var q: [i64; 2] = [1, 2]; const z: i64 = 3; const r = first(&z, &q[0]); q[0] = 9; io.println("{*r} {q[0]}"); }
""", '3 9\n'),
    "generic_bitwise_literals": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w32(x: u32) u32 { ret x; }
fn o[T: Copy](x: T) T { ret x | 6; } fn main() void { io.println("={o(m(1))} {o(w32(8))}"); }
""", '=7 14\n'),
    "bitwise_widths": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w32(x: u32) u32 { ret x; }
const A: u8 = 1; const B: u8 = A | 6; fn main() void { const x: u32 = m(1) | w32(256); const r = &x; const y = *r | 1; const z = r | 1024; io.println("={B} {x} {y} {z}"); }
""", '=7 257 257 1281\n'),
    "bitwise_masks": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w32(x: u32) u32 { ret x; }
fn main() void { const x = m(255) & 0x0F; var h: u64 = 14695981039346656037; h = h ^ (m(7) as u64); h = h & 0xFFFFFFFFFFFFFFFF; const s = (m(3) as i32) & -2; const t = 0xFFFFFFFF & 0xF0F0F0F0F; io.println("={x} {h} {s} {t}"); }
""", '=15 14695981039346656034 2 252645135\n'),
    "bitwise_index": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w32(x: u32) u32 { ret x; }
fn main() void { const b = m(9); const q: usize = 4; const z = (b as usize | q) ^ 1; var a = [5, 6, 7]; io.println("={z} {a[z & 1]} {(b & 1) == 1}"); }
""", '=12 5 true\n'),
    "generic_bitwise_widths": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w32(x: u32) u32 { ret x; }
fn o[T: Copy](x: T, y: u32) T { ret x | y; } fn main() void { io.println("={o(w32(1), w32(256))}"); }
""", '=257\n'),
    "try_of_copy_field": ("""import std.io;
struct T { t: Option[i64], s: String }
struct P { t: Option[i64], n: i64 }
struct R { r: Result[i64, i64], s: String }
fn mk() T { ret T { t: Some(5), s: "a{1}" }; }
fn mp() P { ret P { t: Some(6), n: 1 }; }
fn f(w: T) Option[i64] { const x = w.t?; ret Some(x); } fn main() void { io.println("={f(mk()).unwrap()}"); }
""", '=5\n'),
    "try_of_copy_field_twice": ("""import std.io;
struct T { t: Option[i64], s: String }
struct P { t: Option[i64], n: i64 }
struct R { r: Result[i64, i64], s: String }
fn mk() T { ret T { t: Some(5), s: "a{1}" }; }
fn mp() P { ret P { t: Some(6), n: 1 }; }
fn f() Option[i64] { const w = mk(); const x = w.t?; const y = w.t?; ret Some(x + y); } fn main() void { io.println("={f().unwrap()}"); }
""", '=10\n'),
    "try_of_copy_element": ("""import std.io;
struct T { t: Option[i64], s: String }
struct P { t: Option[i64], n: i64 }
struct R { r: Result[i64, i64], s: String }
fn mk() T { ret T { t: Some(5), s: "a{1}" }; }
fn mp() P { ret P { t: Some(6), n: 1 }; }
fn f() Option[i64] { const a: [Option[i64]; 2] = [Some(3), Some(4)]; const x = a[0]?; ret Some(x); } fn main() void { io.println("={f().unwrap()}"); }
""", '=3\n'),
    "try_of_result_field": ("""import std.io;
struct T { t: Option[i64], s: String }
struct R { r: Result[i64, i64], s: String }
struct O { o: Option[String], s: String }
struct N { t: T, k: String }
fn f(w: R) Result[i64, i64] { const x = w.r?; ret Ok(x); } fn main() void { const s = "k{1}"; io.println("={f(R { r: Ok(5), s: s }).unwrap()}"); }
""", '=5\n'),
    "try_of_failed_result_field": ("""import std.io;
struct T { t: Option[i64], s: String }
struct R { r: Result[i64, i64], s: String }
struct O { o: Option[String], s: String }
struct N { t: T, k: String }
fn f(w: R) Result[i64, i64] { const x = w.r?; ret Ok(x); } fn main() void { const s = "k{1}"; match f(R { r: Err(5), s: s }) { Ok(v): io.println("ok"), Err(e): io.println("err {e}") }; }
""", 'err 5\n'),
    "try_of_owned_field": ("""import std.io;
struct T { t: Option[i64], s: String }
struct R { r: Result[i64, i64], s: String }
struct O { o: Option[String], s: String }
struct N { t: T, k: String }
fn f(w: O) Option[String] { const x = w.o?; ret Some(x); } fn main() void { const s = "k{1}"; const t = "t{2}"; io.println("={f(O { o: Some(t), s: s }).unwrap()}"); }
""", '=t2\n'),
    "try_of_nested_copy_field": ("""import std.io;
struct T { t: Option[i64], s: String }
struct R { r: Result[i64, i64], s: String }
struct O { o: Option[String], s: String }
struct N { t: T, k: String }
fn f(w: N) Option[i64] { const x = w.t.t?; const y = w.t.t?; ret Some(x + y); } fn main() void { const s = "k{1}"; const t = "t{2}"; io.println("={f(N { t: T { t: Some(4), s: s }, k: t }).unwrap()}"); }
""", '=8\n'),
    "try_of_two_arguments": ("""import std.io;
struct T { t: Option[i64], s: String }
struct R { r: Result[i64, i64], s: String }
struct O { o: Option[String], s: String }
struct N { t: T, k: String }
fn two(a: String, b: String) String { ret a + b; } fn f(o: Option[String], p: Option[String]) Option[String] { ret Some(two(o?, p?)); } fn mk(n: i64) Option[String] { ret Some("v{n}"); } fn main() void { io.println("={f(mk(1), mk(2)).unwrap()} {f(mk(1), None).is_none()} {f(None, mk(3)).is_none()}"); }
""", '=v1v2 true true\n'),
    # Batch 18 review: parts of temporaries, bitwise literals.
    "field_read_through_get_ref": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }
fn sift(d: Array[B]) Array[&W] { var o: Array[&W] = Array.new(); var i: usize = 0; for i < d.len() { if d.get_ref(i).k == 1 { o.push(d.get_ref(i).r); } i += 1; } ret o; }
fn main() void {
    const x = mt(1); var d: Array[B] = Array.new(); d.push(B { r: &x, k: 1 }); const o = sift(d); io.println("{o[0].s}");
}
""", 'text1\n'),
    "field_read_through_get_ref_then_push": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    const x = mt(1); var d: Array[B] = Array.new(); d.push(hold(&x)); var o: Array[&W] = Array.new(); o.push(d.get_ref(0).r); d.push(hold(&x)); io.println("{o[0].s}");
}
""", 'text1\n'),
    "field_read_through_reference_to_local": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    const x = mt(1); var a: Array[&W] = Array.new(); if true { const h = hold(&x); a.push((&h).r); a.push([&h][0].r); } io.println("{a[1].s}");
}
""", 'text1\n'),
    "element_read_through_slice_temporary": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    const x = mt(1); var a: Array[&W] = Array.new(); if true { const h = [&x, &x]; a.push(h.view(0, 1)[0]); } io.println("{a[0].s}");
}
""", 'text1\n'),
    "one_reference_of_temporary": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    const x = mt(1); var a: Array[&W] = Array.new(); if true { const y = mt(2); a.push(H2 { r: &x, q: &y }.r); a.push([&x, &y][0]); a.push(Hn { b: B { r: &x, k: 1 }, q: &y }.b.r); a.push([B { r: &x, k: 1 }, B { r: &y, k: 1 }][0].r); } io.println("{a[3].s}");
}
""", 'text1\n'),
    "write_through_reference_of_temporary": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var z = mt(1); var w = mt(5); var b = M { r: &z! }; b.r = M { r: &w! }.r; b.r.n = 9; io.println("{b.r.n}");
}
""", '9\n'),
    "stored_exclusive_reference_of_call": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var z = mt(1); var w = mt(5); var b = M { r: &z! }; setb(&b!, holdm(&w!).r); bump(b.r); io.println("{b.r.n}");
}
""", '6\n'),
    "exclusive_field_of_call": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var z = mt(1); var w = mt(5); var b = M { r: &z! }; b.r = holdm(&w!).r; bump(b.r); const q = b.r; q.n += 1; io.println("{q.n}");
}
""", '7\n'),
    "loans_of_temporary_parts_end": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var w = mt(5); two(B { r: &w, k: 1 }.r, w.n); bump(M { r: &w! }.r); bump([&w!][0]); bump(holdm(&w!).r); io.println("{w.n}");
}
""", 'text5 5\n8\n'),
    "parameter_reference_of_temporary": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }
fn pull(w: &W) Array[&W] { var v: Array[&W] = Array.new(); const y = mt(3); v.push(H2 { r: w, q: &y }.r); ret v; }
fn main() void {
    const x = mt(1); const o = pull(&x); io.println("{o[0].s}");
}
""", 'text1\n'),
    "separate_exclusive_parts": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var n = mt(1); var m = mt(2); both(M { r: &n! }.r, M { r: &m! }.r); mix(B { r: &n, k: 1 }.r, &m!); io.println("{n.n} {m.s}");
}
""", '1\ntext1\n1 new2\n'),
    "bitwise_powers_and_branches": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w(x: i64) i64 { ret x; }
fn s(x: i16) i16 { ret x; }
fn k[T](x: T) T { ret (2 ** 10) | x; }
fn k2[T](x: T) T { ret x & (2 ** 4 - 1); }
fn k3[T](x: T, c: bool) T { ret x | (if c { 1 } else { 300 }); }
fn main() void {
    const a: u8 = m(21) & (2 ** 4 - 1); const b: i16 = s(20) | (if a > 2 { 1 } else { 2 }); const c: i16 = (if a > 2 { 1 } else { 2 }) | s(20); io.println("{a} {b} {c}");
}
""", '5 21 21\n'),
    "generic_bitwise_powers": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w(x: i64) i64 { ret x; }
fn s(x: i16) i16 { ret x; }
fn k[T](x: T) T { ret (2 ** 10) | x; }
fn k2[T](x: T) T { ret x & (2 ** 4 - 1); }
fn k3[T](x: T, c: bool) T { ret x | (if c { 1 } else { 300 }); }
fn main() void {
    io.println("{k[i64](w(1))} {k2[u64](21)} {k2[u8](m(21))} {k3[i64](4, true)} {m(1) | (2 ** 3)}");
}
""", '1025 5 5 5 9\n'),
    "bitwise_literal_branches": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn main() void {
    const a: u8 = m(4) | (if m(1) > 2 { 1 } else { 2 }); io.println("{a}");
}
""", '6\n'),
    # Batch 12 review: hooked types, fields and parenthesised conversions in
    # receiver arms.
    "receiver_arm_yields_a_hooked_binding": ("""import std.io;
struct Hk { s: String }
impl Hk { fn g(self: &Hk) usize { ret self.s.len(); } fn free(self: Hk) void { io.println("free"); } }
enum My { M(String), O }
fn hk() Hk { ret Hk { s: String.from("hook") }; }
fn main() void {
    const a = (match Some(hk()) { Some(v): v, None: hk() }).g(); io.println("{a}");
    const b = (match My.M(String.from("abcdefg")) { M(s): s, O: String.from("n") }).len(); io.println("{b}");
}
""", 'free\n4\n7\n'),
    "receiver_arm_builds_in_parentheses": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }
struct St { s: String, k: i64 }
impl St { fn g(self: &St) &str { ret self.s.as_str(); } fn eat(self: St) usize { ret self.s.len(); } fn cl(self: &St) St { ret St { s: String.from("clone"), k: self.k + 1 }; } fn up(self: &St!) i64 { self.k += 1; ret self.k; } fn two(self: &St, n: i64) &str { ret self.s.as_str(); } }
fn st(b: bool) Result[St, String] { if b { ret Err(String.from("bad")); } ret Ok(St { s: String.from("okst"), k: 1 }); }
fn ns() St { ret St { s: String.from("newst"), k: 5 }; }
fn os(b: bool) Option[St] { if b { ret Some(ns()); } ret None; }
fn od(b: bool) Option[dyn Mu] { if b { ret Some(one()); } ret None; }
fn boom(b: bool) i64 { if b { panic("boom"); } ret 1; }
enum F { Y, N(String) }
impl Display for F { fn to_string(self: &F) String { ret match self { F.Y: String.from("Y"), F.N(ref s): String.from("N") }; } }
impl F { fn nm(self: &F) &str { ret "nm"; } fn ea(self: F) i64 { ret 3; } }
fn mkk() K { ret K { s: String.from("mkk"), k: 2 }; }
fn main() void { const c = true; io.println((if !c { one() } else { ((mkk())) }).nx()); const d: dyn Mu = (mkk()); io.println(d.nx()); io.println((match od(true) { Some(v): ((v)), None: one() }).nx()); io.println((match os(true) { Some(v): (v), None: ns() }).g()); }
""", 'mkk\nmkk\ncccc\nnewst\n'),
    "receiver_arm_yields_an_array_binding": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }
struct St { s: String, k: i64 }
impl St { fn g(self: &St) &str { ret self.s.as_str(); } fn eat(self: St) usize { ret self.s.len(); } fn cl(self: &St) St { ret St { s: String.from("clone"), k: self.k + 1 }; } fn up(self: &St!) i64 { self.k += 1; ret self.k; } fn two(self: &St, n: i64) &str { ret self.s.as_str(); } }
fn st(b: bool) Result[St, String] { if b { ret Err(String.from("bad")); } ret Ok(St { s: String.from("okst"), k: 1 }); }
fn ns() St { ret St { s: String.from("newst"), k: 5 }; }
fn os(b: bool) Option[St] { if b { ret Some(ns()); } ret None; }
fn od(b: bool) Option[dyn Mu] { if b { ret Some(one()); } ret None; }
fn boom(b: bool) i64 { if b { panic("boom"); } ret 1; }
enum F { Y, N(String) }
impl Display for F { fn to_string(self: &F) String { ret match self { F.Y: String.from("Y"), F.N(ref s): String.from("N") }; } }
impl F { fn nm(self: &F) &str { ret "nm"; } fn ea(self: F) i64 { ret 3; } }
struct Hp { s: String, d: dyn Mu, k: Array[String] } fn hp() Hp { var a: Array[String] = Array.new(); a.push(String.from("ael")); ret Hp { s: String.from("hps"), d: one(), k: a }; }
fn main() void { const c = true; io.println("{(match hp() { Hp { s, d, k }: k }).len()}"); }
""", '1\n'),
    "receiver_arm_yields_a_field_of_a_binding": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }
struct St { s: String, k: i64 }
impl St { fn g(self: &St) &str { ret self.s.as_str(); } fn eat(self: St) usize { ret self.s.len(); } fn cl(self: &St) St { ret St { s: String.from("clone"), k: self.k + 1 }; } fn up(self: &St!) i64 { self.k += 1; ret self.k; } fn two(self: &St, n: i64) &str { ret self.s.as_str(); } }
fn st(b: bool) Result[St, String] { if b { ret Err(String.from("bad")); } ret Ok(St { s: String.from("okst"), k: 1 }); }
fn ns() St { ret St { s: String.from("newst"), k: 5 }; }
fn os(b: bool) Option[St] { if b { ret Some(ns()); } ret None; }
fn od(b: bool) Option[dyn Mu] { if b { ret Some(one()); } ret None; }
fn boom(b: bool) i64 { if b { panic("boom"); } ret 1; }
enum F { Y, N(String) }
impl Display for F { fn to_string(self: &F) String { ret match self { F.Y: String.from("Y"), F.N(ref s): String.from("N") }; } }
impl F { fn nm(self: &F) &str { ret "nm"; } fn ea(self: F) i64 { ret 3; } }

fn main() void { const c = true; io.println((match st(false) { Ok(v): v.s, Err(e): String.from("x") }).as_str()); }
""", 'okst\n'),
    # Batch 13: user `Display` through type parameters and generic impls
    # (C20ic), alias impls (C20ie), slices of `Copy` elements (C20if).
    "display_of_a_type_parameter": ("""import std.io;
struct K { n: i64 }
impl Display for K { fn to_string(self: &K) String { ret String.from("k"); } }
fn sh[T: Display](x: T) void { io.println("{x}"); }
fn main() void { sh(K { n: 1 }); sh(3); }
""", 'k\n3\n'),
    "to_string_through_a_display_bound": ("""import std.io;
struct K { n: i64 }
impl Display for K { fn to_string(self: &K) String { ret String.from("k"); } }
fn sh[C: Display](c: C) void { const s = c.to_string(); io.println(s.as_str()); }
fn main() void { sh(K { n: 1 }); }
""", 'k\n'),
    "display_of_a_generic_impl": ("""import std.io;
struct Q[T] { v: T }
impl Display for Q[T] { fn to_string(self: &Q[T]) String { ret String.from("q"); } }
fn main() void { const q = Q { v: 1 }; io.println("{q}"); io.println("{}", q); }
""", 'q\nq\n'),
    "display_of_a_concrete_impl_through_a_bound": ("""import std.io;
struct Q[T] { v: T }
impl Display for Q[i64] { fn to_string(self: &Q[i64]) String { ret "i{self.v}"; } }
fn sh[T: Display](x: T) String { ret "[{x}]"; }
fn main() void { const a = Q { v: 1 as i64 }; io.println("{a} {sh(Q { v: 2 as i64 })}"); }
""", 'i1 [i2]\n'),
    "nested_display_instances": ("""import std.io;
struct Q[T: Display] { v: T }
impl Display for Q[T] { fn to_string(self: &Q[T]) String { ret "<{self.v}>"; } }
struct K { s: String }
impl Display for K { fn to_string(self: &K) String { ret "k{self.s}"; } }
@derive(Copy) enum E { A, B }
impl Display for E { fn to_string(self: &E) String { ret match self { A: String.from("A"), B: String.from("B") }; } }
fn sh[T: Display](x: T) String { ret "[{x}]"; }
fn rf[T: Display](x: &T) String { ret "({x})"; }
fn ts[T: Display](x: &T) String { ret x.to_string(); }
fn nest[T: Display](x: T) String { const q = Q { v: x }; ret "n{q}"; }
fn main() void {
    io.println(sh(K { s: String.from("a") }).as_str()); io.println(sh(E.B).as_str()); io.println(sh(3).as_str()); io.println(sh("t").as_str()); io.println(sh(Q { v: 5 }).as_str());
    const k = K { s: String.from("z") }; const n = 7; const e = E.A;
    io.println("{} {} {k} {} {} {}", rf(&k), ts(&k), sh(&k), ts(&n), ts(&e));
    io.println("{} {} {}", nest(4), nest(K { s: String.from("n") }), nest(Q { v: E.B }));
    const qq = Q { v: Q { v: K { s: String.from("d") } } };
    io.println("{qq} {}", qq);
    for i : 0..2 { io.println("{}", sh(Q { v: i })); }
}
""", '[ka]\n[B]\n[3]\n[t]\n[<5>]\n(kz) kz kz [kz] 7 A\nn<4> n<kn> n<<B>>\n<<kd>> <<kd>>\n[<0>]\n[<1>]\n'),
    "trait_impl_for_an_alias": ("""import std.io;
trait Sh { fn n(self: &Self) i64; }
struct Q[T] { v: T }
type QI = Q[String];
impl Sh for QI { fn n(self: &QI) i64 { ret 3; } }
fn main() void { const q = Q { v: String.from("a") }; io.println("{q.n()}"); }
""", '3\n'),
    "inherent_impls_for_aliases": ("""import std.io;
struct Q[T] { v: T }
type QI = Q[i64];
struct W { a: i64 }
type WA = W;
impl QI { fn n(self: &QI) i64 { ret 3; } }
impl WA { fn m(self: &WA) i64 { ret 4; } }
fn main() void { const q = Q { v: 1 as i64 }; io.println("{q.n()}"); const w = W { a: 1 }; io.println("{w.m()}"); }
""", '3\n4\n'),
    "static_call_through_a_reference_argument": ("""import std.io;
trait Mk { @associated fn make() i64; }
struct Q[T] { v: T }
impl Mk for Q[i64] { @associated fn make() i64 { ret 4; } }
fn f[T: Mk](x: T) i64 { ret T.make(); }
fn main() void { io.println("{f(Q { v: 1 as i64 })}"); const r = Q { v: 1 as i64 }; io.println("{f(&r)}"); }
""", '4\n4\n'),
    "loops_over_slices_of_copy_elements": ("""import std.io;
@derive(Copy) struct P { a: i64, b: i64 }
@derive(Copy) enum E { X, Y(i64) }
fn s(xs: &[P]) i64 { var t = 0 as i64; for p : xs { t += p.a + p.b; } ret t; }
fn m(xs: &[P]) i64 { var t = 0 as i64; for i, p : xs { p.a += 10; t += p.a * (i as i64 + 1); } ret t; }
fn keep(xs: &[P]) Array[P] { var out: Array[P] = Array.new(); for p : xs { out.push(p); } ret out; }
fn e(xs: &[E]) i64 { var t = 0 as i64; for v : xs { t += match v { X: 1, Y(n): n }; } ret t; }
fn c[T: Copy](xs: &[T]) Array[T] { var out: Array[T] = Array.new(); for p : xs { const q = p; out.push(q); } ret out; }
fn first(xs: &[P]) P { for p : xs { ret p; } ret P { a: 0, b: 0 }; }
fn go(...xs: P) void {
    io.println("{} {} {}", s(&xs), m(&xs), s(&xs));
    const k = keep(&xs); io.println("{} {}", k.len(), k.get_ref(1).b);
    const g = c(&xs); io.println("{} {}", g.len(), g.get_ref(0).a);
    const f = first(&xs); io.println("{}", f.b + xs[0].a);
}
fn ge(...xs: E) void { io.println("{}", e(&xs)); }
fn main() void { go(P { a: 1, b: 2 }, P { a: 3, b: 4 }); ge(E.X, E.Y(5)); }
""", '10 37 10\n2 4\n2 1\n3\n6\n'),
    # Batch 12: unit variants read in place (C20el); what the arms of a match
    # receiver take, build or lend (C20ia, C20ib).
    "unit_variants_shown": ("""import std.io;
@derive(Copy) enum F { X, Y }
impl Display for F { fn to_string(self: &F) String { ret String.from("f"); } }
fn main() void { io.println("{}", F.Y); const s = F.Y.to_string(); io.println("{s} {F.X}"); }
""", 'f\nf f\n'),
    "unit_variants_as_receivers": ("""import std.io;
@derive(Copy) enum F { X, Y }
impl Display for F { fn to_string(self: &F) String { ret String.from("f"); } }
impl F { fn n(self: &F) i64 { ret 1; } fn me(self: F) i64 { ret 2; } }
enum O { N, S(String) } impl O { fn e(self: &O) bool { ret true; } fn t(self: O) bool { ret true; } }
fn main() void { io.println("{F.X.n()} {F.X.me()} {F.Y} {O.N.e()} {O.N.t()} {} {}", F.X, F.Y.n()); const o: Option[String] = None; io.println("{o.is_some()}"); for i : 0..3 { io.println("{(if i == 1 { F.X } else { F.Y }).n()}"); } }
""", '1 2 f true true f 1\nfalse\n1\n1\n1\n'),
    "receiver_arm_builds_a_trait_object": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn ea(self: Self) usize; }
struct K { s: String }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn ea(self: K) usize { ret self.s.len(); } }
fn one() dyn Mu { ret K { s: String.from("cccc") }; }
fn k() K { ret K { s: String.from("kk") }; }
fn main() void { for c : [true, false] { io.println((if c { one() } else { k() }).nx()); io.println((match c { false: one(), _: K { s: String.from("abc") } }).nx()); const n = (if c { one() } else { k() }).ea(); io.println("{n}"); io.println((match Some(k()) { Some(v): v, None: k() }).nx()); } }
""", 'cccc\nabc\n4\nkk\nkk\ncccc\n2\nkk\n'),
    "receiver_arm_lends_a_local_beside_a_consumed_value": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }

fn main() void { const c = true; const x = one(); const n = (match tr(false) { Ok(v): v, Err(e): x }).nx().len(); io.println("{n}"); const m = (match tr(true) { Ok(v): v, Err(e): x }).nx().len(); io.println("{m} {x.nx()}"); }
""", '4\n4 cccc\n'),
    "receiver_arm_yields_an_outer_binding": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }

fn main() void { const c = true; const v = (match tr(false) { Ok(v): (match c { true: v, _: one() }), Err(e): one() }).nx().len(); io.println("{v}"); }
""", '4\n'),
    "receiver_arm_lends_a_local_by_value": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }

fn main() void { const c = true; const x = one(); const n = (match tr(false) { Ok(v): v, Err(e): x }).ea(); io.println("{n}"); const y = one(); const z = (match tr(true) { Ok(v): v, Err(e): y }).ea(); io.println("{z}"); }
""", '4\n4\n'),
    "receiver_arm_yields_a_struct_binding": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }

fn main() void { const c = true; const s = K { s: String.from("con"), k: 1 }; io.println((match Some(K { s: String.from("kk"), k: 1 }) { Some(v): v, None: K { s: String.from("zz"), k: 2 } }).nx()); io.println((if c { s } else { K { s: String.from("zz"), k: 2 } }).nx()); }
""", 'kk\ncon\n'),
    "bounds_of_a_partly_concrete_impl": ("""import std.io;
struct P[K, V] { k: K, v: V }
impl P[f64, V] { fn g(self: &P[f64, V]) f64 { ret self.k; } }
struct Q[K, V: Copy] { k: K, v: V }
impl Q[f64, V] { fn g(self: &Q[f64, V]) V { ret self.v; } }
impl Q[String, V] { fn h(self: &Q[String, V]) V { ret self.v; } }
fn main() void { const q = Q { k: String.from("a"), v: 3 }; io.println("{q.h()}"); const r = Q { k: 1.5, v: 4 }; io.println("{r.g()}"); }
""", '3\n4\n'),
    "forwarded_display_values": ("""import std.io;
fn lg(...vals: Display) void { io.println("one {}", ...vals); }
fn main() void { lg("x"); }
""", 'one x\n'),
    # Batch 11 review: a changed loop variable owns a copy; a variadic tail
    # of `Copy` values outlives a loop over it (C20hz).
    "closure_replaces_a_copy_loop_variable": ("""import std.io;
fn bump(i: &i64!) i64 { *i += 10; ret *i; }
fn app(s: &String!) void { s.push_str("+x"); }
struct W { n: i64, s: String }
fn arr() Array[String] { var a: Array[String] = Array.new(); a.push(String.from("one long string")); a.push(String.from("two long string")); a.push(String.from("three long string")); ret a; }
@derive(Copy) struct Pt { x: i64, y: i64 } @derive(Copy) enum E { A, B(i64) } fn seto(o: &Option[i64]!) void { *o = Some(9); }
fn main() void { for o : [Some(1), None] { (|| o = Some(7))(); io.println("{o.unwrap()}"); } }
""", '7\n7\n'),
    "reference_replaces_a_copy_loop_variable": ("""import std.io;
fn bump(i: &i64!) i64 { *i += 10; ret *i; }
fn app(s: &String!) void { s.push_str("+x"); }
struct W { n: i64, s: String }
fn arr() Array[String] { var a: Array[String] = Array.new(); a.push(String.from("one long string")); a.push(String.from("two long string")); a.push(String.from("three long string")); ret a; }
@derive(Copy) struct Pt { x: i64, y: i64 } @derive(Copy) enum E { A, B(i64) } fn seto(o: &Option[i64]!) void { *o = Some(9); }
fn main() void { for o : [Some(1 as i64), None] { seto(&o!); io.println("{o.unwrap()}"); } }
""", '9\n9\n'),
    "changed_loop_variable_of_an_array": ("""import std.io;
fn bump(i: &i64!) i64 { *i += 10; ret *i; }
fn app(s: &String!) void { s.push_str("+x"); }
struct W { n: i64, s: String }
fn arr() Array[String] { var a: Array[String] = Array.new(); a.push(String.from("one long string")); a.push(String.from("two long string")); a.push(String.from("three long string")); ret a; }
@derive(Copy) struct Pt { x: i64, y: i64 } @derive(Copy) enum E { A, B(i64) } fn seto(o: &Option[i64]!) void { *o = Some(9); }
fn main() void { const xs = [Pt { x: 1, y: 2 }, Pt { x: 3, y: 4 }]; for p : xs { (|| p.x = 50)(); (|| p = Pt { x: 8, y: 9 })(); io.println("{p.x}"); } io.println("{xs[0].x} {xs[1].y}"); for p : xs { (|| p.x = 50)(); } io.println("{xs[0].x}"); }
""", '8\n8\n1 4\n1\n'),
    "changed_loop_variable_of_a_borrowed_array": ("""import std.io;
fn bump(i: &i64!) i64 { *i += 10; ret *i; }
fn app(s: &String!) void { s.push_str("+x"); }
struct W { n: i64, s: String }
fn arr() Array[String] { var a: Array[String] = Array.new(); a.push(String.from("one long string")); a.push(String.from("two long string")); a.push(String.from("three long string")); ret a; }
@derive(Copy) struct Pt { x: i64, y: i64 } @derive(Copy) enum E { A, B(i64) } fn seto(o: &Option[i64]!) void { *o = Some(9); }
fn main() void { var a: Array[Option[i64]] = Array.new(); a.push(Some(1)); a.push(None); for o : &a { (|| o = Some(7))(); } io.println("{a[0].unwrap()}"); for o : a { (|| o = Some(7))(); io.println("{o.unwrap()}"); } }
""", '1\n7\n7\n'),
    "loop_variable_field_write_stays_in_the_loop": ("""import std.io;
fn bump(i: &i64!) i64 { *i += 10; ret *i; }
fn app(s: &String!) void { s.push_str("+x"); }
struct W { n: i64, s: String }
fn arr() Array[String] { var a: Array[String] = Array.new(); a.push(String.from("one long string")); a.push(String.from("two long string")); a.push(String.from("three long string")); ret a; }
@derive(Copy) struct Pt { x: i64, y: i64 } fn sx(p: &Pt!) void { p.x = 60; }
fn main() void { var a: Array[Pt] = Array.new(); a.push(Pt { x: 1, y: 2 }); for p : &a { p.x = 50; } io.println("{a[0].x}"); }
""", '1\n'),
    "variadic_tail_read_after_a_loop": ("""import std.io;
fn bump(i: &i64!) i64 { *i += 10; ret *i; }
fn app(s: &String!) void { s.push_str("+x"); }
struct W { n: i64, s: String }
fn arr() Array[String] { var a: Array[String] = Array.new(); a.push(String.from("one long string")); a.push(String.from("two long string")); a.push(String.from("three long string")); ret a; }
@derive(Copy) struct Pt { x: i64, y: i64 } fn sx(p: &Pt!) void { p.x = 60; } fn f(...xs: Pt) void { for p : xs { io.println("{p.x}"); } io.println("{xs[0].x}"); }
fn main() void { f(Pt { x: 1, y: 2 }); }
""", '1\n1\n'),
    "methods_and_nested_arrays_of_loop_variables": ("""import std.io;
@derive(Copy) struct W { n: i64 }
impl W { fn reset(self: &W!) void { *self = W { n: 0 }; } }
fn f(...xs: W) i64 { for w : xs { w.reset(); } ret xs[0].n; }
fn main() void {
    var a: Array[W] = Array.new(); a.push(W { n: 4 }); a.push(W { n: 6 });
    for i, w : &a { w.reset(); if i == 0 { continue; } io.println("{w.n} {a[1].n}"); break; }
    for r : [[Some(1), None], [Some(2), None]] { r[0] = Some(7); io.println("{r[0].unwrap()}"); }
    for w : [W { n: 3 }] { io.println("{(w = W { n: 9 }).n} {w.n}"); }
    io.println("{f(W { n: 5 })}");
}
""", '0 6\n7\n7\n9 9\n5\n'),
    "receiver_arm_moves_a_binding": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }

fn main() void { const c = true; io.println((match tr(false) { Ok(v): v, Err(e): one() }).nx()); }
""", 'cccc\n'),
    "receiver_arm_moves_a_guarded_binding": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; fn ea(self: Self) usize; fn ot(self: &Self) dyn Mu; fn tk(self: Self) dyn Mu; fn n(self: &Self) i64; fn ar(self: &Self) [&str; 2]; }
struct K { s: String, k: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } fn ea(self: K) usize { ret self.s.len(); } fn ot(self: &K) dyn Mu { ret K { s: String.from("other"), k: self.k + 1 }; } fn tk(self: K) dyn Mu { ret K { s: String.from("taken"), k: self.k + 10 }; } fn n(self: &K) i64 { ret self.k; } fn ar(self: &K) [&str; 2] { ret [self.s.as_str(), "lit"]; } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), k: 1 }, K { s: String.from("bbbb"), k: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), k: 1 }; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), k: 1 }; } }
struct H { d: dyn Mu, s: String, a: [dyn Mu; 2] }
fn mkh() H { ret H { d: one(), s: String.from("hstr"), a: mk() }; }
fn len(s: &str) usize { ret s.len(); }
fn l2(s: &str, n: i64) usize { ret s.len() + n as usize; }
fn er(b: bool) Result[i64, String] { if b { ret Err(String.from("bad")); } ret Ok(3); }
fn tr(b: bool) Result[dyn Mu, String] { if b { ret Err(String.from("bad")); } ret Ok(one()); }

fn main() void { const c = true; const n = (match Some(one()) { Some(v) if v.n() == 1: v, _: one() }).nx().len(); io.println("{n}"); }
""", '4\n'),
    # Batch 11: loops over `&[T]` (C20fd), closures changing loop variables
    # (C20eo) or outer ones in a loop header (C20ep), user Display (C20eh).
    "loop_over_a_slice_reference": ("""import std.io;
fn sum(xs: &[i64]) i64 { var t = 0 as i64; for x : xs { t += x; } ret t; }
fn go(...xs: i64) i64 { ret sum(&xs); }
fn main() void { io.println("{go(1, 2, 3)}"); }
""", '6\n'),
    "indexed_loop_over_a_slice_reference": ("""import std.io;
struct H { xs: &[i64] }
fn sum(xs: &[i64]) i64 { var t = 0 as i64; for i, x : xs { t += x * i as i64; } ret t; }
fn tl(xs: &[str]) usize { var t = 0 as usize; for x : xs { t += x.len(); } ret t; }
fn mx(xs: &[i64]!) i64 { var t = 0 as i64; for x : xs { t += x; } ret t; }
fn a(...xs: i64) i64 { ret sum(&xs); }
fn b(...xs: str) usize { ret tl(&xs); }
fn main() void { io.println("{} {} {}", a(1, 2, 3), b("ab", "c"), a()); }
""", '8 3 0\n'),
    "closure_changes_a_loop_variable": ("""import std.io;
fn bump(i: &i64!) void { *i += 10; }
fn main() void { const xs = [1 as i64, 2]; for r : xs { const f = || bump(&r!); f(); io.println("{r}"); } }
""", '11\n12\n'),
    "closures_change_copies_in_loops": ("""import std.io;
fn bump(i: &i64!) i64 { *i += 10; ret *i; }
@derive(Copy) struct W { n: i64 } impl W { fn b(self: &W!) void { self.n += 1; } }
fn main() void { for i : 0..3 { const k = i as i64; var m = k; const f = || bump(&m!); f(); io.println("{m}"); }
  const ws = [W { n: 1 }, W { n: 5 }]; for w : ws { const g = || (&w!).b(); g(); g(); io.println("{w.n}"); } }
""", '10\n11\n12\n3\n7\n'),
    "closure_in_a_loop_header_changes_an_outer_variable": ("""import std.io;
fn bump(i: &i64!) i64 { *i += 10; ret *i; }
fn main() void { var j = 0 as i64; for var i = 0 as i64; i < 3; i += (|| bump(&j!))() - 9 { } io.println("{j}"); }
""", '20\n'),
    "placeholder_of_a_user_display_type": ("""import std.io;
struct V { n: i64 }
impl Display for V { fn to_string(self: &V) String { ret "V{self.n}"; } }
@derive(Copy) enum E { A, B(i64) }
impl Display for E { fn to_string(self: &E) String { ret match *self { A: String.from("A"), B(k): "B{k}" }; } }
fn mk(n: i64) V { ret V { n: n }; }
fn main() void { const v = V { n: 1 }; const r = &v; io.println("{v} {r} {mk(4)} {}", v); const s = "<{v}>"; io.println(s.as_str()); const e = E.B(3); io.println("{e} {v.n}"); const o = 5; io.println("{o:x} {true} {2.5}"); }
""", 'V1 V1 V4 V1\n<V1>\nB3 1\n5 true 2.5\n'),
    "placeholder_of_a_type_parameter_shown": ("""import std.io;
fn sh[T](x: T) void { io.println("{x}"); }
fn main() void { sh(3); sh("s"); sh(2.5); sh(true); sh(String.from("own")); }
""", '3\ns\n2.5\ntrue\nown\n'),
    # Batch 10 review: a view out of a temporary trait object lives to the end
    # of the expression (C20hv); static methods and bounds of partly concrete
    # impls take the impl's own parameters (C20hw).
    "view_of_a_temporary_trait_object": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; }
struct K { s: String, n: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), n: 1 }, K { s: String.from("bbbb"), n: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), n: 1 }; }
fn plain() [K; 2] { ret [K { s: String.from("aaaa"), n: 1 }, K { s: String.from("bbbb"), n: 5 }]; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), n: 1 }; } }
fn len(s: &str) usize { ret s.len(); }
fn main() void { io.println("{one().nx()}"); }
""", 'cccc\n'),
    "view_of_a_user_index_trait_object": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; }
struct K { s: String, n: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), n: 1 }, K { s: String.from("bbbb"), n: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), n: 1 }; }
fn plain() [K; 2] { ret [K { s: String.from("aaaa"), n: 1 }, K { s: String.from("bbbb"), n: 5 }]; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), n: 1 }; } }
fn len(s: &str) usize { ret s.len(); }
fn main() void { const b = Bx { q: 1 }; io.println(b[0].nx()); }
""", 'ixix\n'),
    "views_of_temporary_array_trait_objects": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn rf(self: &Self) &String; fn vw(self: &Self) Option[&str]; }
struct K { s: String, n: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn rf(self: &K) &String { ret &self.s; } fn vw(self: &K) Option[&str] { ret Some(self.s.as_str()); } }
fn mk() [dyn Mu; 2] { ret [K { s: String.from("aaaa"), n: 1 }, K { s: String.from("bbbb"), n: 5 }]; }
fn one() dyn Mu { ret K { s: String.from("cccc"), n: 1 }; }
fn plain() [K; 2] { ret [K { s: String.from("aaaa"), n: 1 }, K { s: String.from("bbbb"), n: 5 }]; }
struct Bx { q: i64 }
impl Index[usize, dyn Mu] for Bx { fn index(self: &Bx, i: usize) dyn Mu { ret K { s: String.from("ixix"), n: 1 }; } }
fn len(s: &str) usize { ret s.len(); }
fn main() void { const n = mk()[1].nx().len(); const e = mk()[1].nx() == mk()[0].nx(); io.println("{n} {e}"); }
""", '4 false\n'),
    "static_method_of_a_partly_concrete_impl": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct N { n: i64 }
struct P[X, Y] { a: X, b: Y }
struct Q[T] { v: T }
struct R[X, Y: Sh] { a: X, b: Y }
impl P[B, i64] { fn mk(x: B) P[B, i64] { ret P { a: x, b: 7 }; } }
fn w1[T](x: T) P[T, i64] { ret P.mk(x); }
fn main() void { const z = w1(5 as i64); io.println("{z.a} {z.b}"); }
""", '5 7\n'),
    "static_method_binding_the_second_parameter": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct N { n: i64 }
struct P[X, Y] { a: X, b: Y }
struct Q[T] { v: T }
struct R[X, Y: Sh] { a: X, b: Y }
impl P[i64, B] { fn cnt(x: &B) i64 { ret 7; } }
fn w1[T](x: &T) i64 { ret P.cnt(x); }
fn main() void { const k = 5 as i64; const s = String.from("q"); io.println("{w1(&k)} {w1(&s)}"); }
""", '7 7\n'),
    "generic_static_method_of_a_concrete_impl": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct N { n: i64 }
struct P[X, Y] { a: X, b: Y }
struct Q[T] { v: T }
struct R[X, Y: Sh] { a: X, b: Y }
impl Q[String] { fn mk(n: i64) Q[String] { ret Q { v: String.from("made") }; } fn mg[C](c: C, s: str) Q[String] { ret Q { v: String.from(s) }; } }
fn w1[T](x: T) usize { const q = Q.mk(3); const z = Q.mg(x, "abcde"); ret q.v.len() * 10 + z.v.len(); }
fn main() void { io.println("{w1(5)}"); const d = w1(String.from("x")); const e = w1("st"); io.println("{d} {e}"); }
""", '45\n45 45\n'),
    "type_bounds_apply_by_position": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct N { n: i64 }
struct P[X, Y] { a: X, b: Y }
struct Q[T] { v: T }
struct R[X, Y: Sh] { a: X, b: Y }
struct G[X: Sh, Y] { a: X, b: Y }
impl G[A, X] { fn m(self: &G[A, X]) i64 { ret self.a.n; } }
fn main() void { const r = G { a: A { n: 4 }, b: String.from("s") }; io.println("{r.m()}"); }
""", '4\n'),
    "method_parameter_named_like_a_bounded_one": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct N { n: i64 }
struct P[X, Y] { a: X, b: Y }
struct Q[T] { v: T }
struct R[X, Y: Sh] { a: X, b: Y }
impl R[i64, B] { fn m[Y](self: &R[i64, B], y: Y) i64 { ret self.a; } }
fn main() void { const r = R { a: 3 as i64, b: A { n: 4 } }; io.println("{r.m(5 as i64)}"); }
""", '3\n'),
    "impl_parameter_named_like_a_bounded_one": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct N { n: i64 }
struct P[X, Y] { a: X, b: Y }
struct Q[T] { v: T }
struct R[X, Y: Sh] { a: X, b: Y }
impl R[Y, A] { fn m(self: &R[Y, A], s: str) i64 { ret self.b.sh() + s.len() as i64; } }
fn main() void { const r = R { a: 3 as i64, b: A { n: 4 } }; const k = r.m("abc"); io.println("{k}"); }
""", '7\n'),
    "static_generic_methods_pick_their_own_instance": ("""import std.io;
struct Q[T] { v: T }
impl Q[String] { fn mg[C](c: C, s: str) Q[String] { ret Q { v: String.from(s) }; } }
impl Q[T] { fn wr[C](v: T, c: C) Q[T] { ret Q { v: v }; } fn nw(v: T) Q[T] { ret Q { v: v }; } }
fn main() void { const a = Q.mg(5, "ab"); const b = Q.mg(String.from("x"), "abc"); const c = Q.mg("st", "abcd"); io.println("{a.v} {b.v} {c.v}");
  const d = Q.wr("hey", 5); const e = Q.wr(5, "hey"); const f = Q.wr(String.from("s"), String.from("t")); const g = Q.nw(d.v); io.println("{d.v} {e.v} {f.v} {g.v}"); }
""", "ab abc abcd\nhey 5 s hey\n"),
    "temporary_trait_objects_on_every_path": ("""import std.io;
trait Mu { fn nx(self: &Self) &str; fn n(self: &Self) i64; fn eat(self: Self) i64; }
struct K { s: String, n: i64 }
impl Mu for K { fn nx(self: &K) &str { ret self.s.as_str(); } fn n(self: &K) i64 { ret self.n; } fn eat(self: K) i64 { ret self.n; } }
fn one(k: i64) dyn Mu { ret K { s: String.from("cccc"), n: k }; }
fn chk(b: bool) Option[i64] { if b { ret Some(1); } ret None; }
fn tr(b: bool) Option[i64] { const r = one(1).n() + chk(b)?; ret Some(r + one(chk(b)?).n()); }
fn main() void {
    one(1).nx(); one(2).n();
    io.println("{one(3).nx()} {one(4).n()} {(one(5)).nx()} {one(6).eat()}");
    const m = (match 1 { 1: one(7), _: one(8) }).n(); io.println("{m}");
    for i : 0..3 { if (one(i).n() > 1) { io.println(one(i).nx()); } }
    io.println("{tr(true).unwrap()} {tr(false).is_none()}");
    var w = 0; for one(w as i64).n() < 2 { w += 1; } io.println("{w}");
    const b = one(1).n() > 0 && one(0).n() > 0 || one(3).nx().len() == 4; io.println("{b}");
}
""", "cccc 4 cccc 6\n7\ncccc\n3 true\n2\ntrue\n"),
    "variant_element_of_an_array_literal": ("""import std.io;
fn fz(k: i64) Option[i64] { ret [Option.Some(k)][0]; }
fn main() void { io.println("{fz(3).unwrap()}"); }
""", "3\n"),
    # Batch 10: methods of impls for concrete or partly concrete targets
    # (C20gq, C20gr, C20gs, C20hh); temporary arrays of trait objects (C20gg).
    "concrete_impl_calls_its_referents_methods": ("""import std.io;
struct W { n: i64 } impl W { fn g(self: &W) i64 { ret self.n; } }
struct It[T] { v: T }
impl It[W] { fn l(self: &It[W]) i64 { ret self.v.g(); } fn s(self: &It[W]) i64 { const w = &self.v; const q = W { n: 5 }; ret w.g() + q.g(); } }
impl It[String] { fn z(self: &It[String]) usize { const s = String.from("abcd"); ret s.len(); } }
fn main() void { const i = It { v: W { n: 4 } }; const j = It { v: String.from("q") }; io.println("{i.l()} {i.s()} {j.z()}"); }
""", '4 9 4\n'),
    "generic_body_iterates_a_concrete_impl": ("""import std.io;
struct It[T] { v: T, n: i64 }
impl It[i64] { fn has_next(self: &It[i64]) bool { ret self.n > 0; } fn next(self: &It[i64]!) Option[i64] { self.n -= 1; ret Some(self.v + self.n); } }
fn f[T](c: &It[T]!) i64 { var k = 0 as i64; for x : c { k += 1; } ret k; }
fn main() void { var i = It { v: 3 as i64, n: 4 }; io.println("{f(&i!)}"); }
""", '4\n'),
    "partly_concrete_impl_calls_a_generic_method": ("""import std.io;
struct It[A, B] { a: A, b: Array[B] }
impl It[i64, B] { fn l(self: &It[i64, B]) usize { ret self.b.len(); } }
fn main() void { var b: Array[String] = Array.new(); b.push(String.from("x")); const i = It { a: 3 as i64, b: b }; io.println("{i.l()}"); }
""", '1\n'),
    "partly_concrete_impl_calls_through_a_bound": ("""import std.io;
trait Sh { fn sh(self: &Self) i64; }
struct A { n: i64 } impl Sh for A { fn sh(self: &A) i64 { ret self.n; } }
struct It[P, B: Sh] { a: P, b: B }
impl It[i64, B] { fn l(self: &It[i64, B], s: str) i64 { ret self.b.sh() + self.a + s.len() as i64; } }
fn main() void { const i = It { a: 3 as i64, b: A { n: 5 } }; const r = i.l("ab"); io.println("{r}"); }
""", '10\n'),
    "associated_calls_of_a_generic_referent": ("""import std.io;
trait Mk { @associated fn make(n: i64) Self; @associated fn size(s: str) i64; fn val(self: &Self) i64; }
struct Q[T] { v: T }
impl Mk for Q[String] { @associated fn make(n: i64) Q[String] { ret Q { v: String.from("abc") }; } @associated fn size(s: str) i64 { ret s.len() as i64; } fn val(self: &Q[String]) i64 { ret self.v.len() as i64; } }
struct R[T] { v: Array[T] }
impl Mk for R[T] { @associated fn make(n: i64) R[T] { ret R { v: Array.new() }; } @associated fn size(s: str) i64 { ret 7; } fn val(self: &R[T]) i64 { ret self.v.len() as i64; } }
fn f[T: Mk]() i64 { const t = T.make(3); const k = T.size("four"); ret t.val() * 10 + k; }
fn main() void { io.println("{f[Q[String]]()} {f[R[str]]()} {f[R[i64]]()}"); }
""", '34 7 7\n'),
    "bound_on_a_concrete_impl": ("""import std.io;
trait Sh { fn sh(self: &Self, s: str) i64; }
struct Q[T] { v: T }
impl Sh for Q[String] { fn sh(self: &Q[String], s: str) i64 { ret self.v.len() as i64 * 10 + s.len() as i64; } }
fn g[T: Sh](x: &T) i64 { ret x.sh("abc"); }
fn f[T: Sh](x: T) i64 { ret g(&x) + x.sh("a"); }
fn main() void { const r = f(Q { v: String.from("hi") }); io.println("{r}"); }
""", '44\n'),
    "temporary_array_of_trait_objects": ("""import std.io;
trait Val { fn get(self: &Self) i64; }
struct K { a: i64 } impl Val for K { fn get(self: &K) i64 { ret self.a; } }
fn mk() [dyn Val; 2] { ret [K { a: 1 }, K { a: 2 }]; }
fn fz(k: i64) Option[i64] { ret [Option.Some(k)][0]; }
fn main() void { io.println("{mk()[0].get()} {mk()[1].get()} {fz(3).unwrap()}"); mk()[0]; }
""", '1 2 3\n'),
    # Batch 9 review 2: discarded parts of temporaries are destroyed once;
    # `[]` results that are fixed arrays or trait objects; field references.
    "discarded_field_of_a_temporary_element": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
fn main() void { mkarr()[1].a; io.println("1"); }
""", '1\n'),
    "discarded_owned_field_of_a_temporary_element": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
fn main() void { [mk(1), mk(2)][1].a; io.println("1"); }
""", '1\n'),
    "element_of_a_user_index_array": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
struct IW { k: i64 }
impl Index[i64, [V; 2]] for IW { fn index(self: &IW, i: i64) [V; 2] { ret mkarr(); } }
fn main() void { const g = IW { k: 1 }; const v = g[0][1]; const a = g[0][1].a; io.println("{v.a.x} {a.y} {g[0][1].a.x}"); }
""", '5 6 5\n'),
    "discarded_element_of_a_user_index_array": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
struct IW { k: i64 }
impl Index[i64, [V; 2]] for IW { fn index(self: &IW, i: i64) [V; 2] { ret mkarr(); } }
fn main() void { const g = IW { k: 1 }; g[0][1]; io.println("1"); }
""", "1\n"),
    "trait_object_from_a_user_index": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
fn main() void { const g = ID { k: 1 }; const n = g[3].nm(); io.println("{n}"); }
""", '3\n'),
    "guard_beside_two_borrowed_fields": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
struct Cx { v: V, log: Array[i64], o: V }
fn vr(v: &V) &V { ret v; }
fn bump(k: &Array[i64]!) bool { k.push(1); ret false; }
fn main() void { var c = Cx { v: mk(1), log: Array.new(), o: mk(3) }; const b = true; const n = match *(if b { vr(&c.v) } else { &c.o }) { e if bump(&c.log!): 9, e: e.y }; io.println("{n} {c.log.len()}"); }
""", '4 1\n'),
    "view_through_a_user_index_reference": ("""import std.io;
@derive(Copy)
struct A { x: i64, y: i64 }
@derive(Copy)
struct V { a: A, x: i64, y: i64 }
struct H { v: V }
struct K { r: &i64 }
@derive(Copy)
enum E { P(V), Q(A, i64), N }
trait T1 { fn g(self: &Self) &i64; fn n(self: &Self) i64; }
impl T1 for A { fn g(self: &A) &i64 { ret &self.x; } fn n(self: &A) i64 { ret self.x; } }
impl A {
    fn me(self: &A) &A { ret self; }
    fn xr(self: &A) &i64 { ret &self.x; }
    fn keep(self: &A, k: &K!) void { k.r = &self.x; }
    fn later(self: A, n: i64) i64 { ret self.y + n; }
    fn by(self: &A, n: i64) i64 { ret self.y + n; }
    fn or(self: &A, o: &i64) &i64 { ret o; }
    fn opt(self: &A) Option[&i64] { ret Some(&self.x); }
    fn hold(self: &A) K { ret K { r: &self.x }; }
}
impl V { fn av(self: &V) &A { ret &self.a; } fn cp(self: &V) A { ret self.a; } }
fn mk(n: i64) V { ret V { a: A { x: n, y: n + 1 }, x: n + 2, y: n + 3 }; }
fn reset(v: &V!) i64 { *v = mk(90); ret 0; }
fn seth(h: &H!) i64 { h.v = mk(80); ret 0; }
fn seta(a: &Array[V]!) i64 { a[0] = mk(70); ret 0; }
fn wipe(o: &Option[V]!) i64 { *o = None; ret 0; }
fn sum(v: V) i64 { ret v.y; }
fn work(a: V, b: i64) i64 { ret a.y + b; }
fn id(v: V) V { ret v; }
struct S { s: String, n: i64 }
@derive(Copy)
struct IA { v: V }
impl Index[i64, V] for IA { fn index(self: &IA, i: i64) V { ret mk(i); } }
struct IS { b: String }
impl Index[i64, String] for IS { fn index(self: &IS, i: i64) String { var s = String.from("owned-"); s.push_str(self.b.as_str()); s.push_str(self.b.as_str()); ret s; } }
struct IO { b: String }
impl Index[i64, Option[String]] for IO { fn index(self: &IO, i: i64) Option[String] { if i < 0 { ret None; } ret Some(String.from(self.b.as_str())); } }
struct IT { b: String }
impl Index[i64, S] for IT { fn index(self: &IT, i: i64) S { ret S { s: String.from(self.b.as_str()), n: i }; } }
struct IF { k: i64 }
impl Index[i64, [String; 2]] for IF { fn index(self: &IF, i: i64) [String; 2] { ret [String.from("f0"), String.from("f1")]; } }
struct IC { k: i64 }
impl Index[i64, fn() i64] for IC { fn index(self: &IC, i: i64) fn() i64 { const s = String.from("clos"); ret || s.len() as i64 + i; } }
trait Nm { fn nm(self: &Self) i64; }
impl Nm for S { fn nm(self: &S) i64 { ret self.n; } }
struct ID { k: i64 }
impl Index[i64, dyn Nm] for ID { fn index(self: &ID, i: i64) dyn Nm { ret S { s: String.from("dy"), n: i }; } }
struct IR { b: String }
impl Index[i64, &String] for IR { fn index(self: &IR, i: i64) &String { ret &self.b; } }
struct IV { b: String }
impl Index[i64, str] for IV { fn index(self: &IV, i: i64) str { ret self.b.as_str(); } }
enum EO { L(String), M(S, V), Z }
struct IE { k: i64 }
impl Index[i64, EO] for IE { fn index(self: &IE, i: i64) EO { if i == 0 { ret EO.L(String.from("ll")); } if i == 1 { ret EO.M(S { s: String.from("mm"), n: 5 }, mk(1)); } ret EO.Z; } }
struct IQ { k: i64 }
impl Index[i64, Array[String]] for IQ { fn index(self: &IQ, i: i64) Array[String] { var a: Array[String] = Array.new(); a.push(String.from("q0")); a.push(String.from("q1")); ret a; } }
struct IG[T] { f: fn() T, b: String }
impl Index[i64, T] for IG[T] { fn index(self: &IG[T], i: i64) T { ret (self.f)(); } }
fn S0(k: str) String { ret String.from(k); }
fn eat(s: String) i64 { ret s.len() as i64; }
fn is_() IS { ret IS { b: S0("b") }; }
fn mkf() [String; 2] { ret [S0("f0"), S0("f1")]; }
fn mkd() dyn Nm { ret S { s: S0("dy"), n: 3 }; }
fn mks(n: i64) S { ret S { s: S0("mks"), n: n }; }
@derive(Copy)
struct VV { v: V, w: V, o: Option[A], e: E, f: [A; 2] }
fn mkvv(n: i64) VV { ret VV { v: mk(n), w: mk(n + 10), o: Some(A { x: n, y: 7 }), e: E.P(mk(n)), f: [A { x: n, y: 1 }, A { x: n, y: 2 }] }; }
fn mkarr() [V; 2] { ret [mk(1), mk(5)]; }
fn ovv() Option[VV] { ret Some(mkvv(1)); }
struct SW { v: V, s: String }
fn mksw() SW { ret SW { v: mk(1), s: S0("sw") }; }
fn suma(a: A) i64 { ret a.x + a.y; }
fn main() void { const g = IR { b: S0("b") }; const s = g[0].as_str(); io.println("{s.len()}"); }
""", '1\n'),
    # C20ey review 3: a nested literal keeps its own type (it took an
    # outer binding's `[&str; 1]`), and a qualified generic constructor
    # lends an array payload (`F.A([r])` with the enum's `T` named like
    # the function's).
    "exclusive_str_view_nested_literals_and_array_payloads": ("""import std.io;
enum F[T] { A(T), B }
fn show(s: &str) void { io.println(s); }
fn wr[T](a: [&T!; 1], v: T) bool { *a[0] = v; ret true; }
fn wrap[T](r: &T!) F[[&T; 1]] { ret F.A([r]); }
fn some[T](r: &T!) Option[[&T; 1]] { ret Option.Some([r]); }
fn main() void {
    var s: str = "hello";
    const t: str = "t";
    match wrap(&s!) { A(v): show(v[0]), B: show("b") };
    show(some(&s!).unwrap()[0]);
    const a: [&str; 1] = if (wr([&s!], "changed")) { [&t] } else { [&t] };
    show(a[0]);
    show(s);
}
""", "hello\nhello\nt\nchanged\n"),
    # C20fk: operands of `index`'s parameter types (the null `0` for a
    # callback, a literal for `usize`, a view for `&str`, a generic type).
    # C20fk review 1: any integer indexes an integer parameter (prelude
    # `Array`, `String`, `str`), operands take the parameter type
    # (`g[Some(5)]`), and an impl may rename the type's parameter.
    "user_index_operands_take_the_parameter_type": ("""import std.io;
struct G { v: i64 }
struct W[T] { v: T }
impl Index[Option[i64], i64] for G { fn index(self: &G, i: Option[i64]) i64 { ret match i { Some(x): x, None: -1 }; } }
impl Index[U, i64] for W[U] { fn index(self: &W[U], i: U) i64 { ret 9; } }
fn main() void {
    const text: str = "Hi";
    var t: i64 = 0;
    for i : 0..text.len() { t += text[i] as i64; }
    var a: Array[i64] = Array.new();
    a.push(7);
    a.push(8);
    var j = 0;
    const k: i64 = 1;
    a[k] = 5;
    const g = G { v: 1 };
    const w: W[i64] = W { v: 3 };
    const n: i64 = 5;
    io.println("{t} {a[j]} {a[1]} {g[Some(5)]} {g[None]} {w[n]}");
}
""", "177 7 5 5 -1 9\n"),
    "user_index_operands_of_the_parameter_type": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn cb(x: i64) i64 { ret x + 1; }
fn call(c: CB) i64 { var r: i64 = 0; if c == 0 { ret -1; } unsafe { r = c(4); } ret r; }
struct G { v: i64 }
struct K { v: i64 }
struct S { v: i64 }
struct W[T] { v: T }
impl Index[CB, i64] for G { fn index(self: &G, i: CB) i64 { ret call(i); } }
impl Index[usize, i64] for K { fn index(self: &K, i: usize) i64 { ret i as i64 + self.v; } }
impl Index[&str, i64] for S { fn index(self: &S, k: &str) i64 { ret k.bytes_len() as i64; } }
impl Index[T, i64] for W[T] { fn index(self: &W[T], i: T) i64 { ret 9; } }
fn main() void {
    const g = G { v: 1 };
    const z: CB = cb;
    const k = K { v: 1 };
    const s = S { v: 0 };
    const t = String.from("abcd");
    const w: W[i64] = W { v: 3 };
    const n: i64 = 5;
    const ab = s["ab"];
    io.println("{g[0]} {g[z]} {k[7]} {ab} {s[t.as_str()]} {w[n]}");
}
""", "-1 5 8 2 4 9\n"),
    # C20fl review 3: a caller's type named like the callee's parameter binds
    # it (`T { v: 1 }` was dropped as the callee's own `T`), explicit
    # arguments type untyped constructors (`S.show[i64](None)` was "expected
    # Option[i64], got Option[T]"), `Some(6)` sees no open `T`, and the
    # declared result binds the impl's parameters of a function with its own.
    "static_calls_bind_named_types_and_type_constructor_arguments": ("""import std.io;
struct T { v: i64, }
struct S { n: i64, }
impl S {
    fn take[T](x: T) i64 { ret 7; }
    fn show[T: Display](o: Option[T]) void { match o { Some(v): io.println("{v}"), None: io.println("none") }; }
}
struct Bag[K] { a: Array[K], n: usize, }
impl Bag[K] { fn conv[U](u: U) Bag[K] { ret Bag { a: Array.new(), n: size_of[U]() + size_of[K]() }; } }
fn main() void {
    io.println("{S.take(T { v: 1 })} {S.take[T](T { v: 2 })}");
    S.show[i64](None);
    S.show[i64](Option.Some(5));
    S.show(Some(6));
    const b: Bag[[i64; 2]] = Bag.conv[[i64; 3]]([1, 2, 3]);
    io.println("{b.n}");
}
""", "7 7\nnone\n5\n6\n40\n"),
    # C20fl review 2: raw pointers infer, a static call takes explicit type
    # arguments, a struct literal field sees its declared type.
    "generic_calls_infer_through_pointers_and_explicit_static_arguments": ("""import std.io;
unsafe fn is_null[T](p: *T) bool { ret p == 0; }
struct S { v: i64, }
impl S { fn sz[T]() usize { ret size_of[T](); } }
struct H[K] { a: Array[K], n: i64 }
impl H[K] { fn mk() H[K] { ret H { a: Array.new(), n: 0 }; } }
fn main() void {
    const n: i64 = 5;
    const p: *i64 = &n;
    var h: H[i64] = H.mk();
    h.a.push(3);
    unsafe { io.println("{is_null(p)} {S.sz[[i64; 3]]()} {S.sz[i64]()} {h.a[0]}"); }
}
""", "false 24 8 3\n"),
    # C20fl: fixed-array parameters infer from their elements, also from a
    # generic caller whose own parameter is named `T`.
    "fixed_array_parameters_infer_their_element_types": ("""import std.io;
fn take[T: Display](a: [&T; 2]) void { io.println("{a[0]} {a[1]}"); }
fn pair[T: Display](a: [T; 2]) void { io.println("{a[0]} {a[1]}"); }
fn first[T](a: [T; 2]) T { ret a[0]; }
fn g[T: Display](d: &T, e: &T) void { take([d, e]); }
fn h[T: Display](d: T, e: T) void { pair([d, e]); }
fn main() void {
    const n: i64 = 4;
    const m: i64 = 1;
    g(&n, &m);
    const s: str = "a";
    const t: str = "b";
    g(&s, &t);
    h(4, 1);
    h("x", "y");
    const x: [i64; 2] = [7, 8];
    io.println("{first(x)}");
}
""", "4 1\na b\n4 1\nx y\n7\n"),
    # C20fe: an impl for the type arguments, or for every `W[T]`, converts.
    "generic_trait_bound_through_an_impl_for_the_type_arguments": ("""import std.io;
trait Conv[T] { fn conv(self: &Self) T; }
struct P[A, B] { a: A, b: B }
fn inc(x: i64) i64 { ret x + 1; }
impl Conv[i64] for P[A, fn(i64) i64] { fn conv(self: &P[A, fn(i64) i64]) i64 { ret (self.b)(1); } }
fn go[C: Conv[i64]](c: &C) i64 { ret c.conv(); }
fn main() void { const q: P[bool, fn(i64) i64] = P { a: true, b: inc }; io.println("{go(&q)}"); }
""", "2\n"),
    "dyn_conversion_through_an_impl_for_the_type_arguments": ("""import std.io;
trait Run { fn run(self: &Self) i64; }
struct W[T] { v: T }
struct P[A, B] { a: A, b: B }
impl Run for W[i64] { fn run(self: &W[i64]) i64 { ret self.v; } }
impl Run for P[A, i64] { fn run(self: &P[A, i64]) i64 { ret self.b; } }
fn go(d: &dyn Run) i64 { ret d.run(); }
fn main() void {
    const w: W[i64] = W { v: 5 };
    const u: W[i64] = W { v: 6 };
    const d: dyn Run = w;
    const p: P[String, i64] = P { a: String.from("x"), b: 3 };
    const e: dyn Run = p;
    io.println("{d.run()} {go(&u)} {e.run()}");
}
""", "5 6 3\n"),
    # C20fe review 3: a bare target argument repeating the struct's formal
    # parameter is a binder even beside a type or alias of that name, so a
    # user `struct T`, `struct A`, `struct R` or `type W` keeps user and std
    # generic impls generic (std `BufReader[R]` / `BufWriter[W]`, `Array[T]`).
    "impl_binders_named_like_user_types": ("""import std.io;
trait Run { fn run(self: &Self) i64; }
trait Conv[T] { fn conv(self: &Self) T; }
struct T { x: i64 }
struct A { x: i64 }
struct W[T] { v: T }
struct P[A, B] { a: A, b: B }
fn inc(x: i64) i64 { ret x + 1; }
impl Run for W[T] { fn run(self: &W[T]) i64 { ret 7; } }
impl Run for P[A, i64] { fn run(self: &P[A, i64]) i64 { ret self.b; } }
impl Conv[i64] for P[A, fn(i64) i64] { fn conv(self: &P[A, fn(i64) i64]) i64 { ret (self.b)(1); } }
fn f[X: Run](x: &X) i64 { ret x.run(); }
fn go[C: Conv[i64]](c: &C) i64 { ret c.conv(); }
fn at[C: Index[usize, i64]](c: &C) i64 { ret c[1]; }
fn show[S: AsRef[Array[i64]]](s: &S) usize { ret s.as_ref().len(); }
fn main() void {
    const w: W[i64] = W { v: 5 };
    const u: W[String] = W { v: String.from("u") };
    const d: dyn Run = w;
    const p: P[String, i64] = P { a: String.from("x"), b: 3 };
    const e: dyn Run = p;
    const q: P[bool, i64] = P { a: true, b: 4 };
    const r: P[bool, fn(i64) i64] = P { a: true, b: inc };
    var a: Array[i64] = Array.new(); a.push(4); a.push(5);
    io.println("{d.run()} {f(&u)} {e.run()} {f(&q)} {go(&r)} {at(&a)} {show(&a)}");
}
""", "7 7 3 4 2 5 2\n"),
    "std_buffered_streams_beside_user_types_named_like_their_binders": ("""import std.io;
import std.stream;
struct R { x: i64 }
type W = i64;
fn fl[X: stream.Writer](x: &X!) void { x.flush().unwrap(); }
fn main() void {
    var data: Array[u8] = Array.new(); data.push(104); data.push(105);
    var br: stream.BufReader[stream.ByteSource] = stream.BufReader.new(stream.ByteSource.new(data));
    var bw: stream.BufWriter[stream.ByteSink] = stream.BufWriter.new(stream.ByteSink.new());
    const n = stream.copy(&br!, &bw!).unwrap();
    fl(&bw!);
    io.println("{n} {bw.get_ref().contents().len()}");
}
""", "2 2\n"),
    "qualified_impl_target_argument_covers_its_own_type": ("""import std.io;
import std.stream;
trait Go { fn go(self: &Self) i64; }
struct V[T] { v: T }
impl Go for V[stream.ByteSink] { fn go(self: &V[stream.ByteSink]) i64 { ret self.v.contents().len() as i64; } }
fn main() void { const w: V[stream.ByteSink] = V { v: stream.ByteSink.new() }; const d: dyn Go = w; io.println("{d.go()}"); }
""", "0\n"),
    # C20fe review 3: a bound argument behind a reference (`S = &String`,
    # `C = &K`, `X = &W[i64]`) is matched, and specialized, by the
    # referenced type.
    "bound_arguments_behind_references": ("""import std.io;
trait Conv[T] { fn conv(self: &Self) T; }
trait Bump { fn bump(self: &Self!) i64; }
struct K { x: i64 }
struct W[T] { v: T, n: i64 }
impl Conv[i64] for K { fn conv(self: &K) i64 { ret self.x; } }
impl Conv[i64] for W[T] { fn conv(self: &W[T]) i64 { ret self.n; } }
impl Bump for W[T] { fn bump(self: &W[T]!) i64 { self.n = self.n + 1; ret self.n; } }
fn show[S: AsRef[String]](s: S) usize { ret s.as_ref().bytes_len(); }
fn go[C: Conv[i64]](c: C) i64 { ret c.conv(); }
fn at[C: Index[isize, Rune]](c: C) Rune { ret c[0]; }
fn bump[X: Bump](x: X) i64 { ret x.bump(); }
fn len[S: AsRef[Array[i64]]](s: S) usize { ret s.as_ref().len(); }
fn main() void {
    const s = String.from("abc");
    const k = K { x: 7 };
    var w: W[String] = W { v: String.from("w"), n: 1 };
    var a: Array[i64] = Array.new(); a.push(4);
    const b = bump(&w!);
    io.println("{show(&s)} {go(&k)} {at(&s) as u32} {b} {go(&w)} {len(&a)} {w.v}");
}
""", "3 7 97 2 2 1 w\n"),
    # C20fq: integer literals in float slots are those floats.
    "integer_literals_in_float_slots": ("""import std.io;
struct P { x: f64 }
fn h() f64 { ret 2; }
fn f(x: f64) f64 { ret x; }
fn g(c: bool) f64 { ret if c { 1 } else { 2.5 }; }
fn main() void {
    const y: f64 = 2;
    var z: f64 = 0.5;
    z += 2;
    const w: f32 = 4;
    const a: [f64; 2] = [1, -2];
    const p = P { x: 7 };
    io.println("{y} {h()} {f(-3)} {z} {w} {1.5 + 2} {g(true)} {a[0]} {a[1]} {p.x}");
}
""", "2 2 -3 2.5 4 3.5 1 1 -2 7\n"),
    # C20fq review 1: the routes that still lowered integer bits as floats:
    # parenthesized literals, a literal beside a float reference, constant
    # folds of `const a: f64 = 3` and of `x == 2`, literal-first `if`/
    # `match` values, literal-left operators and untyped float arrays.
    "parenthesized_integer_literals_in_float_slots": ("""import std.io;
struct P { x: f64 }
fn f(x: f64) f64 { ret x; }
fn m(x: f64) f64 { ret x * (2 + 1); }
fn g(c: bool) f64 { ret if c { (1) } else { 2.5 }; }
fn main() void {
    const y: f64 = (2);
    const b: f64 = (1 + 2);
    var z: f64 = 0.5;
    z += (2);
    const a: [f64; 2] = [(1), 2];
    const p = P { x: (7) };
    io.println("{y} {b} {f((-3))} {z} {m(1.5)} {g(true)} {a[0]} {p.x} {1.5 * (3)} {0.5 + (1 + 2)}");
}
""", "2 3 -3 2.5 4.5 1 1 7 4.5 3.5\n"),
    "integer_literals_beside_float_references": ("""import std.io;
fn f(r: &f64) f64 { ret r + 1; }
fn g(r: &f64) f64 { ret r * 2; }
fn h(r: &f64) bool { ret r < 2; }
fn main() void { const x: f64 = 1.5; io.println("{f(&x)} {g(&x)} {h(&x)}"); }
""", "2.5 3 true\n"),
    "integer_constants_retyped_as_floats_fold_as_floats": ("""import std.io;
const K: f64 = 2;
fn sq(x: f64) f64 { ret x * x; }
fn main() void {
    const a: f64 = 3;
    const b: f64 = a - 1;
    const c: f64 = a * 2;
    const n: f64 = -a;
    const x: f64 = 2.0;
    const p: f32 = 4;
    const q: f32 = 4.0;
    const big: f64 = 9007199254740993;
    const big_float: f64 = 9007199254740993.0;
    io.println("{b} {c} {n} {sq(a + a)} {a == 3.0} {x == 2} {p == q} {big == big_float} {K == 2} {K - 1}");
}
""", "2 6 -3 36 true true true true true 1\n"),
    "integer_literals_beside_a_later_float": ("""import std.io;
fn d(x: f64) f64 { ret 2 * x; }
fn m(n: i64) f64 { const v = match n { 0: 4, 1: panic("x"), 2: 1, _: 0.5 }; ret v; }
fn main() void {
    const c = true;
    const v = if c { 1 } else { 2.5 };
    const e = if false { 2.5 } else if c { 1 } else { 2 };
    const arr = [1, 2.5];
    const x: f64 = 0.5;
    io.println("{v} {e} {m(0)} {m(2)} {m(3)} {2 + 0.5} {d(1.25)} {x < 2} {2 < x} {arr[0]} {arr[1]}");
}
""", "1 1 4 1 0.5 2.5 2.5 true false 1 2.5\n"),
    "float_arrays_convert_integer_literals": ("""import std.io;
fn main() void {
    const c = true;
    const nested = [[2.5, 3.5], [1, 2]];
    const a: [f64; 2] = if c { [1, 2] } else { [3, 4] };
    const o: Option[[f64; 2]] = Some([3, 4]);
    const h = o.unwrap();
    io.println("{nested[0][0]} {nested[1][1]} {a[0]} {a[1]} {h[0]} {h[1]}");
}
""", "2.5 2 1 2 3 4\n"),
    # C20fb: a diverging first arm or element takes the first non-diverging
    # arm's type, preserving null-beside-callback and float-after-literal.
    "diverging_first_arm_takes_first_non_diverging_type": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn cb(x: i64) i64 { ret x + 1; }
fn pick_cb(c: i64, z: CB) CB { ret match c { 0: panic("a"), 1: 0, _: z }; }
fn pick_f(c: i64) f64 { ret match c { 0: panic("a"), 1: 1, _: 2.5 }; }
fn show(s: &str) void { io.println(s); }
fn main() void {
    const c: i64 = 2;
    const b = match c { 0: panic("no"), _: 12345 };
    const s = if c == 0 { panic("no") } else { String.from("ok") };
    const z: CB = cb;
    const p = pick_cb(1, z);
    const q = pick_cb(2, z);
    var qr: i64 = 0;
    unsafe { qr = q(4); }
    var sv1: str = "hello";
    var uv1: str = "u";
    var sv2: str = "world";
    var uv2: str = "v";
    const dv: str = "d";
    const f = false;
    const a1 = [&dv, &sv1!, if (f) { panic("x") } else { &uv1! }];
    const a2 = [&sv2!, &dv, if (f) { panic("x") } else { &uv2! }];
    io.println("{b + 1} {s} {p == 0} {qr} {pick_f(1)} {pick_f(2)} {a1[2]} {a2[0]} {a2[2]}");
}
""", "12346 ok true 5 1 2.5 u world v\n"),
    # C20ew: valid type-qualified calls with named arguments (including explicit receiver).
    "associated_named_args_valid": ("""import std.io;
struct W { n: i64 }
impl W {
    fn clr(a: &String!, b: i64) usize { a.clear(); ret b as usize; }
    fn m(self: &W, a: i64, b: Option[i64]) i64 { ret self.n * 100 + a * 10 + b.unwrap_or(2); }
    fn apply(self: &W, a: i64, f: fn(i64) i64) i64 { ret f(self.n + a); }
}
fn main() void {
    var s = String.from("abc");
    const r1 = W.clr(b=1, a=&s!);
    var t = String.from("def");
    const r2 = W.clr(&t!, b=3);
    const w = W { n: 4 };
    const r3 = W.m(&w, b=None, a=7);
    const r4 = W.apply(&w, f=|x| x + 10, a=5);
    io.println("{r1} [{s}] {r2} [{t}] {r3} {r4}");
}
""", "1 [] 3 [] 472 19\n"),
    # C20er: bare bindings through references remain allowed for Copy types,
    # `ref` bindings, and owned-value moves.
    "bare_match_binding_behind_reference_copy_and_ref_valid": ("""import std.io;
@derive(Copy)
struct V { x: i64 }
struct S { s: String }
fn take(s: String) usize { ret s.len(); }
fn cp[T: Copy](r: &T) T { ret match r { p: p }; }
fn main() void {
    const v = V { x: 3 };
    const a = match &v { p: p.x };
    const b = cp(&v).x;
    const s = S { s: String.from("abc") };
    const c = match &s { ref p: p.s.len() };
    const r = &s;
    const rr = &r;
    const d = match rr { p: p.s.len() };
    const e = match s { p: take(p.s) };
    io.println("{a} {b} {c} {d} {e}");
}
""", "3 3 3 3 3\n"),
    # C20ff: the null literal stays a callback, and callbacks compare with 0.
    # C20ff review 4: a diverging arm or element between the null `0` and
    # the callback leaves the null rule in force.
    "c_callback_null_beside_a_diverging_arm": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn cb(x: i64) i64 { ret x + 1; }
fn call(c: CB) i64 { var r: i64 = 0; if c == 0 { ret -1; } unsafe { r = c(4); } ret r; }
fn f(c: CB, k: i64) i64 { const u = match k { 1: 0, 2: panic("x"), _: c }; ret call(u); }
fn g(c: CB, k: i64) i64 { if k == 2 { const a = [0, panic("x"), c]; ret call(a[2]); } ret 0; }
fn main() void { const z: CB = cb; io.println("{f(z, 1)} {f(z, 3)} {g(z, 1)}"); }
""", "-1 5 0\n"),
    "c_callback_null_tables_and_reference_null_checks": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn cb(x: i64) i64 { ret x + 1; }
fn call(c: CB) i64 { var r: i64 = 0; if c == 0 { ret -1; } unsafe { r = c(4); } ret r; }
fn is_null(r: &CB) bool { ret r == 0; }
fn non_null(r: &CB) bool { ret 0 != r; }
struct T { fs: [CB; 2] }
fn mk() [CB; 2] { ret [0, 0]; }
fn main() void {
    const z: CB = cb;
    const n: CB = 0;
    const a: [CB; 2] = [0, 0];
    const t = T { fs: [0, 0] };
    const d: [[CB; 1]; 2] = [[0], [z]];
    io.println("{call(a[1])} {call(t.fs[0])} {call(mk()[1])} {call(d[1][0])} {is_null(&n)} {is_null(&z)} {non_null(&n)}");
}
""", "-1 -1 -1 5 true false false\n"),
    "c_callback_null_arms_and_elements": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn cb(x: i64) i64 { ret x + 1; }
fn call(c: CB) i64 { var r: i64 = 0; if c == 0 { ret -1; } unsafe { r = c(4); } ret r; }
fn pick(b: bool, z: CB) CB { ret if b { 0 } else { z }; }
fn main() void {
    const z: CB = cb;
    const a: [CB; 2] = [z, 0];
    const k = 1;
    const m: CB = match k { 1: 0, _: z };
    const b = z != 0;
    const u = if b { 0 } else { z };
    io.println("{call(a[0])} {call(a[1])} {call(pick(true, z))} {call(m)} {call(u)} {call([0, z][1])}");
}
""", "5 -1 -1 -1 -1 5\n"),
    "c_callback_null_literal_and_comparison": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn cb(x: i64) i64 { ret x + 1; }
fn is_null(c: CB) bool { ret c == 0; }
fn main() void { const z: CB = 0; const c: CB = cb; io.println("{is_null(z)} {is_null(c)} {c != 0}"); }
""", "true false true\n"),
    # C20ey: `&str!` lends as `&str` by loading the view out of the
    # variable (it passed the variable's address as the view).
    # C20ey review 1: parentheses, qualified generic constructors, arms,
    # elements, `&(&str!)` and dyn results lend the loaded view too.
    "exclusive_str_view_lends_through_every_form": ("""import std.io;
type R = &str!;
enum E[U] { A(U), B }
trait Tr { fn m(self: &Self, r: &str!) &str!; }
struct K { n: i64 }
impl Tr for K { fn m(self: &K, r: &str!) &str! { ret r; } }
fn show(s: &str) void { io.println(s); }
fn show_rr(x: &R) void { io.println(*x); }
fn some[T](r: &T!) Option[&T] { ret Option.Some(r); }
fn ok[T](r: &T!) Result[&T, i64] { ret Result.Ok(r); }
fn wrap[T](r: &T!) E[&T] { ret E.A(r); }
fn pick[T](b: bool, r: &T!, d: &T) &T { ret match b { true: r, false: d }; }
fn sh[T](x: &T) &T { ret x; }
fn main() void {
    var s: str = "hello";
    const t: str = "t";
    const x: &str = (&s!);
    io.println(x);
    io.println(some(&s!).unwrap());
    io.println(ok(&s!).unwrap());
    match wrap(&s!) { A(v): io.println(v), B: io.println("b") };
    io.println(pick(true, &s!, &t));
    const b = true;
    var u: str = "u";
    io.println(sh(match b { true: &s!, false: &u! }));
    var r: R = &s!;
    show_rr(&r!);
    const k = K { n: 1 };
    const d: dyn Tr = k;
    show(d.m(&s!));
    var n: i64 = 5;
    const m: i64 = 7;
    io.println("{*pick(true, &n!, &m)}");
}
""", "hello\nhello\nhello\nhello\nhello\nhello\nhello\nhello\n5\n"),
    # C20ey review 2: array literals of `&X!` elements built where
    # `[&X; N]` is expected (a binding, argument, result or field) lend
    # each element, also in generic code.
    "exclusive_str_view_array_literals_lend": ("""import std.io;
struct H { v: [&str; 1] }
fn shw[T: Display](v: &T) void { io.println("{v}"); }
fn both[T: Display](r: &T!, q: &T!) void { const a: [&T; 2] = [r, q]; shw(a[0]); shw(a[1]); }
fn take(a: [&str; 2]) void { io.println(a[0]); io.println(a[1]); }
fn mk(s: &str!) [&str; 1] { ret [s]; }
fn main() void {
    var s: str = "hello";
    var t: str = "t";
    var s2: str = "hello";
    var t2: str = "t";
    both(&s2!, &t2!);
    take([&s!, &t!]);
    io.println(mk(&s!)[0]);
    const h = H { v: [&s!] };
    io.println(h.v[0]);
    var n: i64 = 5;
    var m: i64 = 6;
    both(&n!, &m!);
}
""", "hello\nt\nhello\nt\nhello\nhello\n5\n6\n"),
    "exclusive_str_view_lends_as_a_view": ("""import std.io;
type V = &str;
struct H { v: &str }
struct K { n: i64 }
impl K { fn show(self: &K, s: &str) void { io.println(s); } }
fn get(s: &str!) &str { ret s; }
fn show(s: &str) void { io.println(s); }
fn alias(p: &V) void { io.println(*p); }
fn ex[T](r: &T!) &T { ret r; }
fn main() void {
    var s: str = "hello";
    const a: &str = get(&s!);
    io.println(a);
    const r: &str! = &s!;
    show(r);
    const k = K { n: 1 };
    k.show(&s!);
    const h = H { v: &s! };
    io.println(h.v);
    const o: Option[&str] = Some(&s!);
    io.println(o.unwrap());
    var v: V = "alias";
    alias(&v!);
    var t = String.from("owned");
    const b: &String = ex(&t!);
    const c: &str = ex(&s!);
    io.println("{b} {c}");
}
""", "hello\nhello\nhello\nhello\nhello\nalias\nowned hello\n"),
    # C20ev review 4: a cast from an alias-typed value resolves the alias
    # (an identity cast, or dropping `!` from a function result).
    "alias_typed_identity_casts": ("""import std.io;
@derive(Copy)
struct W { x: i64 }
fn ex(r: &W!) &W! { ret r; }
type FW = fn(&W!) &W!;
type AW = [i64; 2];
fn main() void {
    var w = W { x: 3 };
    const g: FW = ex;
    const h = g as fn(&W!) &W!;
    const g2: FW = ex;
    const k = g2 as fn(&W!) &W;
    const a: AW = [1, 2];
    const b = a as [i64; 2];
    io.println("{h(&w!).x} {k(&w!).x} {b[1]}");
}
""", "3 3 2\n"),
    # C20ev review 2: results lend `&T!` as `&T` in array elements and in
    # nested function results; `Array.new() as Array[u8]` fills type
    # arguments.
    "nested_results_lend_exclusive_as_shared": ("""import std.io;
@derive(Copy)
struct W { x: i64 }
fn ex(r: &W!) &W! { ret r; }
fn wrap(r: &W!) [&W!; 1] { ret [r]; }
fn mk() fn(&W!) &W! { ret ex; }
fn main() void {
    var w = W { x: 3 };
    const mkc: fn() fn(&W!) &W = || ex;
    const f = mkc();
    const a = f(&w!).x;
    const g: fn(&W!) [&W; 1] = wrap;
    const m: fn() fn(&W!) &W = mk;
    const c = g(&w!)[0].x;
    var out: Array[u8] = Array.new() as Array[u8];
    out.push(7);
    io.println("{a} {c} {out.len()}");
}
""", "3 3 1\n"),
    # C20ev review: a function value may return `&T!` where `&T` is
    # declared, and an exclusive reference lends as a shared argument.
    "fn_value_result_lends_exclusive_as_shared": ("""import std.io;
struct W { x: i64 }
fn ex(r: &W!) &W! { ret r; }
fn peek(p: &i64) i64 { ret *p; }
fn dropx(p: &i64!) i64 { ret peek(p); }
fn main() void {
    var w = W { x: 3 };
    const f: fn(&W!) &W = ex;
    var n: i64 = 5;
    io.println("{f(&w!).x} {dropx(&n!)}");
}
""", "3 5\n"),
    # Plan C20dj: through `&b!`, a view of one owning field leaves the other
    # fields writable; an auto-referenced receiver field lends only itself.
    "reference_root_field_view_other_field_write": (f"""import std.io;
struct Buf {{ data: String, n: usize, names: Array[String], lens: Array[usize] }}
fn add(b: &Buf!) void {{
    const v = b.data.as_str();
    b.n = v.len();
    const r = b.names.get_ref(0);
    b.lens.push(r.len());
    io.println("{{v}} {{r}}");
}}
fn main() void {{
    var b = Buf {{ data: String.from({LONG}), n: 0, names: Array.new(), lens: Array.new() }};
    b.names.push(String.from("abc"));
    add(&b!);
    const r = b.names.get_ref(0);
    b.lens.push(r.len());
    io.println("{{b.n}} {{b.lens.get(0)}} {{b.lens.get(1)}}");
}}
""", "a long string that is definitely more than 32 bytes long abc\n56 3 3\n"),
    # Plans C20dp/C20dt: a concrete `index` returning a view of the receiver
    # does not keep the index argument borrowed (through a call or direct).
    "concrete_index_keeps_only_receiver": (f"""import std.io;
struct M {{ v: String, }}
impl Index[str, str] for M {{ fn index(self: &M, k: str) str {{ ret self.v.as_str(); }} }}
fn look(m: &M, k: str) str {{ ret m[k]; }}
fn main() void {{
    const m = M {{ v: String.from("val") }};
    var s = String.from({LONG});
    const y = look(&m, s.as_str());
    const z = m[s.as_str()];
    s = String.from("q");
    io.println(y);
    io.println(z);
}}
""", "val\nval\n"),
    # Plan C20cg: a concrete specialization's bound call resolves to an
    # implementation that returns an argument, not the receiver, so the
    # exclusive receiver argument is free once the call returns.
    "specialization_result_frees_exclusive_argument": (f"""import std.io;
trait Pick[T] {{ fn pick(self: &Self, a: T, b: T) T; fn bump(self: &Self!) void; }}
struct Chooser {{ count: i32, }}
impl Pick[str] for Chooser {{
    fn pick(self: &Chooser, a: str, b: str) str {{ if a.len() >= b.len() {{ ret a; }} ret b; }}
    fn bump(self: &Chooser!) void {{ self.count = self.count + 1; }}
}}
fn choose_and_bump[T, P: Pick[T]](p: &P!, a: T, b: T) T {{ const x: T = p.pick(a, b); p.bump(); ret x; }}
fn main() void {{
    const s1 = String.from({LONG});
    var c = Chooser {{ count: 0 }};
    const r = choose_and_bump[str, Chooser](&c!, s1.as_str(), "short");
    c.bump();
    io.println("{{r}} {{c.count}}");
}}
""", "a long string that is definitely more than 32 bytes long 2\n"),
    # Plans C20di/C20dm/C20dn: dead condition views/refs released before
    # branches, match arms binding nothing release scrutinee loans, and pure
    # view overwrites in loops release the prior loan.
    "condition_match_and_loop_liveness_release": ("""import std.io;
struct Reg { items: Array[String] }
impl Reg {
    fn find(self: &Reg, k: str) Option[&String] {
        for i: 0..self.items.len() {
            const r = self.items.get_ref(i);
            if r.as_str() == k { ret Some(r); }
        }
        ret None;
    }
    fn add(self: &Reg!, k: str) void {
        const f = self.find(k);
        if f.is_none() { self.items.push(String.from(k)); }
    }
}
fn first(a: &Array[String]) Option[&String] { if a.len() == 0 { ret None; } ret Some(a.get_ref(0)); }
fn main() i32 {
    var s = String.from("ab");
    const v = s.as_str();
    if v.len() < 5 { s.push_str("c"); }
    const v2 = s.as_str();
    if s.len() > 10 { io.println("{v2}"); } else { s.push_str("d"); }
    var a: Array[String] = Array.new();
    const f = first(&a);
    if f.is_some() { io.println("{f.unwrap()}"); } else { a.push(String.from("x")); }
    for i: 0..2 {
        const last = a.get_ref(a.len() - 1);
        if last.len() < 3 { a.push(String.from("xx")); }
    }
    match first(&a) {
        Some(r): io.println("{r}"),
        None: a.push(String.from("z")),
    };
    const f2 = first(&a);
    match f2 {
        Some(r): io.println("{r}"),
        None: a.push(String.from("w")),
    };
    var reg = Reg { items: Array.new() };
    reg.add("a");
    reg.add("a");
    reg.add("b");
    var w: str = "";
    for i: 0..2 {
        w = s.as_str();
        io.println("{w}");
        s.push_str("!");
    }
    io.println("{s} {a.len()} {reg.items.len()}");
    ret 0;
}
""", "x\nx\nabcd\nabcd!\nabcd!! 3 2\n"),
    # Plan C20aa: closed `dyn` targets keep callers eligible so pushing a view
    # from `&dyn Src!` into `&Array[str]!` does not blame `out` on itself.
    "dyn_copy_into_array_valid": ("""import std.io;
trait Src { fn next_view(self: &Self!) str; }
struct Holder { s: String }
impl Src for Holder { fn next_view(self: &Holder!) str { ret self.s.as_str(); } }
fn copy_from_dyn(d: &dyn Src!, out: &Array[str]!) void { out.push(d.next_view()); }
fn main() i32 {
    const h = Holder { s: String.from("hello") };
    var d: dyn Src = h;
    var out: Array[str] = Array.new();
    copy_from_dyn(&d!, &out!);
    io.println("{out[0]}");
    ret 0;
}
""", "hello\n"),
    # Plan C20dk/C20dl: `a.get(0)`, `h.names.get(0)`, `h.names[0]`,
    # `r.inner.text`, and `self.toks.get_ref(self.pos).text` copy the `str`
    # view out without keeping the storage-free container or holder borrowed.
    "array_get_copy_then_push": ("""import std.io;
struct Tok { text: str }
struct H { names: Array[str], inner: Tok, n: i32 }
struct Parser { toks: Array[Tok], pos: usize }
impl Parser {
    fn bump(self: &Parser!) str {
        const t = self.toks.get_ref(self.pos).text;
        self.pos = self.pos + 1;
        ret t;
    }
}
fn main() i32 {
    const src = String.from("ab");
    var a: Array[str] = Array.new();
    a.push(src.as_str());
    const t = a.get(0);
    const ra: &Array[str] = &a;
    const t0 = ra[0];
    a.push("z");
    var h = H { names: Array.new(), inner: Tok { text: src.view(0, 1) }, n: 0 };
    h.names.push(src.as_str());
    const t1 = h.names.get(0);
    const t2 = h.names[0];
    h.names.push("z");
    const r = &h;
    const t3 = r.inner.text;
    h.inner = Tok { text: "z" };
    var p = Parser { toks: Array.new(), pos: 0 };
    p.toks.push(Tok { text: src.view(0, 1) });
    const t4 = p.bump();
    io.println("{t} {t0} {a.len()} {t1} {t2} {h.names.len()} {t3} {h.inner.text} {t4} {p.pos}");
    ret 0;
}
""", "ab ab 2 ab ab 2 a z a 1\n"),
    # C20ay: a fixed-array field (or a whole local array in a struct
    # literal) moved into an operand before a `?` exit is destroyed.
    "array_field_operand_early_exit": (f"""import std.io.println;
struct In {{ arr: [String; 2] }}
struct Q {{ inner: In, arr: [String; 2] }}
struct Q2 {{ arr: [String; 2], y: i64 }}
struct K {{ n: i64 }}
impl K {{ fn twoa(self: &K, a: [String; 2], n: i64) usize {{ ret a[1].len() + n as usize; }} }}
fn chk(f: bool) Result[i64, i64] {{ if (f) {{ ret Result.Err(1); }} ret Result.Ok(2); }}
fn twoa(a: [String; 2], n: i64) usize {{ ret a[0].len() + n as usize; }}
fn mk() Q {{ ret Q {{ inner: In {{ arr: [String.from({LONG}), String.from({LONG})] }}, arr: [String.from({LONG}), String.from({LONG})] }}; }}
fn t1(f: bool) Result[usize, i64] {{ const q = mk(); ret Ok(twoa(q.arr, chk(f)?)); }}
fn t2(f: bool) Result[usize, i64] {{ const q = mk(); const r = Q2 {{ arr: q.arr, y: chk(f)? }}; ret Ok(r.arr[0].len()); }}
fn t3(f: bool) Result[usize, i64] {{ const a = [String.from({LONG}), String.from({LONG})]; const r = Q2 {{ arr: a, y: chk(f)? }}; ret Ok(r.arr[1].len()); }}
fn t4(f: bool) Result[usize, i64] {{ const q = mk(); const k = K {{ n: 1 }}; ret Ok(k.twoa(q.inner.arr, chk(f)?)); }}
fn main() i32 {{
    for f : [true, false] {{
        const a = t1(f); const b = t2(f); const c = t3(f); const d = t4(f);
        println("{{a.is_ok()}} {{b.is_ok()}} {{c.is_ok()}} {{d.is_ok()}}");
    }}
    ret 0;
}}
""", "false false false false\ntrue true true true\n"),
    # The same call storing a view the caller outlives is accepted.
    "bounded_generic_impl_store_static": ("""import std.io.println;
trait Sink[X] { fn put(self: &Self!, v: X) void; }
struct Bx[T] { v: T }
impl Sink[T] for Bx[T] { fn put(self: &Bx[T]!, v: T) void { self.v = v; } }
fn fill[S: Sink[&String]](d: &S!, s: &String) void { d.put(s); }
fn main() i32 {
    const text = String.from("abc");
    const k = String.from("k");
    var b: Bx[&String] = Bx { v: &k };
    fill(&b!, &text);
    println(b.v.as_str());
    ret 0;
}
""", "abc\n"),
    "view_through_exclusive_binding_ends": (f"""import std.io.println;
fn grow(r: &String!) void {{ r.push_str("z"); }}
fn main() i32 {{
    var d = String.from("ab");
    const r = &d!;
    const n = r.as_str().len();
    grow(r);
    println("{{}} {{}}", n, d.len());
    ret 0;
}}
""", "2 3\n"),
    "dyn_shared_then_exclusive": ("""import std.io.println;
trait Get { fn get(self: &Self) str; fn set(self: &Self!) void; }
struct Own { s: String }
impl Get for Own {
    fn get(self: &Own) str { ret self.s.as_str(); }
    fn set(self: &Own!) void { self.s = String.from("set"); }
}
fn f(d: &dyn Get!) usize { const n = d.get().len(); d.set(); ret n + d.get().len(); }
fn main() i32 {
    var d: dyn Get = Own { s: String.from("abcd") };
    println("{}", f(&d!));
    ret 0;
}
""", "7\n"),
    "generic_trait_call_stores_parameter": ("""import std.io.println;
trait Sink { fn put(self: &Self!, s: str) void; fn first(self: &Self) str; }
struct Buf { r: str }
impl Sink for Buf { fn put(self: &Buf!, s: str) void { self.r = s; } fn first(self: &Buf) str { ret self.r; } }
fn fill[T: Sink](r: &T!, s: str) void { r.put(s); }
fn main() i32 {
    const x = String.from("kept");
    var d = Buf { r: "" };
    fill(&d!, x.as_str());
    println("{}", d.first());
    ret 0;
}
""", "kept\n"),
    "loop_element_view_used_inside": (f"""import std.io.println;
fn main() i32 {{
    var a: Array[String] = Array.new();
    a.push(String.from("ab"));
    a.push(String.from("cde"));
    var total: usize = 0;
    for x : a {{ const v = x.as_str(); total += v.len(); }}
    println("{{}}", total);
    ret 0;
}}
""", "5\n"),
    "closure_returns_parameter": ("""import std.io.println;
fn main() i32 {
    const x = String.from("abc");
    const f: fn(&String) &String = |r| r;
    println("{}", f(&x).len());
    ret 0;
}
""", "3\n"),
}


# Round 2 false positives (C20z, C20an, C20ad, C20aa) and the matching
# unsafe programs.
REJECTED.update({
    # C20z: a copied `Option[str]` element still borrows the string.
    "copied_loop_element_outlives_owner": ("""import std.io.println;
fn main() i32 {
    var keep: Option[str] = None;
    if (true) {
        const s = String.from("abc");
        var arr: Array[Option[str]] = Array.new();
        arr.push(Some(s.as_str()));
        for x : arr { keep = x; }
    }
    println("{keep.is_some()}");
    ret 0;
}
""", "string view binding `keep` would outlive its owner `s`"),
    # C20aa: an exact store summary still keeps the source's owner borrowed.
    "summarized_store_keeps_owner": ("""import std.io.println;
struct H { v: str }
fn copy(dst: &H!, src: &H!) void { dst.v = src.v; }
fn take(s: String) void {}
fn main() i32 {
    const s = String.from("abc");
    var a = H { v: "x" };
    var b = H { v: s.as_str() };
    copy(&a!, &b!);
    take(s);
    println(a.v);
    ret 0;
}
""", "cannot move `s` while it is shared-borrowed"),
})
VALID.update({
    "copied_loop_element_kept": ("""import std.io.println;
fn main() i32 {
    const s = String.from("abc");
    var keep: Option[str] = None;
    if (true) {
        var arr: Array[Option[str]] = Array.new();
        arr.push(Some(s.as_str()));
        arr.push(None);
        for i, x : arr { if (i == 0) { keep = x; } }
    }
    const n: usize = match keep { Some(v): v.len(), None: 0 };
    println("{n}");
    ret 0;
}
""", "3\n"),
    "variadic_slice_copy_returned": ("""import std.io.println;
fn cp(...xs: i32) Array[i32] { ret xs[:]; }
fn main() i32 { const a = cp(1, 2, 3); println("{a.len()} {a[2]}"); ret 0; }
""", "3 3\n"),
    "borrowed_option_reference_match": ("""import std.io.println;
fn main() i32 {
    const s = String.from("abc");
    const t = String.from("de");
    const o: Option[&String] = Some(&s);
    println("{(match &o { Some(x): x, None: &t }).len()}");
    ret 0;
}
""", "3\n"),
    "summarized_store_between_arguments": ("""import std.io.println;
struct H { v: str }
fn copy(dst: &H!, src: &H!) void { dst.v = src.v; }
fn main() i32 {
    const s = String.from("abc");
    var a = H { v: "x" };
    var b = H { v: s.as_str() };
    copy(&a!, &b!);
    println(a.v);
    ret 0;
}
""", "abc\n"),
})

# C20ak, C20al: owned fields on early exits and in `free` hooks.
VALID.update({
    # A field moved into an operand is destroyed when a later operand
    # exits with `?` (a struct initializer, a call, a by-value receiver).
    "field_operand_early_exit": (f"""import std.io.println;
struct P {{ a: String, b: String }}
struct Q {{ x: String, y: i32 }}
fn chk(f: bool) Result[i32, str] {{ if (f) {{ ret Err("e"); }} ret Ok(1); }}
fn two(s: String, n: i32) i32 {{ ret n + s.len() as i32; }}
fn init(f: bool) Result[i32, str] {{
    const p = P {{ a: String.from({LONG}), b: String.from({LONG}) }};
    const q = Q {{ x: p.a, y: chk(f)? }};
    ret Ok(q.y);
}}
fn call(f: bool) Result[i32, str] {{
    const p = P {{ a: String.from({LONG}), b: String.from({LONG}) }};
    ret Ok(two(p.a, chk(f)?));
}}
fn array(f: bool) Result[i32, str] {{
    const p = P {{ a: String.from({LONG}), b: String.from({LONG}) }};
    const q = [p.a, if (chk(f)? == 1) {{ String.from({LONG}) }} else {{ String.from({LONG}) }}];
    ret Ok(q[1].len() as i32);
}}
impl P {{ pub fn go(self: P, f: bool) Result[i32, str] {{ ret Ok(two(self.a, chk(f)?)); }} }}
fn main() i32 {{
    println("{{init(true).is_err()}} {{init(false).unwrap()}}");
    println("{{call(true).is_err()}} {{call(false).unwrap()}}");
    println("{{array(true).is_err()}} {{array(false).unwrap()}}");
    const p = P {{ a: String.from({LONG}), b: String.from({LONG}) }};
    println("{{p.go(true).is_err()}}");
    ret 0;
}}
""", "true 1\ntrue 57\ntrue 56\ntrue\n"),
    # C20af: a `void` closure whose body calls a closure with a `Copy`
    # result discards it.
    "void_closure_calls_closure": ("""import std.io.println;
fn main() i32 {
    var n = 1;
    const f: fn() void = || (|| n += 1)();
    f();
    println("{n}");
    ret 0;
}
""", "2\n"),
    # Assigning a field of `self` in its `free` hook destroys the old value,
    # unless the hook moved it out first.
    "hook_assigns_self_field": (f"""import std.io.println;
struct H {{ a: String, b: String }}
fn take(s: String) usize {{ ret s.len(); }}
impl H {{
    pub fn free(self: H) void {{
        self.a = String.from({LONG});
        const n = take(self.b);
        self.b = String.from("short");
        println("free {{n}} {{self.a.len()}} {{self.b.len()}}");
    }}
}}
fn main() i32 {{ const h = H {{ a: String.from({LONG}), b: String.from({LONG}) }}; ret 0; }}
""", "free 56 56 5\n"),
})


# C20bd (audit round 3): an operand evaluated before the rest of an
# interpolation, struct literal or fixed-array literal keeps what it reads
# borrowed until the value is built.
REJECTED.update({
    "interpolation_view_then_clear": (f"""import std.io.println;
fn main() i32 {{
    var s: String = String.from({LONG});
    println("{{s.as_str()}}{{s.clear()}}");
    ret 0;
}}
""", "cannot replace `s` while an evaluated operand needs its storage"),
    "interpolation_owner_then_move": (f"""import std.io.println;
fn take(x: String) i32 {{ ret 1; }}
fn main() i32 {{
    var s: String = String.from({LONG});
    println("{{s}}{{take(s)}}");
    ret 0;
}}
""", "cannot move `s` while it is shared-borrowed"),
    "struct_literal_view_then_move": (f"""import std.io.println;
struct W {{ a: str, n: i32 }}
fn take(x: String) i32 {{ ret 1; }}
fn show(w: W) void {{ println(w.a); }}
fn main() i32 {{
    var s: String = String.from({LONG});
    show(W {{ a: s.as_str(), n: take(s) }});
    ret 0;
}}
""", "cannot move `s` while it is shared-borrowed"),
    "fixed_array_view_then_reset": (f"""import std.io.println;
fn reset_s(s: &String!) i32 {{ s.clear(); ret 0; }}
fn lit(n: i32) str {{ ret "zz"; }}
fn main() i32 {{
    var s: String = String.from({LONG});
    const f: [str; 2] = [s.as_str(), lit(reset_s(&s!))];
    println(f[0]);
    ret 0;
}}
""", "cannot exclusively borrow `s` while it is already borrowed"),
})
VALID.update({
    "literal_operands_share_owner": (f"""import std.io.println;
struct W {{ a: str, n: usize }}
fn main() i32 {{
    var s: String = String.from("abc");
    println("{{s.as_str()}} {{s.len()}} {{s}}");
    const w = W {{ a: s.as_str(), n: s.len() }};
    const f: [str; 2] = [s.as_str(), s.as_str()];
    println("{{w.a}} {{w.n}} {{f[1]}}");
    s.clear();
    println("[{{s}}]");
    ret 0;
}}
""", "abc 3 abc\nabc 3 abc\n[]\n"),
})


# C20be (audit round 3): the loop variable of `for x : it` over a user
# iterator owns its item for one iteration, and `next`'s `Option` storage is
# released (each iteration leaked both).
VALID.update({
    "iterator_items_destroyed": (f"""import std.io.println;
struct D {{ s: String, id: i64 }}
impl D {{ pub fn free(self: D) void {{ println("free {{self.id}}"); }} }}
struct Gen {{ left: i64 }}
impl Gen {{
    fn has_next(self: &Gen!) bool {{ ret self.left > 0; }}
    fn next(self: &Gen!) Option[D] {{ self.left -= 1; ret Option.Some(D {{ s: String.from({LONG}), id: self.left + 1 }}); }}
}}
struct Words {{ left: i64 }}
impl Words {{
    fn has_next(self: &Words!) bool {{ ret self.left > 0; }}
    fn next(self: &Words!) Option[str] {{ self.left -= 1; if (self.left == 0) {{ ret Option.Some("last"); }} ret Option.Some("word"); }}
}}
struct Nums {{ left: i64 }}
impl Nums {{
    fn has_next(self: &Nums!) bool {{ ret true; }}
    fn next(self: &Nums!) Option[i64] {{ self.left -= 1; if (self.left < 0) {{ ret Option.None; }} ret Option.Some(self.left); }}
}}
fn take(d: D) usize {{ ret d.s.len(); }}
fn opt(b: bool) Option[i64] {{ if (b) {{ ret Option.Some(1); }} ret Option.None; }}
fn early(b: bool) Option[i64] {{
    for d : Gen {{ left: 3 }} {{ if (d.id == 2) {{ const n = opt(b)?; }} }}
    ret Option.Some(0);
}}
fn main() i32 {{
    var keep: Array[D] = Array.new();
    for d : Gen {{ left: 3 }} {{ if (d.id == 2) {{ keep.push(d); }} }}
    println("kept {{keep.len()}}");
    for d : Gen {{ left: 3 }} {{ if (d.id == 2) {{ break; }} }}
    println("broke");
    for i, d : Gen {{ left: 2 }} {{ if (i == 0) {{ continue; }} println("i {{i}}"); }}
    const e = early(false);
    println("early");
    var total: usize = 0;
    for w : Words {{ left: 3 }} {{ total += w.len(); }}
    for n : Nums {{ left: 3 }} {{ total += n as usize; }}
    println("total {{total}}");
    ret 0;
}}
""", "free 3\nfree 1\nkept 1\nfree 3\nfree 2\nbroke\nfree 2\ni 1\nfree 1\n"
     "free 3\nfree 2\nearly\ntotal 15\nfree 2\n"),
})


# C20bb, C20bc (audit round 3): a closure's parameters reach its caller's
# storage like a function's, but calls through `fn` values apply no
# summaries: what crosses a thread or is stored through a parameter is
# checked in the closure body.
REJECTED.update({
    "closure_parameter_crosses_qo": (f"""import std.io.println;
import std.thread;
fn work(n: usize) usize {{ thread.sleep(50 as u64); ret n; }}
fn main() i32 {{
    const g: fn(&String) Qoroutine[usize] = |x| qo || work(x.len());
    var q = qo work(0 as usize);
    if (true) {{
        const s = String.from({LONG});
        q = g(&s);
    }}
    println("{{q.join().unwrap()}}");
    ret 0;
}}
""", "cannot cross a thread boundary through `qoroutine.__qo_spawn`"),
    "closure_parameter_to_named_sender": (f"""import std.thread;
struct P {{ name: String }}
fn work(n: usize) usize {{ ret n; }}
fn start(p: &P) Qoroutine[usize] {{ ret qo || work(p.name.len()); }}
fn main() i32 {{
    const g: fn(&P) Qoroutine[usize] = |p| start(p);
    const p = P {{ name: String.from({LONG}) }};
    ret g(&p).join().unwrap() as i32;
}}
""", "cannot cross a thread boundary through `start`"),
    "closure_parameter_sent": ("""fn main() i32 {
    const ch: Channel[fn() usize] = Channel.new(2);
    const g: fn(&Channel[fn() usize], fn() usize) void = |c, f| c.send(f);
    g(&ch, || 1 as usize);
    ret 0;
}
""", "cannot cross a thread boundary through `Channel.send`"),
    "closure_parameter_spawned": ("""import std.thread;
fn main() i32 {
    const g: fn(fn() usize) thread.JoinHandle[usize] = |f| thread.spawn(f).unwrap();
    ret g(|| 1 as usize).join().unwrap() as i32;
}
""", "cannot cross a thread boundary through `thread.spawn`"),
    "closure_stores_by_value_parameter": (f"""import std.io.println;
fn main() i32 {{
    var arr: Array[str] = Array.new();
    const f: fn(&Array[str]!, String) void = |a, t| a.push(t.as_str());
    f(&arr!, String.from({LONG}));
    println("{{arr.get(0)}}");
    ret 0;
}}
""", "cannot store a view of `t` through `a`"),
    "closure_stores_environment_view": (f"""import std.io.println;
fn main() i32 {{
    var arr: Array[str] = Array.new();
    if (true) {{
        const s = String.from({LONG});
        const f: fn(&Array[str]!) void = |a| a.push(s.as_str());
        f(&arr!);
    }}
    println("{{arr.get(0)}}");
    ret 0;
}}
""", "cannot store a view of `s` through `a`"),
    # ... but a view of an outer owner stored through it still may not
    # outlive that owner.
    "closure_stored_view_outlives_owner": (f"""import std.io.println;
fn main() i32 {{
    var arr: Array[str] = Array.new();
    if (true) {{
        const s = String.from({LONG});
        const v = s.as_str();
        const k: fn(&Array[str]!) void = |a| a.push(v);
        k(&arr!);
    }}
    println("{{arr.get(0)}}");
    ret 0;
}}
""", "refers to an unavailable owner `s`"),
    "closure_stores_environment_reference": ("""import std.io.println;
fn main() i32 {
    var arr: Array[&i64] = Array.new();
    if (true) {
        const k: i64 = 77;
        const f: fn(&Array[&i64]!) void = |a| a.push(&k);
        f(&arr!);
    }
    println("{*arr.get(0)}");
    ret 0;
}
""", "cannot store a view of `k` through `a`"),
})
VALID.update({
    "closure_parameters_checked_in_body": ("""import std.io.println;
import std.thread;
fn total(xs: &Array[String]) usize { ret xs.len(); }
fn main() i32 {
    var arr: Array[str] = Array.new();
    const s = String.from("a long string that is definitely more than 32 bytes long");
    const put: fn(&Array[str]!, str) void = |a, t| a.push(t);
    put(&arr!, s.as_str());
    put(&arr!, "lit");
    const view: fn(&String) str = |x| x.as_str();
    println("{arr.len()} {view(&s).len()} {arr.get(1)}");
    const ch: Channel[String] = Channel.new(4);
    const send: fn(&Channel[String], String) void = |c, v| c.send(v);
    send(&ch, String.from("msg"));
    println(ch.receive().unwrap().as_str());
    const run: fn(fn() usize) usize = |f| f();
    println("{run(|| 7)}");
    const spawn_owned: fn(String) thread.JoinHandle[usize] = |v| thread.spawn(|| v.len()).unwrap();
    const h = spawn_owned(String.from("abc"));
    println("{h.join().unwrap()}");
    const lens: fn(&Array[String]) usize = |xs| total(xs);
    var owned: Array[String] = Array.new();
    owned.push(String.from("ab"));
    println("{lens(&owned)}");
    ret 0;
}
""", "2 56 lit\nmsg\n7\n3\n1\n"),
    # Review of round 3: a captured view or reference (not the closure's own
    # value) may be stored through a closure parameter; callers keep its
    # owner borrowed.
    "closure_stores_captured_view": (f"""import std.io.println;
struct H {{ r: &String }}
fn main() i32 {{
    const s = String.from({LONG});
    var arr: Array[str] = Array.new();
    const f: fn(&Array[str]!, H) void = |a, h| a.push(h.r.as_str());
    f(&arr!, H {{ r: &s }});
    const g: fn(&Array[str]!, Option[str]) void = |a, o| a.push(o.unwrap());
    g(&arr!, Some(s.as_str()));
    const v = s.as_str();
    const k: fn(&Array[str]!) void = |a| a.push(v);
    k(&arr!);
    const m: fn(&Array[str]!, &String) void = |a, x| a.push(x.as_str());
    m(&arr!, &s);
    const n: i64 = 5;
    const r = &n;
    var refs: Array[&i64] = Array.new();
    const keep: fn(&Array[&i64]!) void = |a| a.push(r);
    keep(&refs!);
    println("{{arr.len()}} {{arr.get(3).len()}} {{*refs.get(0)}}");
    ret 0;
}}
""", "4 56 5\n"),
})


# C20bp (review of round 3): a holder local carrying an exclusive
# capability hands it to a consuming call's result; a store through the
# result lands in the capability's owner.
REJECTED.update({
    "carried_capability_result_store": (f"""import std.io.println;
fn main() i32 {{
    var arr: Array[str] = Array.new();
    if (true) {{
        const s = String.from({LONG});
        const o: Option[&Array[str]!] = Some(&arr!);
        o.unwrap().push(s.as_str());
    }}
    println(arr.get(0));
    ret 0;
}}
""", "value `arr` refers to an unavailable owner `s`"),
    "carried_capability_parameter_store": (f"""import std.io.println;
fn put(o: Option[&Array[str]!]) void {{
    const s = String.from({LONG});
    o.unwrap().push(s.as_str());
}}
fn main() i32 {{
    var arr: Array[str] = Array.new();
    put(Some(&arr!));
    println(arr.get(0));
    ret 0;
}}
""", "cannot store a view of `s` through `o`"),
    "carried_capability_summary": (f"""import std.io.println;
fn put(o: Option[&Array[str]!], v: str) void {{ o.unwrap().push(v); }}
fn main() i32 {{
    var arr: Array[str] = Array.new();
    if (true) {{
        const s = String.from({LONG});
        put(Some(&arr!), s.as_str());
    }}
    println(arr.get(0));
    ret 0;
}}
""", "value `arr` refers to an unavailable owner `s`"),
})
VALID.update({
    "carried_capability_store_in_scope": (f"""import std.io.println;
fn put(o: Option[&Array[str]!], v: str) void {{ o.unwrap().push(v); }}
fn main() i32 {{
    const s = String.from({LONG});
    var arr: Array[str] = Array.new();
    const o: Option[&Array[str]!] = Some(&arr!);
    o.unwrap().push(s.as_str());
    put(Some(&arr!), "lit");
    println("{{arr.len()}} {{arr.get(1)}} {{arr.get(0).len()}}");
    ret 0;
}}
""", "2 lit 56\n"),
})


# C20bl (review of round 3): a generic owner that only a temporary, a match
# binding or an iterator item holds still gets its specialized destructor.
VALID.update({
    "generic_owner_temporaries_destroyed": (f"""import std.io.println;
struct D {{ s: String, id: i64 }}
impl D {{ pub fn free(self: D) void {{ println("free {{self.id}}"); }} }}
struct H[T] {{ v: T, id: i64 }}
impl H[T] {{ pub fn free(self: H[T]) void {{ println("hfree {{self.id}}"); }} }}
struct BG {{ left: i64 }}
impl BG {{
    fn has_next(self: &BG!) bool {{ ret self.left > 0; }}
    fn next(self: &BG!) Option[Box[D]] {{ self.left -= 1; ret Option.Some(Box.new(D {{ s: String.from({LONG}), id: self.left + 50 }})); }}
}}
fn opt(b: bool) Option[i64] {{ if (b) {{ ret Option.Some(1); }} ret Option.None; }}
fn mkb(n: i64) Box[D] {{ ret Box.new(D {{ s: String.from({LONG}), id: n }}); }}
fn mkh(n: i64) H[String] {{ ret H {{ v: String.from({LONG}), id: n }}; }}
fn guard(b: bool) Option[i64] {{
    const r = match mkh(4) {{ x if opt(b)? > 0: 1, _: 0 }};
    ret Option.Some(r);
}}
fn main() i32 {{
    mkb(1);
    const r = match mkb(2) {{ x: 3 }};
    const g = guard(false);
    var b = BG {{ left: 1 }};
    for x : &b! {{ println("item"); }}
    println("{{r}}");
    ret 0;
}}
""", "free 1\nfree 2\nhfree 4\nitem\nfree 50\n3\n"),
})


# C20bh, C20bj (audit round 3, false positives): a reference rebound on
# every continuing path of an `if`/`else` releases its old referent; an
# owned field of a closure's by-value parameter is its result.
VALID.update({
    "rebound_on_every_path": (f"""import std.io.println;
struct P {{ name: String, n: i64 }}
fn pick(c: bool) i32 {{
    var a: i32 = 1;
    var b: i32 = 2;
    var r = &a;
    if c {{ r = &b; }} else {{ r = &b; }}
    a = 5;
    if c {{ r = &b; }} else {{ ret a; }}
    a = 6;
    ret *r + a;
}}
fn main() i32 {{
    const f: fn(P) String = |p| p.name;
    const s = f(P {{ name: String.from({LONG}), n: 1 }});
    println("{{pick(true)}} {{s.len()}}");
    ret 0;
}}
""", "8 56\n"),
})
REJECTED.update({
    "rebound_on_one_path": ("""fn main() i32 {
    var a: i32 = 1;
    var b: i32 = 2;
    const c = a > 0;
    var r = &a;
    if c { r = &b; } else { }
    a = 5;
    ret *r;
}
""", "cannot mutate `a` while it is shared-borrowed"),
})


# C20bu (review of C5): a reference another call returned, passed to a
# reference-returning call, keeps its owner borrowed while the result lives.
REJECTED["nested_reference_call_result"] = (f"""import std.io.println;
fn pick(x: &String, d: &String) &String {{ ret x; }}
fn main() i32 {{
    const d = String.from("dflt");
    var a: Array[String] = Array.new();
    a.push(String.from({LONG}));
    const r = pick(a.get_ref(0), &d);
    a.set(0, String.from("x"));
    println(r.as_str());
    ret 0;
}}
""", "cannot mutate `a` while it is shared-borrowed")
REJECTED["nested_reference_call_ref_binding"] = (f"""import std.io.println;
fn pick(x: &Option[String], d: &String) &String {{ ret match x {{ Some(ref v): v, None: d }}; }}
fn main() i32 {{
    const d = String.from("dflt");
    var a: Array[Option[String]] = Array.new();
    a.push(Option.Some(String.from({LONG})));
    const r = pick(a.get_ref(0), &d);
    a.set(0, Option.None);
    println(r.as_str());
    ret 0;
}}
""", "cannot mutate `a` while it is shared-borrowed")
VALID["nested_reference_call_result_ends"] = (f"""import std.io.println;
fn pick(x: &String, d: &String) &String {{ ret x; }}
fn main() i32 {{
    const d = String.from("dflt");
    var a: Array[String] = Array.new();
    a.push(String.from({LONG}));
    const r = pick(a.get_ref(0), &d);
    println(r.as_str());
    a.set(0, String.from("x"));
    println(a.get_ref(0).as_str());
    ret 0;
}}
""", "a long string that is definitely more than 32 bytes long\nx\n")


# C20bs (review of round 3): an interpolated literal used as an owned
# temporary (`t += "{n} .."`, `"{n} ..".as_str()`, `.len()`) is destroyed.
VALID["interpolated_temporaries_destroyed"] = (f"""import std.io.println;
fn take(s: String) usize {{ ret s.len(); }}
fn main() i32 {{
    var t = String.from("x");
    const n: i64 = 5;
    t += "{{n}} a long string that is definitely more than 32 bytes long";
    t.push_str("{{n}} a long string that is definitely more than 32 bytes long".as_str());
    const l = "{{n}} a long string that is definitely more than 32 bytes long".len();
    const k = take("{{n}} a long string that is definitely more than 32 bytes long");
    println("{{t.len()}} {{l}} {{k}}");
    ret 0;
}}
""", "117 58 58\n")


REJECTED.update({
    # C18 audit (2026-12-16): a field moved out of a local keeps what it
    # held (plan C20by).
    "moved_field_keeps_held_view": (f"""import std.io;
struct In {{ s: str }}
struct Out {{ i: In }}
fn main() i32 {{ var o = In {{ s: "x" }}; if true {{ const s = String.from({LONG}); const q = Out {{ i: In {{ s: s.as_str() }} }}; o = q.i; }} io.println("{{o.s}}"); ret 0; }}
""", "would outlive its owner `s`"),
    "moved_enum_field_payload": (f"""import std.io;
enum E {{ A(str), B }}
struct H {{ e: E }}
fn main() i32 {{ var keep: str = "k"; if true {{ const s = String.from({LONG}); const h = H {{ e: E.A(s.as_str()) }}; keep = match h.e {{ A(v): v, B: "b", }}; }} io.println(keep); ret 0; }}
""", "would outlive its owner `s`"),
    "moved_field_keeps_exclusive_loan": (f"""import std.io;
struct EI {{ r: &String! }}
struct EO {{ i: EI }}
fn main() i32 {{ var t = String.from("t"); var s = String.from({LONG}); var o = EI {{ r: &t! }}; if true {{ var w = EO {{ i: EI {{ r: &s! }} }}; o = w.i; }} const v = s.as_str(); o.r.push_str({LONG}); io.println(v); ret 0; }}
""", "borrows owner `s`"),
    # A call producing a template `U` holds what its arguments borrow
    # (plan C20bx).
    "generic_result_borrows_local": (f"""import std.io;
fn view(p: &String) str {{ ret p.as_str(); }}
fn mk[U](f: fn(&String) U) U {{ const s = String.from({LONG}); ret f(&s); }}
fn main() i32 {{ const r = mk(view); io.println("{{r}}"); ret 0; }}
""", "it borrows `s`"),
    "generic_result_stored_through_parameter": (f"""import std.io;
fn view(p: &String) str {{ ret p.as_str(); }}
fn mk[U](f: fn(&String) U, out: &Option[U]!) void {{ const s = String.from({LONG}); *out = Some(f(&s)); }}
fn main() i32 {{ var o: Option[str] = None; mk(view, &o!); io.println("{{o.unwrap()}}"); ret 0; }}
""", "would outlive `s`"),
    # Review of C20bx: a template value keeps what it holds through
    # locals, `if`/`match`, fields, `unwrap` and generic helpers.
    "generic_result_through_local": (f"""import std.io;
fn view(p: &String) str {{ ret p.as_str(); }}
fn pr(x: str) void {{ io.println(x); }}
fn mk[U](f: fn(&String) U, g: fn(U) void, d: U) void {{ var k: U = d; if true {{ const s = String.from({LONG}); const t = f(&s); k = t; }} g(k); }}
fn main() i32 {{ mk(view, pr, "d"); ret 0; }}
""", "would outlive its owner `s`"),
    "generic_result_through_helper": (f"""import std.io;
fn view(p: &String) str {{ ret p.as_str(); }}
fn id[V](v: V) V {{ ret v; }}
fn mk[U](f: fn(&String) U) U {{ const s = String.from({LONG}); const x = f(&s); ret id(x); }}
fn main() i32 {{ const r = mk(view); io.println("{{r}}"); ret 0; }}
""", "it borrows `s`"),
    "generic_result_through_match_and_unwrap": (f"""import std.io;
fn view(p: &String) str {{ ret p.as_str(); }}
struct W[T] {{ v: T }}
fn mk[U](f: fn(&String) U, c: bool) U {{ const s = String.from({LONG}); const o: Option[U] = Some(f(&s)); const w = W {{ v: o.unwrap() }}; ret if c {{ w.v }} else {{ w.v }}; }}
fn main() i32 {{ const r = mk(view, true); io.println("{{r}}"); ret 0; }}
""", "it borrows `s`"),
    # A trait-bound receiver may lend itself (`c[0]`, `c.get()` with
    # `C: Index[usize, T]` / `C: G[T]` and `T = str`).
    "generic_index_bound_lends_receiver": (f"""import std.io;
struct S {{ s: String }}
impl Index[usize, str] for S {{ fn index(self: &S, i: usize) str {{ ret self.s.as_str(); }} }}
fn first[T, C: Index[usize, T]](c: C) T {{ ret c[0]; }}
fn main() i32 {{ const r = first[str, S](S {{ s: String.from({LONG}) }}); io.println(r); ret 0; }}
""", "it borrows `c`"),
    "generic_trait_bound_lends_receiver": (f"""import std.io;
struct S {{ s: String }}
trait G[T] {{ fn get(self: &Self) T; }}
impl G[str] for S {{ fn get(self: &S) str {{ ret self.s.as_str(); }} }}
fn first[T, C: G[T]](c: C) T {{ ret c.get(); }}
fn main() i32 {{ const r = first[str, S](S {{ s: String.from({LONG}) }}); io.println(r); ret 0; }}
""", "it borrows `c`"),
    # Re-audit of C20bx (heuristics replaced by specialization rechecks):
    # a user container's method may lend its own storage as `T`, and a
    # struct `T` may point into another `T`.
    "generic_container_method_lends_itself": (f"""import std.io;
fn view(p: &String) str {{ ret p.as_str(); }}
struct H[T] {{ s: String, d: T }}
impl H[T] {{ fn get(self: &H[T], f: fn(&String) T) T {{ ret f(&self.s); }} }}
fn g[T](h: H[T], f: fn(&String) T) T {{ ret h.get(f); }}
fn main() i32 {{ const h: H[str] = H {{ s: String.from({LONG}), d: "d" }}; const r = g[str](h, view); io.println(r); ret 0; }}
""", "specialization `g<str>`"),
    "generic_struct_result_points_into_argument": (f"""import std.io;
struct S {{ s: String, v: str }}
fn dup(p: &S) S {{ ret S {{ s: String.from("o"), v: p.s.as_str() }}; }}
fn apply[T](v: T, f: fn(&T) T) T {{ ret f(&v); }}
fn main() i32 {{ const r = apply(S {{ s: String.from({LONG}), v: "v" }}, dup); io.println(r.v); ret 0; }}
""", "specialization `apply<S>`"),
    # Second re-audit: an untyped local bound from a bound `Index`, and a
    # concrete argument named like another type parameter.
    # A `str` result through `&v` borrows what `v` views; a local view
    # still ties the result to its owner (plan C20cf).
    "str_reference_argument_of_local_view": (f"""import std.io;
fn id(s: &str) str {{ ret *s; }}
fn bad() str {{ const s = String.from({LONG}); const v = s.as_str(); ret id(&v); }}
fn main() void {{ const r = bad(); io.println("{{r}}"); }}
""", "it borrows `s`"),
    "str_reference_argument_through_fn_value": (f"""import std.io;
fn call(f: fn(&str) str, v: str) str {{ ret f(&v); }}
fn bad() str {{ const s = String.from({LONG}); const v = s.as_str(); ret call(|p| *p, v); }}
fn main() void {{ const r = bad(); io.println("{{r}}"); }}
""", "it borrows `s`"),
    "owned_field_element_of_local": (f"""import std.io;
struct G {{ a: Array[str] }}
fn put(g: &G!, s: &String) void {{ g.a.push(s.as_str()); }}
fn bad() str {{ const s = String.from({LONG}); var g = G {{ a: Array.new() }}; put(&g!, &s); ret g.a[0]; }}
fn main() void {{ const r = bad(); io.println("{{r}}"); }}
""", "cannot return a borrowed value"),
    # A `fn` value's reference parameters reborrow (plan C20ca); aliasing
    # and a held exclusive result are still errors.
    "fn_value_exclusive_reference_aliased": ("""import std.io;
fn both(a: &String!, b: &String!) usize { a.push_str("1"); b.push_str("2"); ret a.len(); }
fn run(f: fn(&String!, &String!) usize, s: &String!) usize { ret f(s, s); }
fn main() void { var s = String.from("ab"); const n = run(both, &s!); io.println("{n}"); }
""", "together with another use of `s`"),
    "fn_value_exclusive_result_held": ("""import std.io;
fn me(a: &String!) &String! { ret a; }
fn run(f: fn(&String!) &String!, s: &String!) usize { const r = f(s); s.push_str("x"); r.push_str("y"); ret r.len(); }
fn main() void { var s = String.from("ab"); const n = run(me, &s!); io.println("{n}"); }
""", "cannot use `s` while it is exclusively borrowed"),
    # A nested generic holding an owner still lends it (plan C20cc).
    "nested_generic_owner_view_escapes": (f"""import std.io;
struct W[T] {{ v: T }}
fn bad() str {{ var w: W[W[String]] = W {{ v: W {{ v: String.from({LONG}) }} }}; ret w.v.v.as_str(); }}
fn main() void {{ const r = bad(); io.println("{{r}}"); }}
""", "it borrows `w`"),
    # Review of C20cf (updated by C20cj/C20dl): `for h : gs` carries `gs`'s
    # viewed owner `s`, so `ret h.a[0]` still rejects the escape as borrowing `s`.
    "loop_binding_field_element_escapes": (f"""import std.io;
struct G {{ a: Array[str] }}
fn bad() str {{ const s = String.from({LONG}); var gs: Array[G] = Array.new(); var g = G {{ a: Array.new() }}; g.a.push(s.as_str()); gs.push(g); for h : gs {{ ret h.a[0]; }} ret ""; }}
fn main() void {{ const r = bad(); io.println("{{r}}"); }}
""", "it borrows `s`"),
    "loop_binding_fixed_field_element_stored": (f"""import std.io;
struct G {{ a: [str; 1] }}
fn bad() str {{ const s = String.from({LONG}); var gs: Array[G] = Array.new(); gs.push(G {{ a: [s.as_str()] }}); var out: str = ""; for h : gs {{ out = h.a[0]; }} ret out; }}
fn main() void {{ const r = bad(); io.println("{{r}}"); }}
""", "S10"),
    # Plan C20bk: a referent that owns text still lends it to a `str` result.
    "str_result_through_owning_referent": ("""import std.io;
fn first(a: &Array[String]) str { ret a.get_ref(0).as_str(); }
fn main() void { var arr: Array[String] = Array.new(); arr.push(String.from("a long string that lives on the heap!!")); const v = first(&arr); const x = arr.remove(0); io.println("{v} {x}"); }
""", "cannot mutate `arr` while it is shared-borrowed"),
    "str_result_through_view_array_of_local": (f"""import std.io;
fn first(a: &Array[str]) str {{ ret a[0]; }}
fn bad() str {{ const s = String.from({LONG}); var arr: Array[str] = Array.new(); arr.push(s.as_str()); ret first(&arr); }}
fn main() void {{ const r = bad(); io.println("{{r}}"); }}
""", "it borrows `s`"),
    # Review of C20bk: an `unsafe` view of a byte buffer lends its owner,
    # and a consuming loop's element holds what the container held.
    "str_view_of_byte_array_referent": ("""import std.io;
import std.core;
fn view(x: &Array[u8]) str { unsafe { ret core.str_from_ptr(x.as_ptr()); } }
fn mk() str {
    var x: Array[u8] = Array.new();
    for i : 0..40 { x.push(65 + (i % 26) as u8); }
    x.push(0);
    ret view(&x);
}
fn main() void { const v = mk(); io.println("{v}"); }
""", "it borrows `x`"),
    "consuming_loop_struct_element_through_reference": (f"""import std.io;
struct W {{ t: str }}
fn first(w: &W) str {{ ret w.t; }}
fn bad() str {{ const s = String.from({LONG}); var ws: Array[W] = Array.new(); ws.push(W {{ t: s.as_str() }}); for w : ws {{ ret first(&w); }} ret ""; }}
fn main() void {{ const v = bad(); io.println("{{v}}"); }}
""", "it borrows `s`"),
    "consuming_loop_struct_element_by_value": (f"""import std.io;
struct W {{ t: str }}
fn take(w: W) str {{ ret w.t; }}
fn bad() str {{ const s = String.from({LONG}); var ws: Array[W] = Array.new(); ws.push(W {{ t: s.as_str() }}); for w : ws {{ ret take(w); }} ret ""; }}
fn main() void {{ const v = bad(); io.println("{{v}}"); }}
""", "it borrows `s`"),
    # C20bq/C20br: complete effects through pure intrinsics and closed
    # `fn`-value calls keep real stores visible.
    "closed_fn_value_target_stores": (f"""import std.io;
fn put(a: &Array[str]!, b: &String) void {{ a.push(b.as_str()); }}
fn outer(a: &Array[str]!, b: &String, f: fn(&Array[str]!, &String) void) usize {{ f(a, b); ret a.len(); }}
fn main() void {{ var arr: Array[str] = Array.new(); if true {{ const s = String.from({LONG}); const n = outer(&arr!, &s, put); io.println("{{n}}"); }} io.println("{{arr[0]}}"); }}
""", "refers to an unavailable owner `s`"),
    "local_closure_stores_through_parameter": (f"""import std.io;
fn outer(a: &Array[str]!, b: &String) usize {{ const f: fn(&Array[str]!, &String) void = |x, y| x.push(y.as_str()); f(a, b); ret a.len(); }}
fn main() void {{ var arr: Array[str] = Array.new(); if true {{ const s = String.from({LONG}); const n = outer(&arr!, &s); io.println("{{n}}"); }} io.println("{{arr[0]}}"); }}
""", "refers to an unavailable owner `s`"),
    "store_beside_string_len": (f"""import std.io;
fn outer(a: &Array[str]!, b: &String) usize {{ a.push(b.as_str()); ret a.len() + b.len(); }}
fn main() void {{ var arr: Array[str] = Array.new(); if true {{ const s = String.from({LONG}); const n = outer(&arr!, &s); io.println("{{n}}"); }} io.println("{{arr[0]}}"); }}
""", "refers to an unavailable owner `s`"),
    # Review of C20bq: a closure typed over its creator's type parameter
    # `S`, which shadows `struct S`, is a possible target of any `fn` value.
    "shadowed_parameter_closure_target": (f"""import std.io;
struct S {{ k: i32, }}
fn nop(x: &Array[str]!, y: &String, z: i32) void {{ }}
fn mk[S](d: S) fn(&Array[str]!, &String, S) void {{ ret |x, y, z| x.push(y.as_str()); }}
fn main() void {{
    var arr: Array[str] = Array.new();
    var f: fn(&Array[str]!, &String, i32) void = nop;
    f = mk(5);
    if true {{ const s = String.from({LONG}); f(&arr!, &s, 7); }}
    io.println("{{arr[0]}}");
}}
""", "refers to an unavailable owner `s`"),
    "shadowed_parameter_closure_through_summary": (f"""import std.io;
struct S {{ k: i32, }}
fn nop(x: &Array[str]!, y: &String, z: i32) void {{ }}
fn mk[S](d: S) fn(&Array[str]!, &String, S) void {{ ret |x, y, z| x.push(y.as_str()); }}
fn outer(a: &Array[str]!, b: &String, f: fn(&Array[str]!, &String, i32) void) usize {{ f(a, b, 7); ret a.len(); }}
fn main() void {{
    var arr: Array[str] = Array.new();
    const t = String.from("x");
    const n0 = outer(&arr!, &t, nop);
    if true {{ const s = String.from({LONG}); const n = outer(&arr!, &s, mk(5)); io.println("{{n}}"); }}
    io.println("{{arr[0]}}");
}}
""", "refers to an unavailable owner `s`"),
    # Plan C20ck: a callee pushing a view still stores it.
    "store_through_callee_push": (f"""import std.io;
fn put(a: &Array[str]!, b: str) void {{ a.push(b); }}
fn main() void {{ var arr: Array[str] = Array.new(); if true {{ const s = String.from({LONG}); put(&arr!, s.as_str()); }} io.println("{{arr[0]}}"); }}
""", "refers to an unavailable owner `s`"),
    # Plan C20cn: a `str` copied out of another parameter's elements is
    # still a view of the inner owner.
    "element_view_through_second_parameter": (f"""import std.io;
fn f(a: &Array[str]!, b: &Array[str]!, s: str) void {{ b.push(s); a.push(b[0]); }}
fn main() void {{
    var a: Array[str] = Array.new();
    var b: Array[str] = Array.new();
    if true {{ const s = String.from({LONG}); f(&a!, &b!, s.as_str()); }}
    io.println("{{a[0]}}");
}}
""", "refers to an unavailable owner `s`"),
    # A target that can hold references still borrows the source itself.
    "reference_into_second_parameter": ("""import std.io;
fn f(a: &Array[&Array[str]]!, b: &Array[str]) void { a.push(b); }
fn main() void {
    var a: Array[&Array[str]] = Array.new();
    if true { var b: Array[str] = Array.new(); b.push("x"); f(&a!, &b); }
    io.println("{a.len()}");
}
""", "refers to an unavailable owner `b`"),
    # Review of C20cn: `&r` of a reference variable lends its referent.
    "store_through_reference_variable_source": (f"""import std.io;
fn f(out: &Array[str]!, r: &&String) void {{ const x: &String = *r; out.push(x.as_str()); }}
fn main() void {{
    var out: Array[str] = Array.new();
    if true {{ var s = String.from({LONG}); const r = &s; f(&out!, &r); }}
    io.println("{{out[0]}}");
}}
""", "refers to an unavailable owner `s`"),
    "store_through_reference_variable_views": (f"""import std.io;
fn f(out: &Array[str]!, r: &&Array[str]) void {{ const a: &Array[str] = *r; out.push(a[0]); }}
fn main() void {{
    var out: Array[str] = Array.new();
    var s = String.from({LONG});
    if true {{ var a: Array[str] = Array.new(); a.push(s.as_str()); const r = &a; f(&out!, &r); }}
    s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz");
    io.println("{{out[0]}}");
}}
""", "cannot mutate `s` while it is shared-borrowed"),
    # Plan C20cp (pre-existing, review of C20cn): a `str` result through
    # `&r` of a reference variable views what `r` refers to.
    "str_result_through_reference_variable": (f"""import std.io;
fn g(r: &&String) str {{ const x: &String = *r; ret x.as_str(); }}
fn main() void {{
    var o: str = "";
    if true {{ var s = String.from({LONG}); const r = &s; o = g(&r); }}
    io.println("{{o}}");
}}
""", "refers to an unavailable owner `s`"),
    # Plan C20cq (pre-existing): an iterator the loop consumes yields a
    # view of its own `String`; the loop's copy dies with the loop.
    "consumed_iterator_self_view_escapes": (f"""import std.io;
struct Chars {{ s: String, i: usize }}
impl Chars {{
    fn has_next(self: &Chars!) bool {{ ret self.i < 1; }}
    fn next(self: &Chars!) Option[str] {{ if self.i >= 1 {{ ret None; }} self.i += 1; ret Some(self.s.as_str()); }}
}}
fn main() void {{
    var keep: str = "";
    if true {{ var c = Chars {{ s: String.from({LONG}), i: 0 }}; for x : c {{ keep = x; }} }}
    io.println("{{keep}}");
}}
""", "borrowed from a temporary owner"),
    # Mutating iterator iterated through a shared `&C` reference parameter.
    "mutating_iterator_through_shared_ref_param": (f"""import std.io;
struct C {{ s: String, n: usize }}
impl C {{
    fn has_next(self: &C!) bool {{ ret self.n < 1; }}
    fn next(self: &C!) Option[usize] {{ self.n = self.n + 1; self.s = String.from({LONG}); ret Some(self.n); }}
}}
fn walk(r: &C) usize {{ var t: usize = 0; for x : r {{ t = t + x; }} ret t; }}
fn main() void {{ const c = C {{ s: String.from({LONG}), n: 0 }}; const v = c.s.as_str(); io.println("{{walk(&c)}} {{v}}"); }}
""", "takes an exclusive receiver", "S07"),
    # Mutating iterator iterated through `&c` on a `const` (or shared `&c`).
    "mutating_iterator_through_const_shared_ref": (f"""import std.io;
struct C {{ s: String, n: usize }}
impl C {{
    fn has_next(self: &C!) bool {{ ret self.n < 1; }}
    fn next(self: &C!) Option[usize] {{ self.n = self.n + 1; self.s = String.from({LONG}); ret Some(self.n); }}
}}
fn main() void {{ const c = C {{ s: String.from({LONG}), n: 0 }}; const v = c.s.as_str(); for x : &c {{ io.println("{{x}}"); }} io.println("{{v}}"); }}
""", "takes an exclusive receiver", "S07"),
    # Consuming `self` receiver on `next` cannot be called repeatedly by `for`.
    "iterator_consuming_next_receiver": (f"""import std.io;
struct Bad {{ s: String }}
impl Bad {{
    fn has_next(self: &Bad) bool {{ ret true; }}
    fn next(self: Bad) Option[usize] {{ ret Some(self.s.len()); }}
}}
fn main() void {{ const b = Bad {{ s: String.from({LONG}) }}; for x : b {{ io.println("{{x}}"); break; }} }}
""", "takes `self` by value", "S07"),
    # Saving borrowed items across iterations of `&c!` (Array.push and str, plus continue).
    "iterator_mutref_saves_borrowed_item_across_iterations": (f"""import std.io;
struct C {{ s: String, n: usize }}
impl C {{
    fn has_next(self: &C!) bool {{ ret self.n < 2; }}
    fn next(self: &C!) Option[str] {{ self.n = self.n + 1; self.s = String.from({LONG}); ret Some(self.s.as_str()); }}
}}
fn main() void {{
    var c = C {{ s: String.from({LONG}), n: 0 }};
    var keep: Array[str] = Array.new();
    for x : &c! {{ keep.push(x); }}
    io.println("{{keep[0]}}");
}}
""", "item of the iteration"),
    "iterator_mutref_saves_str_on_continue": (f"""import std.io;
struct C {{ s: String, n: usize }}
impl C {{
    fn has_next(self: &C!) bool {{ ret self.n < 2; }}
    fn next(self: &C!) Option[str] {{ self.n = self.n + 1; self.s = String.from({LONG}); ret Some(self.s.as_str()); }}
}}
fn main() void {{
    var c = C {{ s: String.from({LONG}), n: 0 }};
    var keep: str = "x";
    for x : &c! {{ if (keep.len() == 1) {{ keep = x; continue; }} break; }}
    io.println("{{keep}}");
}}
""", "item of the iteration"),
    "iterator_param_mutref_preloop_view": (f"""import std.io;
struct C {{ s: String, n: usize }}
impl C {{
    fn has_next(self: &C!) bool {{ ret self.n < 2; }}
    fn next(self: &C!) Option[str] {{ self.n = self.n + 1; self.s = String.from({LONG}); ret Some(self.s.as_str()); }}
}}
fn walk(r: &C!) void {{ const v = r.s.as_str(); for x : r {{ io.println("{{x}}"); break; }} io.println("{{v}}"); }}
fn main() void {{ var c = C {{ s: String.from({LONG}), n: 0 }}; walk(&c!); }}
""", "as an exclusive reference while it is borrowed"),
    "iterator_call_mutref_saves_borrowed_item": (f"""import std.io;
struct C {{ s: String, n: usize }}
impl C {{
    fn has_next(self: &C!) bool {{ ret self.n < 2; }}
    fn next(self: &C!) Option[str] {{ self.n = self.n + 1; self.s = String.from({LONG}); ret Some(self.s.as_str()); }}
}}
struct H {{ it: C }}
fn get(h: &H!) &C! {{ ret &h.it!; }}
fn main() void {{
    var h = H {{ it: C {{ s: String.from({LONG}), n: 0 }} }};
    var keep: Array[str] = Array.new();
    for x : get(&h!) {{ keep.push(x); }}
    io.println("{{keep[0]}}");
}}
""", "item of the iteration"),
    "iterator_if_expr_mutref_saves_borrowed_item": (f"""import std.io;
struct C {{ s: String, n: usize }}
impl C {{
    fn has_next(self: &C!) bool {{ ret self.n < 2; }}
    fn next(self: &C!) Option[str] {{ self.n = self.n + 1; self.s = String.from({LONG}); ret Some(self.s.as_str()); }}
}}
fn pick(cond: bool) void {{
    var c1 = C {{ s: String.from({LONG}), n: 0 }};
    var c2 = C {{ s: String.from({LONG}), n: 0 }};
    var keep: str = "";
    var first = true;
    for x : if cond {{ &c1! }} else {{ &c2! }} {{ if first {{ keep = x; first = false; }} }}
    io.println("{{keep}}");
}}
fn main() void {{ pick(true); }}
""", "item of the iteration"),
    "iterator_mutref_holding_mutref_string_saves_item": (f"""import std.io;
struct MutIter {{ s: &String!, n: usize }}
impl MutIter {{
    fn has_next(self: &MutIter!) bool {{ ret self.n < 2; }}
    fn next(self: &MutIter!) Option[str] {{ self.n = self.n + 1; *self.s = String.from({LONG}); ret Some(self.s.as_str()); }}
}}
fn main() void {{
    var s = String.from({LONG});
    var it = MutIter {{ s: &s!, n: 0 }};
    var keep: str = "";
    var first = true;
    for x : &it! {{ if first {{ keep = x; first = false; }} }}
    io.println("{{keep}}");
}}
""", "while a string view or reference borrows `s`"),
    "iterator_method_through_mutref_var_saves_item": (f"""import std.io;
struct C {{ s: String, n: usize }}
impl C {{
    fn has_next(self: &C!) bool {{ ret self.n < 2; }}
    fn next(self: &C!) Option[str] {{ self.n = self.n + 1; self.s = String.from({LONG}); ret Some(self.s.as_str()); }}
}}
struct H {{ it: C }}
impl H {{ fn iter(self: &H!) &C! {{ ret &self.it!; }} }}
fn main() void {{
    var h = H {{ it: C {{ s: String.from({LONG}), n: 0 }} }};
    var r = &h!;
    var keep: str = "";
    var first = true;
    for x : r.iter() {{ if first {{ keep = x; first = false; }} }}
    io.println("{{keep}}");
}}
""", "item of the iteration"),
    # Review of C20cs: a view item of a text-owning iterator advanced
    # through a reference lives one iteration, whatever the iterable's form
    # (`match`, a call on a reference variable, after `break`).
    "iterator_match_iterable_saves_item": ("""import std.io;
struct C { s: String, n: usize }
impl C {
    fn has_next(self: &C!) bool { ret self.n < 3; }
    fn next(self: &C!) Option[str] { self.n = self.n + 1; self.s = String.from("replacement-heap-text-over-32-bytes"); ret Some(self.s.as_str()); }
}
fn main() void { var c1 = C { s: String.from("initial-heap-text-over-32-bytes!!"), n: 0 }; var c2 = C { s: String.from("initial-heap-text-over-32-bytes!!"), n: 0 }; var k = 0; var keep: str = ""; var first = true; for x : match k { 0: &c1!, _: &c2! } { if first { keep = x; first = false; } } io.println("{keep}"); }
""", "would outlive its owner `<item of the iteration 0>`"),
    "iterator_call_on_reference_variable_saves_item": ("""import std.io;
struct C { s: String, n: usize }
impl C {
    fn has_next(self: &C!) bool { ret self.n < 3; }
    fn next(self: &C!) Option[str] { self.n = self.n + 1; self.s = String.from("replacement-heap-text-over-32-bytes"); ret Some(self.s.as_str()); }
}
fn get(h: &C!) &C! { ret h; }
fn main() void { var c = C { s: String.from("initial-heap-text-over-32-bytes!!"), n: 0 }; var first = true; var keep: str = ""; var r = &c!; for x : get(r) { if first { keep = x; first = false; } } io.println("{keep}"); }
""", "would outlive its owner `<item of the iteration 0>`"),
    "iterator_item_saved_on_break_then_reassigned": ("""import std.io;
struct C { s: String, n: usize }
impl C {
    fn has_next(self: &C!) bool { ret self.n < 3; }
    fn next(self: &C!) Option[str] { self.n = self.n + 1; self.s = String.from("replacement-heap-text-over-32-bytes"); ret Some(self.s.as_str()); }
}
fn main() void { var c = C { s: String.from("initial-heap-text-over-32-bytes!!"), n: 0 }; var keep: str = ""; for x : if true { &c! } else { &c! } { keep = x; break; } c.n = 0; c.s = String.from("again-another-heap-text-over-32-b"); io.println("{keep}"); }
""", "would outlive its owner `<item of the iteration 0>`"),
    # Review of C20cs: an exclusive reference nested in an iterator's field
    # lets `next` reallocate the text its items view.
    "iterator_nested_exclusive_reference_field": ("""import std.io;
struct Inner { r: &String! }
struct W { inner: Inner, at: usize }
impl W {
    fn has_next(self: &W!) bool { ret self.at < 3; }
    fn next(self: &W!) Option[str] { self.at = self.at + 1; self.inner.r.push_str("-appended-text-that-forces-realloc-of-buffer"); ret Some(self.inner.r.as_str()); }
}
fn main() void { var s = String.from("initial-heap-text-over-32-bytes!!"); var w = W { inner: Inner { r: &s! }, at: 0 }; var keep: str = ""; var first = true; for x : &w! { if first { keep = x; first = false; } } io.println("{keep}"); }
""", "item of the iteration"),
    # Plan C20co: through a trusted `get_ref` the stores and the result's
    # borrow stay visible.
    "get_ref_store_through_second_parameter": (f"""import std.io;
fn f(a: &Array[str]!, b: &Array[str]!, s: str) void {{ b.push(s); const v = b.get_ref(0); a.push(*v); }}
fn main() void {{
    var a: Array[str] = Array.new();
    var b: Array[str] = Array.new();
    if true {{ const s = String.from({LONG}); f(&a!, &b!, s.as_str()); }}
    io.println("{{a[0]}}");
}}
""", "refers to an unavailable owner `s`"),
    "get_ref_result_through_callee_keeps_array_borrowed": (f"""import std.io;
fn pick(a: &Array[String]) &String {{ ret a.get_ref(0); }}
fn main() void {{
    var a: Array[String] = Array.new(); a.push(String.from({LONG}));
    const r = pick(&a);
    a.set(0, String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"));
    io.println("{{r}}");
}}
""", "cannot mutate `a` while it is shared-borrowed"),
    # Review of C20co: an element moved out by `remove` into another
    # parameter keeps what the array viewed.
    "remove_result_stored_into_other_parameter": (f"""import std.io;
fn mv(a: &Array[str]!, b: &Array[str]!) void {{ a.push(b.remove(0)); }}
fn main() void {{
    var a: Array[str] = Array.new();
    if true {{ const s = String.from({LONG}); var b: Array[str] = Array.new(); b.push(s.as_str()); mv(&a!, &b!); }}
    io.println("{{a[0]}}");
}}
""", "refers to an unavailable owner"),
    "remove_result_set_into_other_parameter": (f"""import std.io;
fn mv(a: &Array[str]!, b: &Array[str]!) void {{ a.set(0, b.remove(0)); }}
fn main() void {{
    var a: Array[str] = Array.new(); a.push("x");
    if true {{ const s = String.from({LONG}); var b: Array[str] = Array.new(); b.push(s.as_str()); mv(&a!, &b!); }}
    io.println("{{a[0]}}");
}}
""", "refers to an unavailable owner"),
    # Plan C20ct (pre-existing): a consumed receiver's references reach
    # the result (`f(&h).unwrap()`).
    "unwrap_of_call_result_keeps_reference_borrow": ("""import std.io;
struct H { s: String }
fn f(h: &H) Option[&String] { ret Some(&h.s); }
fn main() void { var h = H { s: String.from("abcdefghijklmnopqrstuvwxyz0123456789") }; const r = f(&h).unwrap(); h.s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); io.println("{r}"); }
""", "cannot mutate `h` while it is shared-borrowed"),
    "nested_unwrap_chain_keeps_reference_borrow": ("""import std.io;
fn f(h: &String) Option[&String] { ret Option.Some(h); }
struct X { n: i32 }
impl X { fn m(self: &X, h: &String) Option[&String] { ret Option.Some(h); } }
fn main() void {
    var h = String.from("abcdefghijklmnopqrstuvwxyz0123");
    const r = Option.Some(f(&h)).unwrap().unwrap();
    const x = X { n: 1 };
    const q = x.m(&h).unwrap();
    h.push_str("0123456789012345678901234567890123456789012345678901234567890123456789");
    io.println("{r} {q}");
}
""", "cannot mutate `h` while it is shared-borrowed"),
    # Plan C20bv: a `ref` binding of `match &param.field` may be returned;
    # another arm returning a local's reference is still rejected.
    "match_ref_binding_return_local_arm": ("""import std.io;
struct B { o: Option[String] }
fn pick(b: &B) &String { const local = String.from("local text that lives on the heap!!"); ret match &b.o { Some(ref v): v, None: &local }; }
fn main() void { const b = B { o: None }; io.println("{pick(&b)}"); }
""", "a returned reference must be a reference parameter"),
    "match_ref_binding_of_by_value_parameter": ("""import std.io;
struct B { o: Option[String] }
fn pick(b: B, d: &String) &String { ret match &b.o { Some(ref v): v, None: d }; }
fn main() void { const d = String.from("d"); const r = pick(B { o: Some(String.from("abcdefghijklmnopqrstuvwxyz0123")) }, &d); io.println("{r}"); }
""", "it does not outlive this function"),
    "match_ref_binding_return_keeps_argument_borrowed": ("""import std.io;
struct B { o: Option[String] }
fn pick(b: &B, d: &String) &String { ret match &b.o { Some(ref v): v, None: d }; }
fn main() void { var b = B { o: Some(String.from("abcdefghijklmnopqrstuvwxyz0123")) }; const d = String.from("d"); const r = pick(&b, &d); b.o = None; io.println("{r}"); }
""", "cannot mutate `b` while it is shared-borrowed"),
    # Plan C20cc/C20cd: path-keyed field attribution; these stay unsafe.
    "nested_field_copy_keeps_view": ("""import std.io;
struct I { s: str }
struct O { i: I, n: i32 }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var o = O { i: I { s: "" }, n: 1 }; o.i.s = t.as_str(); const x = o.i; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{x.s}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "whole_field_overwrite_partial_release": ("""import std.io;
struct I { s: str, u: str }
struct O { i: I, n: i32 }
fn mki(s: str) I { ret I { s: s, u: s }; }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var o = O { i: I { s: "", u: "" }, n: 1 }; o.i = mki(t.as_str()); o.i.s = "static"; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.i.u}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "branch_join_drops_field_attribution": ("""import std.io;
struct O { a: str, b: str }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var o = O { a: t.as_str(), b: "" }; const c = t.len() > 3; if c { o.b = t.as_str(); } o.a = "static"; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.b}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "method_store_drops_field_attribution": ("""import std.io;
struct O { a: str, b: str }
impl O { fn set_b(self: &O!, v: str) void { self.b = v; } }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var o = O { a: t.as_str(), b: "" }; o.set_b(t.as_str()); o.a = "static"; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.b}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "break_join_drops_field_attribution": ("""import std.io;
struct O { a: str, b: str }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var o = O { a: t.as_str(), b: "" }; for i : 0..2 { if i == 1 { o.b = t.as_str(); break; } } o.a = "static"; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.b}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "nested_field_value_copy_keeps_view": ("""import std.io;
struct I { s: str }
struct O { i: I, n: i32 }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var o = O { i: I { s: "" }, n: 1 }; o.i = I { s: t.as_str() }; const x = o.i.s; o.i.s = "static"; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{x}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    # Review of C20cc/cd: `&h!` may move views between fields.
    "method_rearranges_nested_fields": ("""import std.io;
struct I { a: str, b: str }
impl I { fn mv(self: &I!) void { self.b = self.a; self.a = ""; } }
struct H { i: I, g: str }
fn main() void {
    var s = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { i: I { a: s.as_str(), b: "" }, g: "" };
    h.i.mv();
    h.i.a = "static";
    s.push_str("..............................................................................................");
    io.println("{}", h.i.b);
}
""", "cannot mutate `s` while it is shared-borrowed"),
    "call_rotates_fields_then_field_copy": ("""import std.io;
struct H { f: str, g: str }
fn rot(h: &H!) void { h.f = h.g; }
fn main() void {
    var s = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var t = String.from("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789");
    var h = H { f: s.as_str(), g: t.as_str() };
    rot(&h!);
    const o = h.f;
    t.push_str("..............................................................................................");
    io.println("{}", o);
}
""", "cannot mutate `t` while it is shared-borrowed"),
    "call_moves_view_then_field_overwrite": ("""import std.io;
struct H { f: str, g: str }
fn mv(h: &H!) void { h.g = h.f; h.f = ""; }
fn main() void {
    var s = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { f: s.as_str(), g: "" };
    mv(&h!);
    h.f = "static";
    s.push_str("..............................................................................................");
    io.println("{}", h.g);
}
""", "cannot mutate `s` while it is shared-borrowed"),
    "method_moves_view_then_field_overwrite": ("""import std.io;
struct H { f: str, g: str }
impl H { fn mv(self: &H!) void { self.g = self.f; self.f = ""; } }
fn main() void {
    var s = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { f: s.as_str(), g: "" };
    h.mv();
    h.f = "static";
    s.push_str("..............................................................................................");
    io.println("{}", h.g);
}
""", "cannot mutate `s` while it is shared-borrowed"),
    # Second review of C20cc/cd: loops move views between fields.
    "loop_rotates_fields_then_field_copy": ("""import std.io;
struct H { e: str, f: str, g: str }
fn main() void {
    var s = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { e: s.as_str(), f: "", g: "" };
    for i : 0..2 {
        h.g = h.f;
        h.f = h.e;
        h.e = "static";
    }
    const o = h.g;
    s.push_str("..............................................................................................");
    io.println("{}", o);
}
""", "cannot mutate `s` while it is shared-borrowed"),
    "loop_rotates_fields_then_field_overwrite": ("""import std.io;
struct H { e: str, f: str, g: str }
fn main() void {
    var s = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { e: s.as_str(), f: "", g: "" };
    for i : 0..2 {
        h.g = h.f;
        h.f = h.e;
        h.e = "static";
    }
    h.e = "x";
    h.f = "y";
    s.push_str("..............................................................................................");
    io.println("{}", h.g);
}
""", "cannot mutate `s` while it is shared-borrowed"),
    "for_each_rotates_fields_then_field_copy": ("""import std.io;
struct H { e: str, f: str, g: str }
fn main() void {
    var s = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { e: s.as_str(), f: "", g: "" };
    const xs = [1, 2];
    for x : xs {
        h.g = h.f;
        h.f = h.e;
        h.e = "static";
    }
    const o = h.g;
    s.push_str("..............................................................................................");
    io.println("{}", o);
}
""", "cannot mutate `s` while it is shared-borrowed"),
    # Third review of C20cc/cd: branch joins kept a stale attribution (pre-existing, C20cw).
    "if_moves_view_between_fields_then_overwrite": ("""import std.io;
struct H { f: str, g: str }
fn id(x: str) str { ret x; }

fn main() void {
    var s = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { f: s.as_str(), g: "" };
    const c = s.len() > 3;
    if c { h.g = h.f; }
    h.f = "static";
    s.push_str("..............................................................................................");
    io.println("{}", h.g);
}
""", "cannot mutate `s` while it is shared-borrowed"),
    "match_moves_view_between_fields_then_overwrite": ("""import std.io;
struct H { f: str, g: str }
fn mvg(h: &H!) void { h.g = h.f; }
fn main() void {
    var s = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { f: s.as_str(), g: "" };
    const c = s.len();
    match c {
        1: h.f = "x",
        _: h.g = h.f,
    };
    h.f = "static";
    s.push_str("..............................................................................................");
    io.println("{}", h.g);
}
""", "cannot mutate `s` while it is shared-borrowed"),
    # Plan C20m: constant-index element attribution of fixed arrays.
    "element_overwrite_keeps_other_element_view": ("""import std.io;
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var a: [str; 2] = ["x", "y"]; a[1] = t.as_str(); a[0] = "s"; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{a[1]}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "dynamic_index_store_keeps_views": ("""import std.io;
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var a: [str; 2] = ["x", "y"]; a[0] = t.as_str(); const i: usize = 1; a[i] = "s"; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{a[0]}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "dynamic_index_copy_keeps_view": ("""import std.io;
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var a: [str; 2] = ["x", "y"]; a[0] = t.as_str(); const i: usize = 0; const o = a[i]; a[0] = "s"; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "array_copy_keeps_element_view": ("""import std.io;
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var a: [str; 2] = ["x", "y"]; a[0] = t.as_str(); const b = a; a[0] = "s"; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{b[0]}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    # Plan C20cv: a `str` field read does not borrow its holder.
    "loop_field_copy_of_rotated_view": ("""import std.io;
struct H { f: str, g: str }
fn main() void { var s = String.from("abcdefghijklmnopqrstuvwxyz0123"); var h = H { f: "", g: "" }; for i : 0..3 { const o = h.g; s.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o}"); h.g = h.f; h.f = s.as_str(); } }
""", "cannot mutate `s` while it is shared-borrowed"),
    "self_view_store_still_rejected": ("""import std.io;
struct H { o: String, f: str }
fn main() void { var h = H { o: String.from("abcdefghijklmnopqrstuvwxyz0123"), f: "" }; h.f = h.o.as_str(); }
""", "inside `h` itself"),
    # Plan C20cz (pre-existing): a holder of `&T!` moved into a callee.
    "holder_moved_into_call_writes_under_view": ("""import std.io;
struct H { r: &String! }
fn grow(h: H) void { h.r.push_str("..............................................................................................."); }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789"); var h = H { r: &t! }; const v = h.r.as_str(); grow(h); io.println("{v}"); }
""", "which `h` may write through"),
    "holder_consumed_receiver_writes_under_view": ("""import std.io;
struct H { r: &String! }
impl H { fn grow(self: H) void { self.r.push_str("..............................................................................................."); } }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789"); var h = H { r: &t! }; const v = h.r.as_str(); h.grow(); io.println("{v}"); }
""", "which `h` may write through"),
    "holder_moved_with_own_view_field": ("""import std.io;
struct H { r: &String!, f: str }
fn grow(h: H) void { h.r.push_str("..............................................................................................."); }
fn main() void {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { r: &t!, f: "" };
    h.f = h.r.as_str();
    grow(h);
    ret 0;
}
""", "which `h` may write through"),
    "holder_moved_inside_struct_literal_argument": ("""import std.io;
struct H { r: &String! }
struct W { h: H }
fn id(h: H) H { ret h; }
fn grow(w: W) void { w.h.r.push_str("..............................................................................................."); }
fn growh(h: H) void { h.r.push_str("..............................................................................................."); }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789"); var h = H { r: &t! }; const v = h.r.as_str(); grow(W { h: h }); io.println("{v}"); }
""", "which `h` may write through"),
    # Plan C20cc: a `str` field read through a reference to a storage-free value.
    "ref_field_read_keeps_held_view": ("""import std.io;
struct S { s: str }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var a: Array[S] = Array.new(); a.push(S { s: t.as_str() }); const v = a.get_ref(0).s; a.push(S { s: "more" }); t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{v}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "ref_variable_field_read_keeps_held_view": ("""import std.io;
struct S { s: str }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); const h = S { s: t.as_str() }; const r = &h; const v = r.s; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{v}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "get_ref_field_read_after_set_keeps_view": ("""import std.io;
struct S { s: str }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var a: Array[S] = Array.new(); a.push(S { s: t.as_str() }); const v = a.get_ref(0).s; a.set(0, S { s: "x" }); t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{v}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "get_ref_field_read_outlives_container": ("""import std.io;
struct S { s: str }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var v: str = ""; if true { var a: Array[S] = Array.new(); a.push(S { s: t.as_str() }); v = a.get_ref(0).s; } t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{v}"); }
""", "cannot mutate `t` while it is shared-borrowed"),
    "get_ref_field_read_outlives_owner": ("""import std.io;
struct S { s: str }
fn main() void { var v: str = ""; if true { const t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var a: Array[S] = Array.new(); a.push(S { s: t.as_str() }); v = a.get_ref(0).s; } io.println("{v}"); }
""", "would outlive its owner `t`"),
    # Review of C20cz (plan C20da): a holder moved out of a field, a consuming
    # receiver through a field, and `&h` of a holder written through.
    "holder_field_moved_into_call": ("""import std.io;
struct H { r: &String! }
fn grow(h: H) void { h.r.push_str("..............................................................................................."); }
struct W { h: H }
fn main() void {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var t2 = String.from("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789");
    var w = W { h: H { r: &t! } };
    const v = w.h.r.as_str();
    grow(w.h);
    io.println("{v}");
}
""", "may write through"),
    "holder_field_reassigned_moved_into_call": ("""import std.io;
struct H { r: &String! }
impl H { fn grow_self(self: H) void { self.r.push_str("..............................................................................................."); } }
fn grow(h: H) void { h.r.push_str("..............................................................................................."); }
struct W { h: H }
fn main() void {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var t2 = String.from("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789");
    var h = H { r: &t! };
    var w = W { h: H { r: &t2! } };
    const v = h.r.as_str();
    w.h = h;
    grow(w.h);
    io.println("{v}");
}
""", "may write through"),
    "holder_field_consuming_receiver": ("""import std.io;
struct H { r: &String! }
impl H { fn grow_self(self: H) void { self.r.push_str("..............................................................................................."); } }
fn grow(h: H) void { h.r.push_str("..............................................................................................."); }
struct W { h: H }
fn main() void {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var t2 = String.from("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789");
    var w = W { h: H { r: &t! } };
    const v = w.h.r.as_str();
    w.h.grow_self();
    io.println("{v}");
}
""", "may write through"),
    "holder_shared_reference_written_through": ("""import std.io;
struct H { r: &String! }
fn growsr(h: &H) void { h.r.push_str("..............................................................................................."); }
fn main() void {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { r: &t! };
    const v = h.r.as_str();
    growsr(&h);
    io.println("{v}");
}
""", "not a shared reference", "S07"),
    # Plan C20dd: a holder moved out of a fixed-array element.
    "holder_array_element_moved_into_call": ("""import std.io;
struct H { r: &String! }
struct W { h: H }
struct WA { a: [H; 1] }
fn grow(h: H) void { h.r.push_str("..............................................................................................."); }
fn growr(r: &String!) void { r.push_str("..............................................................................................."); }
fn growa(a: [H; 1]) void { a[0].r.push_str("..............................................................................................."); }
fn growwa(w: WA) void { w.a[0].r.push_str("..............................................................................................."); }
fn mk(r: &String!) H { ret H { r: r }; }

fn main() void {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789"); var t2 = String.from("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789");
    var w = [mk(&t!)]; const v = w[0].r.as_str(); grow(w[0]); io.println("{v}");
}
""", "may write through"),
    "holder_array_literal_element_moved_into_call": ("""import std.io;
struct H { r: &String! }
struct W { h: H }
fn grow(h: H) void { h.r.push_str("..............................................................................................."); }
fn growr(r: &String!) void { r.push_str("..............................................................................................."); }
fn growh(h: &H!) void { h.r.push_str("..............................................................................................."); }
fn mk(r: &String!) H { ret H { r: r }; }

fn main() void {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { r: &t! }; const v = h.r.as_str(); const w = [h]; grow(w[0]); io.println("{v}");
}
""", "may write through"),
    # Plan C20cd: aggregate and reference copies out of attributed fields.
    "aggregate_field_copy_keeps_its_view": ("""import std.io;
struct P { a: str, b: str }
struct Q { p: P, w: str }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var q = Q { p: P { a: t.as_str(), b: "y" }, w: "z" }; const o = q.p; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.a}"); ret 0; }
""", "cannot mutate `t` while it is shared-borrowed"),
    "reference_field_copy_keeps_referent": ("""import std.io;
struct Q { r: &String, w: str }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var q = Q { r: &t, w: "z" }; const o = q.r; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.len()}"); ret 0; }
""", "cannot mutate `t` while it is shared-borrowed"),
    "aggregate_field_copy_after_store": ("""import std.io;
struct P { a: str, b: str }
struct Q { p: P, w: str }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var q = Q { p: P { a: "x", b: "y" }, w: "z" }; q.p.a = t.as_str(); const o = q.p; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.a}"); ret 0; }
""", "cannot mutate `t` while it is shared-borrowed"),
    "aggregate_field_copy_outlives_block": ("""import std.io;
struct P { a: str, b: str }
struct Q { p: P, w: str }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var o = P { a: "", b: "" }; if true { var q = Q { p: P { a: "x", b: "y" }, w: "z" }; q.p = P { a: t.as_str(), b: "k" }; o = q.p; } t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.a}"); ret 0; }
""", "cannot mutate `t` while it is shared-borrowed"),
    "reference_field_copy_after_rebind": ("""import std.io;
struct Q { r: &String, w: str }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); const u = String.from("abcdefghijklmnopqrstuvwxyz0123"); var q = Q { r: &u, w: "z" }; q.r = &t; const o = q.r; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.len()}"); ret 0; }
""", "cannot mutate `t` while it is shared-borrowed"),
    "reference_field_copy_in_loop": ("""import std.io;
struct Q { r: &String, w: str }
fn main() i32 { const z = String.from("x"); var o: &String = &z; var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); const u = String.from("abcdefghijklmnopqrstuvwxyz0123"); var q = Q { r: &u, w: "z" }; for i : 0..2 { if i == 1 { o = q.r; } q.r = &t; } t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.len()}"); ret 0; }
""", "cannot mutate `t` while it is shared-borrowed"),
    # Plan C20de: a closure capturing a block-local `&t!` stored outside.
    "closure_capture_outlives_reference_block": ("""import std.io;
fn nop() void { }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var f: fn() void = nop; if true { const m = &t!; f = || m.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); } const v = t.as_str(); f(); io.println("{v}"); ret 0; }
""", "while it is exclusively borrowed"),
    "closure_value_assigned_outlives_reference_block": ("""import std.io;
fn nop() void { }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var f: fn() void = nop; if true { const m = &t!; const g = || m.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); f = g; } const v = t.as_str(); f(); io.println("{v}"); ret 0; }
""", "while it is exclusively borrowed"),
    # Review of C20de: capabilities reached through captured holders and
    # `fn` values read out of holders.
    "closure_capability_nest": ("""import std.io;
fn nop() void { }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var f: fn() void = nop; if true { const m = &t!; const g = || m.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); f = || g(); } const v = t.as_str(); f(); io.println("{v}"); ret 0; }

""", "while it is exclusively borrowed"),
    "closure_capability_wfield": ("""import std.io;
fn nop() void { }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var f: fn() void = nop; if true { const w = W { r: &t! }; f = || w.r.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); } const v = t.as_str(); f(); io.println("{v}"); ret 0; }
struct W { r: &String!, }
""", "while it is exclusively borrowed"),
    "closure_capability_arrcap": ("""import std.io;
fn nop() void { }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var f: fn() void = nop; if true { const a = [&t!]; f = || a[0].push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); } const v = t.as_str(); f(); io.println("{v}"); ret 0; }

""", "while it is exclusively borrowed"),
    "closure_capability_hdassign": ("""import std.io;
fn nop() void { }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var f: fn() void = nop; if true { const m = &t!; const h = Hd { f: || m.push_str("0123456789012345678901234567890123456789012345678901234567890123456789") }; f = h.f; } const v = t.as_str(); f(); io.println("{v}"); ret 0; }
struct Hd { f: fn() void, }
""", "while it is exclusively borrowed"),
    "closure_capability_arridx": ("""import std.io;
fn nop() void { }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var f: fn() void = nop; if true { const m = &t!; const a = [|| m.push_str("0123456789012345678901234567890123456789012345678901234567890123456789")]; f = a[0]; } const v = t.as_str(); f(); io.println("{v}"); ret 0; }

""", "while it is exclusively borrowed"),
    "closure_capability_optunwrap": ("""import std.io;
fn nop() void { }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var f: fn() void = nop; if true { const m = &t!; const o = Some(|| m.push_str("0123456789012345678901234567890123456789012345678901234567890123456789")); f = o.unwrap(); } const v = t.as_str(); f(); io.println("{v}"); ret 0; }

""", "while it is exclusively borrowed"),
    # C18 re-audit round 3 (plans C20df, C20dg, C20dh).
    "impl_pinned_argument_specialization": ("""import std.io.println;
fn view(p: &String) str { ret p.as_str(); }
struct P[A, B] { a: A, b: B }
impl P[A, i32] { fn mk(self: &P[A, i32], f: fn(&String) A) A { const s = String.from("a long string that is definitely more than 32 bytes long"); ret f(&s); } }
fn main() i32 { const p: P[str, i32] = P { a: "a", b: 1 }; const r = p.mk(view); println(r); ret 0; }
""", 'specialization `P.mk<str,i32>`'),
    "concrete_impl_generic_method_specialization": ("""import std.io.println;
fn view(p: &String) str { ret p.as_str(); }
struct W[T] { v: T }
impl W[i32] { fn mk[U](self: &W[i32], f: fn(&String) U) U { const s = String.from("a long string that is definitely more than 32 bytes long"); ret f(&s); } }
fn main() i32 { const w: W[i32] = W { v: 1 }; const r = w.mk(view); println(r); ret 0; }
""", 'specialization `W.mk<i32,str>`'),
    "shared_self_writes_through_exclusive_field": ("""import std.io.println;
trait T2 { fn view(self: &Self) str; fn grow(self: &Self) void; }
struct M { r: &String! }
impl T2 for M { fn view(self: &M) str { ret self.r.as_str(); } fn grow(self: &M) void { self.r.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); } }
fn f[T: T2](x: T) void { const v = x.view(); x.grow(); println(v); }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); f(M { r: &s! }); ret 0; }
""", 'not a shared reference', 'S07'),
    "shared_method_on_holder_local": ("""import std.io.println;
trait T2 { fn view(self: &Self) str; fn grow(self: &Self) void; }
struct M { r: &String! }
impl T2 for M { fn view(self: &M) str { ret self.r.as_str(); } fn grow(self: &M) void { self.r.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); } }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); const x = M { r: &s! }; const v = x.view(); x.grow(); println(v); ret 0; }
""", 'not a shared reference', 'S07'),
    "deref_shared_reference_to_exclusive": ("""import std.io.println;
fn grow(m: &String!) void { m.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
fn view(m: &String!) str { ret m.as_str(); }
fn f[T](x: T, g: fn(&T) str, h: fn(&T) void) void { const v = g(&x); h(&x); println(v); }
fn gv(m: &&String!) str { ret view(*m); }
fn gg(m: &&String!) void { grow(*m); }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); f(&s!, gv, gg); ret 0; }
""", 'expected &String!, got &String', 'S08'),
    "element_moved_before_break_array_moved": ("""import std.io;
struct Tk { id: i32 }
impl Tk { fn free(self: Tk) void { io.println("free {self.id}"); } }
fn take(t: Tk) void { io.println("took {t.id}"); }
fn main() i32 {
    var a: [Tk; 2] = [Tk { id: 1 }, Tk { id: 2 }];
    for i : 0..3 { if i == 1 { take(a[0]); break; } }
    const b = a;
    io.println("end");
    ret 0;
}
""", "partially moved value 'a'"),
    "element_moved_before_break_read": ("""import std.io;
fn take(s: String) void { io.println("took {s.len()}"); }
fn main() i32 {
    var a: [String; 2] = [String.from("a long string that is definitely more than 32 bytes long"), String.from("a long string that is definitely more than 32 bytes long")];
    var i = 0;
    for (i < 2) { i++; if i == 2 { take(a[0]); break; } }
    io.println(a[0].as_str());
    ret 0;
}
""", 'use of moved element `a[0]`'),
    # Review of C20dg: `&T!` elements behind shared references and slices.
    "shared_exclusive_element_c1": ("""import std.io.println;
fn grow(m: &String!) void { m.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
fn g(a: &[&String!; 1]) void { a[0].push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); const a: [&String!; 1] = [&s!]; const v = a[0].as_str(); g(&a); println(v); ret 0; }
""", 'not a shared reference', 'S07'),
    "shared_exclusive_element_c2": ("""import std.io.println;
fn grow(m: &String!) void { m.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
fn g(a: &[&String!; 1]) void { grow(a[0]); }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); const a: [&String!; 1] = [&s!]; const v = a[0].as_str(); g(&a); println(v); ret 0; }
""", 'expected &String!, got &String', 'S08'),
    "shared_exclusive_element_d1": ("""import std.io.println;
fn grow(m: &String!) void { m.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
struct H { a: [&String!; 1] }
fn g(hp: &H) void { grow(hp.a[0]); }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); const h = H { a: [&s!] }; const v = h.a[0].as_str(); g(&h); println(v); ret 0; }
""", 'expected &String!, got &String', 'S08'),
    "shared_exclusive_element_g4": ("""import std.io.println;
struct H { r: &String! }
impl H { fn grow2(self: &H!) void { self.r.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); } }
fn g(a: &[&H!; 1]) void { a[0].grow2(); }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); var h = H { r: &s! }; const a: [&H!; 1] = [&h!]; const v = a[0].r.as_str(); g(&a); println(v); ret 0; }
""", 'not a shared reference', 'S07'),
    "shared_exclusive_element_g5": ("""import std.io.println;
fn grow(m: &String!) void { m.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
fn g(a: &[[&String!; 1]; 1]) void { grow(a[0][0]); }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); const a: [[&String!; 1]; 1] = [[&s!]]; const v = a[0][0].as_str(); g(&a); println(v); ret 0; }
""", 'expected &String!, got &String', 'S08'),
    "shared_exclusive_element_c3": ("""import std.io.println;
fn grow(m: &String!) void { m.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
fn g(a: &[&String!; 1]) void { for x : a { grow(x); } }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); const a: [&String!; 1] = [&s!]; const v = a[0].as_str(); g(&a); println(v); ret 0; }
""", 'expected &String!, got &String', 'S08'),
    "shared_exclusive_element_e8": ("""import std.io.println;
fn grow(m: &String!) void { m.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
struct H { a: [&String!; 1] }
fn g(hp: &H) void { for x : &hp.a { grow(x); } }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); const h = H { a: [&s!] }; const v = h.a[0].as_str(); g(&h); println(v); ret 0; }
""", 'expected &String!, got &String', 'S08'),
    "shared_exclusive_element_d6": ("""import std.io.println;
fn grow(m: &String!) void { m.push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
fn g(a: &[&String!; 1]) void { const i: usize = 0; grow(a[i]); }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); var a: [&String!; 1] = [&s!]; const ar = &a; const v = ar[0].as_str(); g(ar); println(v); ret 0; }
""", 'expected &String!, got &String', 'S08'),
    "shared_exclusive_element_e10": ("""import std.io.println;
struct H { r: &String! }
trait Gr { fn grow(self: &Self) void; }
impl Gr for [&String!; 1] { fn grow(self: &[&String!; 1]) void { self[0].push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); } }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); const a: [&String!; 1] = [&s!]; const v = a[0].as_str(); a.grow(); println(v); ret 0; }
""", 'not a shared reference', 'S07'),
    "shared_exclusive_element_h1": ("""import std.io.println;
trait Gr { fn grow(self: &Self) void; }
struct H { a: [&String!; 1] }
impl Gr for H { fn grow(self: &H) void { self.a[0].push_str("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); } }
fn main() i32 { var s = String.from("a long string that is definitely more than 32 bytes long"); const h = H { a: [&s!] }; const v = h.a[0].as_str(); const d: dyn Gr = h; d.grow(); println(v); ret 0; }
""", 'not a shared reference', 'S07'),
    "generic_untyped_index_local": (f"""import std.io;
struct Own {{ s: String, }}
impl Index[usize, str] for Own {{ fn index(self: &Own, i: usize) str {{ ret self.s.as_str(); }} }}
fn look[O, C: Index[usize, O]](c: C) O {{ const v = c[0]; ret v; }}
fn main() i32 {{ const r = look[str, Own](Own {{ s: String.from({LONG}) }}); io.println("{{r}}"); ret 0; }}
""", "specialization `look<str,Own>`"),
    "generic_argument_named_like_parameter": (f"""import std.io;
struct B {{ s: str, }}
fn apply[A, B](g: fn(&String) A, x: B) A {{ const s = String.from({LONG}); ret g(&s); }}
fn main() void {{ const v = apply[B, i32](|p| B {{ s: p.as_str() }}, 5); const t = v.s; io.println("{{t}}"); }}
""", "specialization `apply<B,i32>`"),
    "generic_trait_result_borrows_local": (f"""import std.io;
trait G[U] {{ fn get(self: &Self, p: &String) U; }}
struct K {{ k: i32 }}
impl G[str] for K {{ fn get(self: &K, p: &String) str {{ ret p.as_str(); }} }}
fn mk[U, T: G[U]](t: &T) U {{ const s = String.from({LONG}); ret t.get(&s); }}
fn main() i32 {{ const k = K {{ k: 1 }}; const r = mk[str, K](&k); io.println("{{r}}"); ret 0; }}
""", "it borrows `s`"),
})
VALID.update({
    # An element removed from a `T` container field is what it held, not a
    # loan of the container (`self.keys.remove(i)` in a hash map).
    "generic_container_element_is_held": (f"""import std.io;
struct M[K] {{ keys: Array[K], n: i32 }}
impl M[K] {{ fn rotate(self: &M[K]!) void {{ const k: K = self.keys.remove(0); self.n = 2; self.keys.push(k); }} }}
fn main() i32 {{ var ks: Array[str] = Array.new(); var m = M {{ keys: ks, n: 0 }}; m.keys.push("a"); m.keys.push("b"); m.rotate(); io.println("{{m.keys.get(0)}}"); ret 0; }}
""", "b\n"),
    # A specialization whose type arguments hold no views is not rechecked
    # (plan C20bz), and `HashMap[str, V].remove` keeps no loan of the map.
    "generic_owned_result_of_local_borrow": (f"""import std.io;
import std.collections.hash_map.HashMap;
fn ln(p: &String) usize {{ ret p.len(); }}
fn with_temp[R](f: fn(&String) R) R {{ const s = String.from({LONG}); ret f(&s); }}
fn main() i32 {{
    var m: HashMap[str, i32] = HashMap.new();
    m.insert("a", 1); m.insert("b", 2); m.insert("c", 3);
    const x = m.remove("a");
    io.println("{{with_temp(ln)}} {{m.len()}}");
    ret 0;
}}
""", "56 2\n"),
    # Writing through `self` cannot reach the referent of a shared
    # reference parameter it stored (`HashMap[K, &V].insert`).
    "stored_shared_reference_parameter": (f"""import std.io;
struct M {{ values: Array[&i32], n: i32 }}
impl M {{
    fn place(self: &M!) void {{ self.n = self.n + 1; }}
    fn ins(self: &M!, value: &i32) void {{ self.values.push(value); self.place(); }}
}}
fn main() i32 {{ const x: i32 = 5; var vs: Array[&i32] = Array.new(); var m = M {{ values: vs, n: 0 }}; m.ins(&x); io.println("{{m.n}} {{*m.values.get(0)}}"); ret 0; }}
""", "1 5\n"),
    # A trait-bound call in a specialization uses the concrete
    # implementation's summary: `pick` returns an argument, not `p`.
    # Plan C20cf: an element of a by-value parameter's field, and a `str`
    # result through `&v` of a by-value `v: str`, borrow only what the
    # parameter holds.
    "by_value_field_element_and_str_reference": (f"""import std.io;
struct G {{ a: Array[str] }}
fn first(g: G) str {{ ret g.a[0]; }}
fn id(s: &str) str {{ ret *s; }}
fn direct(v: str) str {{ ret id(&v); }}
fn call(f: fn(&str) str, v: str) str {{ ret f(&v); }}
fn main() void {{
    var a: Array[str] = Array.new();
    a.push("hi");
    const x = first(G {{ a: a }});
    const y = direct("hey");
    const z = call(id, "yo");
    io.println("{{x}} {{y}} {{z}}");
}}
""", "hi hey yo\n"),
    "fn_value_reference_parameters_reborrow": ("""import std.io;
fn grow(s: &String!) usize { s.push_str("x"); ret s.len(); }
fn twice(f: fn(&String!) usize, s: &String!) usize { const a = f(s); const b = f(s); ret a + b; }
fn peek(a: &String) usize { ret a.len(); }
fn look(f: fn(&String) usize, s: &String!) usize { const n = f(s); s.push_str("z"); ret n + f(s); }
fn main() void {
    var s = String.from("ab");
    const n = twice(grow, &s!);
    const m = look(peek, &s!);
    io.println("{n} {m} {s}");
}
""", "7 9 abxxz\n"),
    # Plan C20cc: `W[W[str]]` holds views, it owns nothing; reading
    # `w.v.v` does not borrow `w`.
    "nested_generic_view_read": ("""import std.io;
struct W[T] { v: T }
fn main() void {
    const s = String.from("heap");
    var w: W[W[str]] = W { v: W { v: s.as_str() } };
    const v = w.v.v;
    w = W { v: W { v: "x" } };
    io.println("{v} {w.v.v}");
}
""", "heap x\n"),
    # Plan C20bk: a `str` result through `&x` where `x` owns no text
    # borrows only what `x` views.
    "str_result_through_view_referent": ("""import std.io;
struct P { name: str, alias: str }
fn nm(p: &P) str { ret p.name; }
fn first(a: &Array[str]) str { ret a[0]; }
fn main() void {
    var arr: Array[str] = Array.new();
    arr.push("one");
    const v = first(&arr);
    arr.push("two");
    var p = P { name: "x", alias: "a" };
    const w = nm(&p);
    p = P { name: "y", alias: "b" };
    io.println("{v} {arr.len()} {w} {p.name}");
}
""", "one 2 x y\n"),
    # Plan C20br: `b.len()` (pure intrinsics) and C20bq: a local closure
    # call keep a callee's summaries complete.
    "complete_effects_through_len_and_local_closure": ("""import std.io;
fn sizes(a: &Array[str]!, b: &String) usize { ret a.len() + b.len(); }
fn bump(a: &Array[i32]!) usize { const g: fn(i32) i32 = |x| x + 1; ret a.len() + g(0) as usize; }
fn main() void {
    var arr: Array[str] = Array.new();
    arr.push("k");
    if true { const s = String.from("inner"); const n = sizes(&arr!, &s); io.println("{n}"); }
    arr.push("z");
    var nums: Array[i32] = Array.new();
    nums.push(5);
    const m = bump(&nums!) + nums.len();
    io.println("{arr.len()} {m}");
}
""", "6\n2 3\n"),
    # Plan C20ck: a callee that pushes onto an `Array` keeps complete
    # effects; its exclusive argument is free after the call.
    "callee_push_keeps_effects_complete": ("""import std.io;
fn bump(a: &Array[i32]!) usize { a.push(1); ret a.len(); }
fn main() void { var nums: Array[i32] = Array.new(); const m = bump(&nums!) + nums.len(); io.println("{m}"); }
""", "2\n"),
    # Plan C20cn: `a.push(b[0])` stores what `b` views, not `b`.
    "element_view_of_second_parameter_is_not_its_borrow": ("""import std.io;
fn f(a: &Array[str]!, b: &Array[str]!, s: str) void { b.push(s); a.push(b[0]); }
fn main() void {
    const s = String.from("abcdefghijklmnopqrstuvwxyz0123");
    var a: Array[str] = Array.new();
    var b: Array[str] = Array.new();
    f(&a!, &b!, s.as_str());
    b.push("z");
    io.println("{a[0]} {b.len()}");
}
""", "abcdefghijklmnopqrstuvwxyz0123 2\n"),
    # Plan C20bn: owned iterator items borrow nothing from the iterator;
    # an iterator over a `str` yields views of what it views.
    "owned_and_viewing_iterator_items": ("""import std.io;
struct Gen { n: i32 }
impl Gen {
    fn has_next(self: &Gen!) bool { ret self.n > 0; }
    fn next(self: &Gen!) Option[String] { if self.n <= 0 { ret None; } self.n -= 1; ret Some(String.from("an item with a long heap text")); }
}
struct Words { src: str, at: usize }
impl Words {
    fn has_next(self: &Words!) bool { ret self.at < self.src.len(); }
    fn next(self: &Words!) Option[str] { if self.at >= self.src.len() { ret None; } self.at = self.src.len(); ret Some(self.src); }
}
struct Borrowed { s: String, n: usize }
impl Borrowed {
    fn has_next(self: &Borrowed!) bool { ret self.n < 2; }
    fn next(self: &Borrowed!) Option[str] { self.n = self.n + 1; self.s = String.from("updated-heap-text-over-32-bytes!!"); ret Some(self.s.as_str()); }
}
fn first(g: &Gen!) Option[String] { for d : g { ret Some(d); } ret None; }
fn walk_views(r: &Borrowed!) usize { var total: usize = 0; for x : r { const y = x; total = total + y.len(); } ret total; }
fn main() void {
    var g = Gen { n: 2 };
    for x : g { io.println("{x}"); }
    var h = Gen { n: 3 };
    match first(&h!) { Some(v): io.println("{v}"), None: io.println("none") };
    const s = String.from("abcdefghijklmnopqrstuvwxyz012345");
    var keep: str = "";
    for w : Words { src: s.as_str(), at: 0 } { const y = w; keep = y; }
    var w2 = Words { src: s.as_str(), at: 0 };
    var kept_words: Array[str] = Array.new();
    for w : &w2! { kept_words.push(w); }
    var w3 = Words { src: s.as_str(), at: 0 };
    var wr = &w3!;
    for w : wr { kept_words.push(w); }
    var b = Borrowed { s: String.from("initial-heap-text-over-32-bytes!!"), n: 0 };
    const n = walk_views(&b!);
    io.println("{keep} {kept_words.len()} {n}");
}
""", "an item with a long heap text\nan item with a long heap text\nan item with a long heap text\nabcdefghijklmnopqrstuvwxyz012345 2 66\n"),
    # Plan C20co: a callee reading through `get_ref` keeps complete effects.
    "get_ref_callee_keeps_effects_complete": ("""import std.io;
fn f(a: &Array[str]!, b: &Array[str]!, s: str) void { b.push(s); const v = b.get_ref(0); a.push(*v); }
fn main() void {
    const s = String.from("abcdefghijklmnopqrstuvwxyz0123");
    var a: Array[str] = Array.new();
    var b: Array[str] = Array.new();
    f(&a!, &b!, s.as_str());
    b.push("z");
    io.println("{a[0]} {b.len()}");
}
""", "abcdefghijklmnopqrstuvwxyz0123 2\n"),
    "match_ref_binding_of_parameter_field_returned": ("""import std.io;
struct B { o: Option[String] }
fn pick(b: &B, d: &String) &String { ret match &b.o { Some(ref v): v, None: d }; }
fn main() void { const b = B { o: Some(String.from("abcdefghijklmnopqrstuvwxyz0123")) }; const e = B { o: None }; const d = String.from("dflt"); io.println("{pick(&b, &d)} {pick(&e, &d)}"); }
""", "abcdefghijklmnopqrstuvwxyz0123 dflt\n"),
    "nested_field_overwrite_releases_view": ("""import std.io;
struct I { s: str }
struct O { i: I, s: str }
fn mk() O { ret O { i: I { s: "" }, s: "" }; }
fn main() void {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123");
    var o = O { i: I { s: "" }, s: "" };
    o.i.s = t.as_str(); io.println("{o.i.s}"); o.i.s = "static";
    t.push_str("x");
    var p = mk();
    p.s = t.as_str(); io.println("{p.s}"); p.s = "static";
    t.push_str("y");
    io.println("{o.i.s} {p.s} {t}");
}
""", "abcdefghijklmnopqrstuvwxyz0123\nabcdefghijklmnopqrstuvwxyz0123x\nstatic static abcdefghijklmnopqrstuvwxyz0123xy\n"),
    "field_copy_holds_only_its_field": ("""import std.io;
struct Q { a: str, b: str }
fn main() void {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123");
    const q = Q { a: "static text", b: t.as_str() };
    const o = q.a;
    io.println("{q.b}");
    t.push_str("x");
    io.println("{o} {t}");
}
""", "abcdefghijklmnopqrstuvwxyz0123\nstatic text abcdefghijklmnopqrstuvwxyz0123x\n"),
    "str_field_copied_between_fields": ("""import std.io;
struct H { f: str, g: str }
fn main() void { var h = H { f: "aaa", g: "" }; h.g = h.f; var s = String.from("abcdefghijklmnopqrstuvwxyz0123"); h.f = s.as_str(); h.g = h.f; io.println("{h.g}"); }
""", "abcdefghijklmnopqrstuvwxyz0123\n"),
    "holder_moved_into_call_without_views": ("""import std.io;
struct H { r: &String! }
fn grow(h: H) void { h.r.push_str("xy"); }
fn main() void { var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789"); if true { var h = H { r: &t! }; h.r.push_str("1"); grow(h); } io.println("{t}"); }
""", "abcdefghijklmnopqrstuvwxyz01234567891xy\n"),
    "get_ref_field_read_releases_container": ("""import std.io;
struct S { s: str }
fn main() void { var a: Array[S] = Array.new(); a.push(S { s: "static text" }); const v = a.get_ref(0).s; a.push(S { s: "more" }); io.println("{v} {a.len()}"); }
""", "static text 2\n"),
    "ref_field_read_releases_holder": ("""import std.io;
struct S { s: str }
fn first(r: &S) str { ret r.s; }
fn main() void { const s = S { s: "static text" }; var h = s; const v = (&h).s; h = S { s: "other" }; io.println("{v} {h.s}"); }
""", "static text other\n"),
    # Plan C20db: a holder of only `&T!` moved into an aggregate after the
    # views of its referent ended.
    "holder_moved_into_aggregate_after_view": ("""import std.io;
struct H { r: &String! }
struct W { h: H }
fn grow(h: H) void { h.r.push_str("..............................................................................................."); }
fn main() i32 {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    var h = H { r: &t! };
    const v = h.r.as_str();
    io.println("{v}");
    var w = W { h: h };
    grow(w.h);
    io.println("{t.len()}");
    ret 0;
}
""", 'abcdefghijklmnopqrstuvwxyz0123456789\n131\n'),
    "holders_moved_after_views_end": ("""import std.io;
struct H { r: &String! }
struct W { h: H }
fn grow(h: H) void { h.r.push_str("..............................................................................................."); }
fn growa(a: [H; 1]) void { io.println("a"); }
fn main() void {
    var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789");
    if true { var h = H { r: &t! }; const v = h.r.as_str(); io.println("{v}"); grow(h); }
    if true { var h = H { r: &t! }; const v = h.r.as_str(); io.println("{v}"); var w = W { h: h }; grow(w.h); }
    if true { var h = H { r: &t! }; const v = h.r.as_str(); io.println("{v}"); growa([h]); }
    io.println("{t.len()}");
}
""", 'abcdefghijklmnopqrstuvwxyz0123456789\nabcdefghijklmnopqrstuvwxyz0123456789...............................................................................................\nabcdefghijklmnopqrstuvwxyz0123456789..............................................................................................................................................................................................\na\n226\n'),
    # Plan C20cd: copies of other fields do not take `q.w`'s view.
    "aggregate_field_copy_leaves_sibling_view": ("""import std.io;
struct P { a: str, b: str }
struct Q { p: P, w: str }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var q = Q { p: P { a: "x", b: "y" }, w: t.as_str() }; const o = q.p; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.a}"); ret 0; }
""", 'x\n'),
    "reference_field_copy_leaves_sibling_view": ("""import std.io;
struct Q { r: &String, w: str }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); const u = String.from("abcdefghijklmnopqrstuvwxyz0123"); var q = Q { r: &u, w: t.as_str() }; const o = q.r; t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{o.len()}"); ret 0; }
""", '30\n'),
    "owned_field_moved_leaves_sibling_view": ("""import std.io;
struct Q { s: String, v: str }
fn take(s: String) usize { ret s.len(); }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var q = Q { s: String.from("abcdefghijklmnopqrstuvwxyz0123"), v: t.as_str() }; const n = take(q.s); t.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); io.println("{n}"); ret 0; }
""", '30\n'),
    "closure_capture_called_then_replaced": ("""import std.io;
fn nop() void { }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); var f: fn() void = nop; if true { const m = &t!; f = || m.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); } f(); f = nop; const v = t.as_str(); io.println("{v}"); ret 0; }
""", 'abcdefghijklmnopqrstuvwxyz01230123456789012345678901234567890123456789012345678901234567890123456789\n'),
    "closure_value_called_inside_block": ("""import std.io;
fn nop() void { }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123"); if true { var f: fn() void = nop; const m = &t!; const g = || m.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); f = g; f(); } const v = t.as_str(); io.println("{v}"); ret 0; }
""", 'abcdefghijklmnopqrstuvwxyz01230123456789012345678901234567890123456789012345678901234567890123456789\n'),
    "shared_reference_to_holder_reads": ("""import std.io;
struct H { r: &String! }
fn show(h: &H) void { io.println("{h.r.len()}"); }
fn main() i32 { var t = String.from("abcdefghijklmnopqrstuvwxyz0123456789"); var h = H { r: &t! }; const v = h.r.as_str(); show(&h); io.println("{v}"); ret 0; }
""", "36\nabcdefghijklmnopqrstuvwxyz0123456789\n"),
    "generic_bound_call_concrete_summary": (f"""import std.io;
trait Pick[T] {{ fn pick(self: &Self, a: T, b: T) T; fn bump(self: &Self!) void; }}
struct Chooser {{ count: i32, }}
impl Pick[str] for Chooser {{
    fn pick(self: &Chooser, a: str, b: str) str {{ if a.len() >= b.len() {{ ret a; }} ret b; }}
    fn bump(self: &Chooser!) void {{ self.count = self.count + 1; }}
}}
fn choose_and_bump[T, P: Pick[T]](p: &P!, a: T, b: T) T {{ const x: T = p.pick(a, b); p.bump(); ret x; }}
fn keep[T, P: Pick[T]](p: P, a: T, b: T) T {{ ret p.pick(a, b); }}
fn main() void {{
    const s1 = String.from({LONG});
    const s2 = String.from("short");
    var c = Chooser {{ count: 0 }};
    const r = choose_and_bump[str, Chooser](&c!, s1.as_str(), s2.as_str());
    const k = keep[str, Chooser](Chooser {{ count: 0 }}, s2.as_str(), s1.as_str());
    io.println("{{r.len()}} {{k.len()}}");
}}
""", "56 56\n"),
    # C18 audit: a nested generic read borrows the owner, not the holder.
    "nested_generic_moved_read": (f"""import std.io;
struct W[T] {{ v: T }}
fn main() i32 {{ const s = String.from({LONG}); var v: str = "k"; if true {{ const w: W[W[str]] = W {{ v: W {{ v: s.as_str() }} }}; const x = w.v; v = x.v; }} io.println(v); ret 0; }}
""", "a long string that is definitely more than 32 bytes long\n"),
    # Plan C20i: an owned field moves out of a struct temporary; the other
    # fields are destroyed at the projection, a pending field on `?`.
    "temporary_struct_field_moves": (f"""import std.io;
struct P2 {{ a: String, b: String }}
fn mkp2() P2 {{ ret P2 {{ a: String.from("aa"), b: String.from("bb") }}; }}
struct R {{ id: i32 }}
impl R {{ fn free(self: R) void {{ io.println("free"); }} }}
struct In {{ a: String, r: R }}
impl In {{ fn free(self: In) void {{ io.println("hook"); }} }}
struct Out {{ i: In, c: String, n: i32 }}
fn mko() Out {{ ret Out {{ i: In {{ a: String.from("ia"), r: R {{ id: 1 }} }}, c: String.from("cc"), n: 3 }}; }}
fn take(s: String) usize {{ ret s.len(); }}
fn chk(f: bool) Result[i32, i32] {{ if f {{ ret Err(1); }} ret Ok(2); }}
struct Q {{ x: String, y: String }}
fn two(s: String, n: i32) usize {{ ret s.len() + (n as usize); }}
fn pend(f: bool) Result[usize, i32] {{ ret Ok(two(mkp2().a, chk(f)?)); }}
fn lit(f: bool) Result[usize, i32] {{ const q = Q {{ x: mkp2().b, y: if chk(f)? > 0 {{ mkp2().a }} else {{ mkp2().b }} }}; ret Ok(q.x.len() + q.y.len()); }}
fn first() String {{ ret mkp2().a; }}
fn main() i32 {{
    const x = take(mko().c);
    const z: String = mkp2().b;
    const w = mko().n;
    const i = mko().i;
    const y = take(Q {{ x: String.from("q"), y: String.from("yy") }}.y);
    io.println("{{x}} {{z}} {{w}} {{i.a}} {{first()}} {{y}}");
    match pend(true) {{ Ok(n): io.println("{{n}}"), Err(e): io.println("e{{e}}"), }};
    match lit(false) {{ Ok(n): io.println("{{n}}"), Err(e): io.println("e{{e}}"), }};
    match lit(true) {{ Ok(n): io.println("{{n}}"), Err(e): io.println("e{{e}}"), }};
    var acc = String.from("q");
    for k : 0..2 {{ acc = mkp2().b; }}
    io.println(acc.as_str());
    ret 0;
}}
""", "hook\nfree\nhook\nfree\n2 bb 3 ia aa 2\ne1\n4\ne1\nbb\nhook\nfree\n"),
})

REJECTED.update({
    # Plan C20i: a view of a temporary's field still dangles, and a struct
    # with a `free` hook stays whole.
    "temporary_field_view_dangles": (f"""import std.io;
struct P2 {{ a: String, b: String }}
fn mkp2() P2 {{ ret P2 {{ a: String.from("aa"), b: String.from("bb") }}; }}
struct R {{ id: i32 }}
impl R {{ fn free(self: R) void {{ io.println("free"); }} }}
struct In {{ a: String, r: R }}
impl In {{ fn free(self: In) void {{ io.println("hook"); }} }}
struct Out {{ i: In, c: String, n: i32 }}
fn mko() Out {{ ret Out {{ i: In {{ a: String.from("ia"), r: R {{ id: 1 }} }}, c: String.from("cc"), n: 3 }}; }}
fn take(s: String) usize {{ ret s.len(); }}
fn chk(f: bool) Result[i32, i32] {{ if f {{ ret Err(1); }} ret Ok(2); }}
fn main() i32 {{ const v = mkp2().a.as_str(); io.println(v); ret 0; }}
""", "temporary owner"),
    # C20i review: fixed arrays, closures and trait objects are not one-word
    # owners code generation moves out of a temporary (use-after-free).
    "temporary_array_field_stays_whole": (f"""import std.io;
struct A {{ f: [String; 2], b: String }}
fn mk() A {{ ret A {{ f: [String.from("x"), String.from("y")], b: String.from("b") }}; }}
fn main() i32 {{ const f = mk().f; io.println(f[0].as_str()); ret 0; }}
""", "S10"),
    "temporary_closure_field_stays_whole": (f"""import std.io;
struct A {{ c: fn() String, b: String }}
fn mk() A {{ const s = String.from({LONG}); ret A {{ c: || String.from(s.as_str()), b: String.from("b") }}; }}
fn take(c: fn() String) usize {{ ret c().len(); }}
fn main() i32 {{ io.println("{{take(mk().c)}}"); ret 0; }}
""", "S10"),
    "temporary_dyn_field_stays_whole": (f"""import std.io;
trait Get {{ fn get(self: &Self) i32; }}
struct N {{ n: i32 }}
impl Get for N {{ fn get(self: &N) i32 {{ ret self.n; }} }}
struct A {{ d: dyn Get, b: String }}
fn mk() A {{ ret A {{ d: N {{ n: 4 }}, b: String.from("b") }}; }}
fn main() i32 {{ const d = mk().d; io.println("{{d.get()}}"); ret 0; }}
""", "S10"),
    "temporary_hook_field_stays_whole": (f"""import std.io;
struct P2 {{ a: String, b: String }}
fn mkp2() P2 {{ ret P2 {{ a: String.from("aa"), b: String.from("bb") }}; }}
struct R {{ id: i32 }}
impl R {{ fn free(self: R) void {{ io.println("free"); }} }}
struct In {{ a: String, r: R }}
impl In {{ fn free(self: In) void {{ io.println("hook"); }} }}
struct Out {{ i: In, c: String, n: i32 }}
fn mko() Out {{ ret Out {{ i: In {{ a: String.from("ia"), r: R {{ id: 1 }} }}, c: String.from("cc"), n: 3 }}; }}
fn take(s: String) usize {{ ret s.len(); }}
fn chk(f: bool) Result[i32, i32] {{ if f {{ ret Err(1); }} ret Ok(2); }}
fn main() i32 {{ const n = take(mko().i.a); io.println("{{n}}"); ret 0; }}
""", "cannot move this field out"),
})

VALID.update({
    # Plan C20bv: `match r` of a `&T!` reborrows `r` when the match yields no
    # reference or view, so `r` stays usable after it.
    "match_exclusive_reference_twice": (f"""import std.io;
enum E {{ A(String), B(i32) }}
fn touch(r: &E!) void {{ match r {{ A(ref s): s.push_str("t"), B(ref n): io.println("b"), }}; }}

fn f(r: &E!) void {{
    var e2 = E.B(3);
    match r {{ A(ref s): s.push_str("q"), B(ref n): io.println("b"), }};
    match r {{ A(ref s): io.println(s.as_str()), B(ref n): io.println("b"), }};
    touch(r);
    match r {{ A(ref s): io.println(s.as_str()), B(ref n): io.println("b"), }};
}}
fn main() void {{ var e = E.A(String.from("ab")); f(&e!); }}
""", "abq\nabqt\n"),
    # C20bv review: an arm binding may shadow the reborrowed scrutinee.
    "match_reborrow_binding_shadows_scrutinee": (f"""import std.io;
enum E {{ A(String), B(i32) }}
fn f(r: &E!) void {{ match r {{ A(ref r): r.push_str("x"), B(ref n): io.println("b"), }}; }}
fn g(r: &E!) void {{ match r {{ A(ref s): s.push_str("y"), B(ref n): io.println("b"), }}; }}
fn main() void {{ var e = E.A(String.from("ab")); f(&e!); g(&e!); match e {{ A(s): io.println(s.as_str()), B(n): io.println("b"), }}; }}
""", "abxy\n"),
    "match_local_exclusive_reference_twice": (f"""import std.io;
enum E {{ A(String), B(i32) }}
fn touch(r: &E!) void {{ match r {{ A(ref s): s.push_str("t"), B(ref n): io.println("b"), }}; }}
fn main() void {{
    var e = E.A(String.from("ab"));
    var o = String.from("o");
    var keep: &String! = &o!;
    const r = &e!;
    match r {{ A(ref s): io.println(s.as_str()), B(ref n): io.println("b"), }};
    touch(r);
    match r {{ A(ref s): io.println(s.as_str()), B(ref n): io.println("b"), }};
    keep.push_str("1");
    io.println(o.as_str());
}}
""", "ab\nabt\no1\n"),
})

REJECTED.update({
    # C20bv: an arm binding stored in an aggregate keeps `r` borrowed.
    "match_reborrow_binding_escapes": (f"""import std.io;
enum E {{ A(String), B(i32) }}
struct H {{ r: &String! }}
impl H {{ fn set(self: &H!, s: &String!) void {{ self.r = s; }} }}
fn touch(r: &E!) void {{ match r {{ A(ref s): s.push_str("t"), B(ref n): io.println("b"), }}; }}
fn f(r: &E!, h: &H!) void {{
    match r {{ A(ref s): h.set(s), B(ref n): io.println("b"), }};
    touch(r);
    h.r.push_str("k");
}}
fn main() void {{ var e = E.A(String.from("ab")); var o = String.from("o"); var h = H {{ r: &o! }}; f(&e!, &h!); }}
""", "while it is borrowed"),
    "match_reborrow_binding_with_scrutinee": (f"""import std.io;
enum E {{ A(String), B(i32) }}
fn touch(r: &E!) void {{ match r {{ A(ref s): s.push_str("t"), B(ref n): io.println("b"), }}; }}

fn both(r: &E!, s: &String!) void {{ touch(r); s.push_str("z"); }}
fn f(r: &E!) void {{ match r {{ A(ref s): both(r, s), B(ref n): io.println("b"), }}; }}
fn main() void {{ var e = E.A(String.from("ab")); f(&e!); }}
""", "while it is borrowed"),
})

VALID.update({
    # `for x : it` over a trait object (owned or `&dyn Trait!`) calls the
    # trait's `has_next`/`next`; unconsumed owned items are destroyed.
    "dyn_iterator_loops": (f"""import std.io;
trait Words {{ fn next(self: &Self!) Option[String]; fn has_next(self: &Self!) bool; }}
struct Gen {{ n: i32, tag: String }}
impl Words for Gen {{
    fn next(self: &Gen!) Option[String] {{ if self.n >= 4 {{ ret None; }} self.n += 1; const w: String = "{{self.tag.as_str()}}-word-number-{{self.n}}-padding-padding"; ret Some(w); }}
    fn has_next(self: &Gen!) bool {{ ret self.n < 4; }}
}}
fn count(it: dyn Words) usize {{ var t: usize = 0; for w : it {{ t += w.len(); }} ret t; }}
fn first(it: dyn Words) String {{ for w : it {{ ret w; }} ret String.from("none"); }}
fn borrowed(it: &dyn Words!) usize {{ var t: usize = 0; for w : it {{ t += 1; if t == 2 {{ break; }} }} ret t; }}
fn main() i32 {{
    const c = count(Gen {{ n: 0, tag: String.from("a") }});
    io.println("{{c}}");
    const f = first(Gen {{ n: 0, tag: String.from("b") }});
    io.println(f.as_str());
    var d: dyn Words = Gen {{ n: 0, tag: String.from("c") }};
    const b1 = borrowed(&d!);
    const b2 = borrowed(&d!);
    io.println("{{b1}} {{b2}}");
    ret 0;
}}
""", "124\nb-word-number-1-padding-padding\n2 2\n"),
    "dyn_iterator_rebound": (f"""import std.io;
trait Ints {{ fn next(self: &Self!) Option[i32]; fn has_next(self: &Self!) bool; }}
struct Count {{ n: i32 }}
impl Ints for Count {{
    fn next(self: &Count!) Option[i32] {{ if self.n >= 3 {{ ret None; }} self.n += 1; ret Some(self.n); }}
    fn has_next(self: &Count!) bool {{ ret self.n < 3; }}
}}
fn main() void {{ var d: dyn Ints = Count {{ n: 0 }}; var t = 0; for x : &d! {{ t += x; }} for x : &d! {{ t += x; }} d = Count {{ n: 1 }}; for x : d {{ t += x; }} io.println("{{t}}"); }}
""", "11\n"),
})

REJECTED.update({
    # A shared `&dyn Trait` cannot run the `&Self!` iterator methods.
    "dyn_iterator_through_shared_reference": (f"""import std.io;
trait Ints {{ fn next(self: &Self!) Option[i32]; fn has_next(self: &Self!) bool; }}
struct Count {{ n: i32 }}
impl Ints for Count {{
    fn next(self: &Count!) Option[i32] {{ if self.n >= 3 {{ ret None; }} self.n += 1; ret Some(self.n); }}
    fn has_next(self: &Count!) bool {{ ret self.n < 3; }}
}}

fn shared(it: &dyn Ints) i32 {{ var t = 0; for x : it {{ t += x; }} ret t; }}
fn main() void {{ var d: dyn Ints = Count {{ n: 0 }}; io.println("{{shared(&d)}}"); }}
""", "takes an exclusive receiver", "S07"),
    "dyn_iterator_borrowed_in_body": (f"""import std.io;
trait Ints {{ fn next(self: &Self!) Option[i32]; fn has_next(self: &Self!) bool; }}
struct Count {{ n: i32 }}
impl Ints for Count {{
    fn next(self: &Count!) Option[i32] {{ if self.n >= 3 {{ ret None; }} self.n += 1; ret Some(self.n); }}
    fn has_next(self: &Count!) bool {{ ret self.n < 3; }}
}}
fn peek(it: &dyn Ints!) bool {{ ret it.has_next(); }}
fn main() void {{ var d: dyn Ints = Count {{ n: 0 }}; var t = 0; const r = &d!; for x : r {{ t += x; if peek(&d!) {{ t += 1; }} }} io.println("{{t}}"); }}
""", "while it is exclusively borrowed"),
})

VALID.update({
    # Plan C20f: a call with only literal arguments (`io.println("tail")`)
    # cannot reach the caller's parameters, so `tail` keeps its exact
    # result retention: the result borrows only `a`.
    "inert_opaque_call_keeps_summary": (f"""import std.io;
fn tail(a: &String, b: &String) str {{ io.println("tail"); ret a.as_str(); }}
fn main() void {{
    var x = String.from("x");
    var y = String.from("y");
    const t = tail(&x, &y);
    y.push_str("!");
    io.println(t);
    io.println(y.as_str());
}}
""", "tail\nx\ny!\n"),
})

REJECTED.update({
    # Plan C20dx (pre-existing; hidden while `keep` was opaque): a `ref`
    # binding of a reference parameter's payload stored into another
    # parameter is a view of the caller's `o`.
    "ref_binding_of_reference_parameter_stored": (f"""import std.io.println;
fn noop() void {{ }}
fn keep(o: &Option[String], a: &Array[&String]!) void {{ match o {{ Some(ref v): a.push(v), None: noop() }}; }}
fn main() i32 {{
    var arr: Array[&String] = Array.new();
    if (true) {{
        const o: Option[String] = Option.Some(String.from("a fairly long string that lives on the heap"));
        keep(&o, &arr!);
    }}
    println(arr.get(0).as_str());
    ret 0;
}}
""", "refers to an unavailable owner `o`"),
    # Plan C20cm: an `@intrinsic` outside std must be `unsafe fn`.
    "user_intrinsic_free_must_be_unsafe": (f"""import std.io.println;
@intrinsic("quazi.free")
fn ff(s: str) void;
fn main() i32 {{
    const s = String.from("a fairly long string that lives on the heap");
    ff(s.as_str());
    println(s.as_str());
    ret 0;
}}
""", "must be an `unsafe fn`", "S14"),
    # Review of C20cm: an `unsafe fn` taken as a safe `fn` value.
    "unsafe_function_value_called_safely": (f"""import std.io;
@intrinsic("quazi.free") unsafe fn hh(s: str) void;
fn main() void {{ const s = String.from("hello world, long enough string"); const f = hh; f(s.as_str()); const t = String.from("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"); io.println(s.as_str()); io.println(t.as_str()); }}
""", "cannot be used as a function value", "S11"),
    "inert_opaque_call_result_still_borrows": (f"""import std.io;
fn tail(a: &String, b: &String) str {{ io.println("tail"); ret a.as_str(); }}
fn main() void {{
    var x = String.from("x");
    var y = String.from("y");
    const t = tail(&x, &y);
    x.push_str("!");
    io.println(t);
}}
""", "while it is shared-borrowed"),
})

VALID.update({
    # Plan C20ao: a reference copied out of a reference to a reference
    # (`const q = *pp`, `pp = &r`) holds what `r` refers to, not `r`.
    "deref_copied_reference_releases_its_holder": (f"""import std.io.println;
fn main() i32 {{
    const x = String.from("x");
    const y = String.from("y");
    var r = &x;
    const pp = &r;
    const q = *pp;
    r = &y;
    println(q.as_str());
    println(r.as_str());
    ret 0;
}}
""", "x\ny\n"),
})

REJECTED.update({
    # Review of C20ao: `r` reborrowed from `p = &h!` (`r = p.get_ref(0)`);
    # `q = *pp` keeps the loan of `p` (valgrind UAF otherwise).
    "deref_copied_reference_keeps_exclusive_lender": (f"""import std.io.println;
fn main() i32 {{
    var h: Array[String] = Array.new();
    h.push(String.from("a fairly long string that lives on the heap"));
    const o = String.from("o");
    const p = &h!;
    var r: &String = p.get_ref(0);
    const pp = &r;
    const q = *pp;
    var i = 0;
    for (i < 20) {{ p.push(String.from("and grows past its capacity to move the buffer elsewhere")); i++; }}
    println(q.as_str());
    ret 0;
}}
""", "cannot mutate `p` while it is shared-borrowed"),
    "deref_copied_reference_keeps_lender_after_rebinding": (f"""import std.io.println;
fn main() i32 {{
    var h: Array[String] = Array.new();
    h.push(String.from("a fairly long string that lives on the heap"));
    const o = String.from("o");
    const p = &h!;
    var r: &String = p.get_ref(0);
    const pp = &r;
    const q = *pp;
    r = &o;
    var i = 0;
    for (i < 20) {{ p.push(String.from("and grows past its capacity to move the buffer elsewhere")); i++; }}
    println(q.as_str());
    ret 0;
}}
""", "cannot mutate `p` while it is shared-borrowed"),
    "deref_copied_reference_keeps_exclusive_alias": (f"""import std.io.println;
fn main() i32 {{
    var h = String.from("a fairly long string that lives on the heap");
    const o = String.from("o");
    const p = &h!;
    var r: &String = p;
    const pp = &r;
    const q = *pp;
    r = &o;
    p.push_str("and grows past its capacity to move the buffer elsewhere");
    println(q.as_str());
    ret 0;
}}
""", "cannot mutate `p` while it is shared-borrowed"),
    "deref_copied_reference_keeps_referent": (f"""import std.io.println;
fn main() i32 {{
    var x = String.from("a fairly long string that lives on the heap");
    var r = &x;
    const pp = &r;
    const q = *pp;
    x.push_str("and grows past its capacity to move the buffer elsewhere");
    println(q.as_str());
    ret 0;
}}
""", "while it is shared-borrowed"),
    "deref_copied_reference_escapes_scope": (f"""import std.io.println;
fn main() i32 {{
    const y = String.from("y");
    var q = &y;
    if (true) {{
        const x = String.from("a fairly long string that lives on the heap");
        const r = &x;
        const pp = &r;
        q = *pp;
    }}
    println(q.as_str());
    ret 0;
}}
""", "refers to an unavailable owner `x`"),
    "deref_copied_reference_after_rebinding": (f"""import std.io.println;
fn main() i32 {{
    var x = String.from("a fairly long string that lives on the heap");
    const y = String.from("y");
    var r = &x;
    const pp = &r;
    const q = *pp;
    r = &y;
    x.push_str("and grows past its capacity to move the buffer elsewhere");
    println(q.as_str());
    ret 0;
}}
""", "while it is shared-borrowed"),
    "double_deref_copied_reference_keeps_referent": (f"""import std.io.println;
fn main() i32 {{
    var x = String.from("a fairly long string that lives on the heap");
    var r = &x;
    const pp = &r;
    const ppp = &pp;
    const q = **ppp;
    x.push_str("and grows past its capacity to move the buffer elsewhere");
    println(q.as_str());
    ret 0;
}}
""", "while it is shared-borrowed"),
    "deref_copied_reference_to_reference_keeps_holder": (f"""import std.io.println;
fn main() i32 {{
    var x = String.from("a fairly long string that lives on the heap");
    var r = &x;
    const pp = &r;
    const ppp = &pp;
    const q = *ppp;
    r = &x;
    const z: &String = *q; println(z.as_str());
    ret 0;
}}
""", "cannot mutate `r` while it is shared-borrowed"),
})

VALID.update({
    # Plan C20do: a generic wrapper forwarding `&P!` to a specialization
    # whose result does not retain it leaves the caller's `c` free.
    "specialization_wrapper_frees_exclusive_argument": (f"""import std.io;
trait Pick[T] {{ fn pick(self: &Self, a: T, b: T) T; fn bump(self: &Self!) void; }}
struct Chooser {{ count: i32, }}
impl Pick[str] for Chooser {{
    fn pick(self: &Chooser, a: str, b: str) str {{ if a.len() >= b.len() {{ ret a; }} ret b; }}
    fn bump(self: &Chooser!) void {{ self.count = self.count + 1; }}
}}
fn choose_and_bump[T, P: Pick[T]](p: &P!, a: T, b: T) T {{ const x: T = p.pick(a, b); p.bump(); ret x; }}
fn wrap[T, P: Pick[T]](p: &P!, a: T, b: T) T {{ ret choose_and_bump[T, P](p, a, b); }}
fn main() void {{
    const s1 = String.from("a long string that is definitely more than 32 bytes long");
    var c = Chooser {{ count: 0 }};
    const r = wrap[str, Chooser](&c!, s1.as_str(), "short");
    c.bump();
    io.println("{{r}} {{c.count}}");
}}
""", "a long string that is definitely more than 32 bytes long 2\n"),
})

REJECTED.update({
    "specialization_wrapper_result_views_receiver": (f"""import std.io;
trait Pick[T] {{ fn pick(self: &Self, a: T, b: T) T; fn bump(self: &Self!) void; }}
struct Chooser {{ name: String, }}
impl Pick[str] for Chooser {{
    fn pick(self: &Chooser, a: str, b: str) str {{ ret self.name.as_str(); }}
    fn bump(self: &Chooser!) void {{ self.name.push_str("grow the buffer well beyond its current capacity now"); }}
}}
fn choose_and_bump[T, P: Pick[T]](p: &P!, a: T, b: T) T {{ const x: T = p.pick(a, b); ret x; }}
fn wrap[T, P: Pick[T]](p: &P!, a: T, b: T) T {{ ret choose_and_bump[T, P](p, a, b); }}
fn main() void {{
    var c = Chooser {{ name: String.from("a long string that is definitely more than 32 bytes long") }};
    const r = wrap[str, Chooser](&c!, "x", "short");
    c.bump();
    io.println("{{r}}");
}}
""", "while it is exclusively borrowed"),
    "specialization_wrapper_stores_exclusive_argument": (f"""import std.io;
struct Counter {{ n: String, }}
fn keep[P](p: &P!, out: &Array[&P!]!) i32 {{ out.push(p); ret 1; }}
fn wrap[P](p: &P!, out: &Array[&P!]!) i32 {{ ret keep[P](p, out); }}
fn main() void {{
    var c = Counter {{ n: String.from("a long string that is definitely more than 32 bytes long") }};
    var out: Array[&Counter!] = Array.new();
    const k = wrap[Counter](&c!, &out!);
    c.n.push_str("grow");
    io.println("{{k}} {{out.len()}}");
}}
""", "while it is exclusively borrowed"),
    "specialization_wrapper_returns_exclusive_argument": (f"""import std.io;
fn first[T, P](p: &P!, a: T) &P! {{ ret p; }}
fn wrap[T, P](p: &P!, a: T) &P! {{ ret first[T, P](p, a); }}
struct S {{ v: String, }}
fn main() void {{
    var s = S {{ v: String.from("a long string that is definitely more than 32 bytes long") }};
    const r = wrap[str, S](&s!, "x");
    s.v.push_str("grow");
    r.v.push_str("again");
    io.println("{{s.v.len()}}");
}}
""", "while it is exclusively borrowed"),
})

VALID.update({
    # Plan C20dr (re-checked 2026-12-22): specialization-precise retention
    # through a generic method of a generic impl, inside a closure body,
    # and with two exclusive arguments of which only one is used.
    "specialized_generic_impl_method_frees_argument": (f"""import std.io;
trait Pick[T] {{ fn pick(self: &Self, a: T, b: T) T; fn bump(self: &Self!) void; }}
struct Chooser {{ count: i32, }}
impl Pick[str] for Chooser {{
    fn pick(self: &Chooser, a: str, b: str) str {{ if a.len() >= b.len() {{ ret a; }} ret b; }}
    fn bump(self: &Chooser!) void {{ self.count = self.count + 1; }}
}}
struct W[T] {{ tag: i32, }}
impl W[T] {{
    fn run[P: Pick[T]](self: &W[T], p: &P!, a: T, b: T) T {{ const x: T = p.pick(a, b); p.bump(); ret x; }}
}}
fn main() void {{
    const s1 = String.from("a long string that is definitely more than 32 bytes long");
    var c = Chooser {{ count: 0 }};
    const w: W[str] = W {{ tag: 1 }};
    const r = w.run[Chooser](&c!, s1.as_str(), "short");
    c.bump();
    io.println("{{r}} {{c.count}}");
}}
""", "a long string that is definitely more than 32 bytes long 2\n"),
    "specialized_call_in_closure_frees_argument": (f"""import std.io;
trait Pick[T] {{ fn pick(self: &Self, a: T, b: T) T; fn bump(self: &Self!) void; }}
struct Chooser {{ count: i32, }}
impl Pick[str] for Chooser {{
    fn pick(self: &Chooser, a: str, b: str) str {{ if a.len() >= b.len() {{ ret a; }} ret b; }}
    fn bump(self: &Chooser!) void {{ self.count = self.count + 1; }}
}}
fn choose_and_bump[T, P: Pick[T]](p: &P!, a: T, b: T) T {{ const x: T = p.pick(a, b); p.bump(); ret x; }}
fn main() void {{
    const s1 = String.from("a long string that is definitely more than 32 bytes long");
    var c = Chooser {{ count: 0 }};
    const f: fn(str) usize = |t| choose_and_bump[str, Chooser](&c!, t, "short").len();
    const r = f(s1.as_str());
    io.println("{{r}}");
    io.println("{{c.count}}");
}}
""", "56\n1\n"),
    "specialized_call_with_two_exclusive_arguments": (f"""import std.io;
trait Pick[T] {{ fn pick(self: &Self, a: T, b: T) T; fn bump(self: &Self!) void; }}
struct Chooser {{ count: i32, }}
impl Pick[str] for Chooser {{
    fn pick(self: &Chooser, a: str, b: str) str {{ if a.len() >= b.len() {{ ret a; }} ret b; }}
    fn bump(self: &Chooser!) void {{ self.count = self.count + 1; }}
}}
fn cycle[T, P: Pick[T]](p: &P!, q: &P!, a: T, b: T) T {{ const x: T = p.pick(a, b); q.bump(); ret x; }}
fn main() void {{
    const s1 = String.from("a long string that is definitely more than 32 bytes long");
    var k = Chooser {{ count: 0 }};
    var k2 = Chooser {{ count: 0 }};
    const r = cycle[str, Chooser](&k!, &k2!, s1.as_str(), "short");
    k.bump();
    k2.bump();
    io.println("{{r}} {{k.count}} {{k2.count}}");
}}
""", "a long string that is definitely more than 32 bytes long 1 2\n"),
})

VALID.update({
    # Plan C20bv: a `match` on a local reference to a parameter's field
    # may be returned (`const r = &b.o; ret match r { Some(ref v): v, .. }`).
    "returned_match_on_local_reference": (f"""import std.io;
struct B {{ o: Option[String], }}
fn name(b: &B, d: &String) &String {{ const r = &b.o; ret match r {{ Some(ref v): v, None: d }}; }}
fn main() void {{
    const d = String.from("dflt");
    const b = B {{ o: Option.Some(String.from("val")) }};
    const e = B {{ o: Option.None }};
    io.println(name(&b, &d).as_str());
    io.println(name(&e, &d).as_str());
}}
""", "val\ndflt\n"),
})

REJECTED.update({
    "returned_match_on_local_reference_to_local": (f"""import std.io;
struct B {{ o: Option[String], }}
fn name(d: &String) &String {{ const b = B {{ o: Option.Some(String.from("v")) }}; const r = &b.o; ret match r {{ Some(ref v): v, None: d }}; }}
fn main() void {{
    const d = String.from("d");
    io.println(name(&d).as_str());
}}
""", "does not outlive this function"),
    "returned_match_on_rebound_local_reference": (f"""import std.io;
struct B {{ o: Option[String], }}
fn name(b: &B, d: &String) &String {{ var o2: Option[String] = Option.Some(String.from("w")); var r = &b.o; r = &o2; ret match r {{ Some(ref v): v, None: d }}; }}
fn main() void {{
    const d = String.from("d");
    const b = B {{ o: Option.Some(String.from("v")) }};
    io.println(name(&b, &d).as_str());
}}
""", "does not outlive this function"),
    "returned_match_on_local_reference_keeps_argument": (f"""import std.io;
struct B {{ o: Option[String], }}
fn name(b: &B, d: &String) &String {{ const r = &b.o; ret match r {{ Some(ref v): v, None: d }}; }}
fn main() void {{
    const d = String.from("d");
    var b = B {{ o: Option.Some(String.from("v")) }};
    const n = name(&b, &d);
    b.o = Option.None;
    io.println(n.as_str());
}}
""", "while it is shared-borrowed"),
    "returned_match_on_exclusive_local_reference_keeps_argument": (f"""import std.io;
struct B {{ o: Option[String], }}
fn name(b: &B!, d: &String) &String {{ const r = &b.o!; ret match r {{ Some(ref v): v, None: d }}; }}
fn main() void {{
    const d = String.from("d");
    var b = B {{ o: Option.Some(String.from("v")) }};
    const n = name(&b!, &d);
    b.o = Option.None;
    io.println(n.as_str());
}}
""", "while it is exclusively borrowed"),
    "returned_match_on_local_element_reference": (f"""import std.io;
struct B {{ o: Option[String], }}
fn name(bs: &Array[B], d: &String) &String {{ var arr: Array[Option[String]] = Array.new(); arr.push(Option.Some(String.from("w"))); const r = arr.get_ref(0); ret match r {{ Some(ref v): v, None: d }}; }}
fn main() void {{
    const d = String.from("d");
    var bs: Array[B] = Array.new();
    io.println(name(&bs, &d).as_str());
}}
""", "does not outlive this function"),
})

VALID.update({
    # Plan C20f: a Display-variadic call with literal fixed arguments and a
    # scalar or `void` result cannot keep its display texts, so it does not
    # make the caller's result summary opaque.
    "inert_format_call_keeps_summary_exact": (f"""import std.io;
fn tail(a: &String, b: &String) str {{ io.println("{{b.len()}} {{b}}"); ret a.as_str(); }}
fn main() void {{
    var x = String.from("x");
    var y = String.from("y");
    const t = tail(&x, &y);
    y.push_str("!");
    io.println(t);
    io.println(y.as_str());
}}
""", "1 y\nx\ny!\n"),
    "inert_scalar_format_call_keeps_summary_exact": (f"""import std.io;
fn note(t: str, ...xs: Display) i32 {{ io.println(t); ret 1; }}
fn tail(a: &String, b: &String) str {{ const n = note("{{}}", b.as_str()); ret a.as_str(); }}
fn main() void {{
    var x = String.from("x");
    var y = String.from("y");
    const t = tail(&x, &y);
    y.push_str("!");
    io.println(t);
    io.println(y.as_str());
}}
""", "{}\nx\ny!\n"),
})

REJECTED.update({
    "format_call_returning_a_text_keeps_argument": (f"""import std.io;
fn pick(t: str, ...xs: Display) str {{ ret xs[0]; }}
fn tail(a: &String, b: &String) str {{ ret pick("{{}}", b.as_str()); }}
fn main() void {{
    var x = String.from("x");
    var y = String.from("a long string that is definitely more than 32 bytes long");
    const t = tail(&x, &y);
    y.push_str("grow the buffer well beyond its current capacity now");
    io.println(t);
}}
""", "while it is shared-borrowed"),
    "format_call_storing_a_text_keeps_argument": (f"""import std.io;
fn put(out: &Array[str]!, ...xs: Display) void {{ out.push(xs[0]); }}
fn fill(o: &Array[str]!, b: &String) void {{ put(o, b.as_str()); }}
fn main() void {{
    var o: Array[str] = Array.new();
    var y = String.from("a long string that is definitely more than 32 bytes long");
    fill(&o!, &y);
    y.push_str("grow the buffer well beyond its current capacity now");
    io.println(o.get(0));
}}
""", "while it is shared-borrowed"),
})

VALID.update({
    # Plan C20g: a call result that cannot hold a reference variable's slot
    # (`pick(&r)` giving `&String`) keeps what `r` refers to, not `r`.
    "reference_call_result_releases_reference_variable": (f"""import std.io;
fn pick(rr: &&String) &String {{ ret *rr; }}
fn main() void {{
    const x = String.from("x");
    const y = String.from("y");
    var r = &x;
    const q = pick(&r);
    r = &y;
    io.println(q.as_str());
    io.println(r.as_str());
}}
""", "x\ny\n"),
})

REJECTED.update({
    "reference_call_result_keeps_referent": (f"""import std.io;
fn pick(rr: &&String) &String {{ ret *rr; }}
fn main() void {{
    var x = String.from("a long string that is definitely more than 32 bytes long");
    const y = String.from("y");
    var r = &x;
    const q = pick(&r);
    r = &y;
    x.push_str("grow the buffer well beyond its current capacity now");
    io.println(q.as_str());
}}
""", "while it is shared-borrowed"),
    "reference_to_reference_call_result_keeps_variable": (f"""import std.io;
fn same(rr: &&String) &&String {{ ret rr; }}
fn main() void {{
    const x = String.from("x");
    const y = String.from("y");
    var r = &x;
    const q = same(&r);
    r = &y;
    const s: &String = *q;
    io.println(s.as_str());
}}
""", "while it is shared-borrowed"),
    "reference_call_result_keeps_other_argument": (f"""import std.io;
fn first(rr: &&String, o: &String) &String {{ ret o; }}
fn main() void {{
    const x = String.from("x");
    var o = String.from("a long string that is definitely more than 32 bytes long");
    var r = &x;
    const q = first(&r, &o);
    o.push_str("grow the buffer well beyond its current capacity now");
    io.println(q.as_str());
}}
""", "while it is shared-borrowed"),
    "reference_slot_holder_struct_keeps_variable": (f"""import std.io;
struct H {{ p: &&String, }}
fn wrap(rr: &&String) H {{ ret H {{ p: rr }}; }}
fn main() void {{
    const x = String.from("x");
    const y = String.from("y");
    var r = &x;
    const h = wrap(&r);
    r = &y;
    const s: &String = *h.p;
    io.println(s.as_str());
}}
""", "while it is shared-borrowed"),
    "generic_reference_call_result_keeps_variable": (f"""import std.io;
fn pick[T](rr: &T) &T {{ ret rr; }}
fn main() void {{
    const x = String.from("x");
    const y = String.from("y");
    var r = &x;
    const q = pick(&r);
    r = &y;
    const s: &String = *q;
    io.println(s.as_str());
}}
""", "while it is shared-borrowed"),
    "reference_read_from_array_keeps_referent": (f"""import std.io;
fn get(v: &Array[&String]) &String {{ ret *v.get_ref(0); }}
fn main() void {{
    var x = String.from("a long string that is definitely more than 32 bytes long");
    var v: Array[&String] = Array.new();
    v.push(&x);
    const q = get(&v);
    x.push_str("grow the buffer well beyond its current capacity now");
    io.println(q.as_str());
}}
""", "while it is shared-borrowed"),
    "view_call_result_keeps_referent": (f"""import std.io;
fn view(rr: &&String) str {{ const s: &String = *rr; ret s.as_str(); }}
fn main() void {{
    var x = String.from("a long string that is definitely more than 32 bytes long");
    const y = String.from("y");
    var r = &x;
    const q = view(&r);
    r = &y;
    x.push_str("grow the buffer well beyond its current capacity now");
    io.println(q);
}}
""", "while it is shared-borrowed"),
})

REJECTED.update({
    # Review of plan C20g: a slice of `&&T` holds reference variables' slots.
    "slice_of_reference_slots_keeps_variable": (f"""import std.io;

fn main() void {{
    const x = String.from("x");
    var r = &x;
    const a: [&&String; 1] = [&r];
    const s = a.view(0, 1);
    if (true) {{
        var y = String.from("a long string that is definitely more than 32 bytes long");
        r = &y;
    }}
    const t: &&String = s[0];
    const u: &String = *t;
    io.println(u.as_str());
}}
""", "while it is shared-borrowed"),
    "optional_slice_of_reference_slots_keeps_variable": (f"""import std.io;
fn show(v: [&&String]) void {{ const t: &&String = v[0]; const u: &String = *t; io.println(u.as_str()); }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    const a: [&&String; 1] = [&r];
    const s: Option[[&&String]] = Option.Some(a.view(0, 1));
    if (true) {{
        var y = String.from("a long string that is definitely more than 32 bytes long");
        r = &y;
    }}
    match s {{
        Some(v): show(v),
        None: io.println("none"),
    }}
}}
""", "while it is shared-borrowed"),
    "struct_slice_of_reference_slots_keeps_variable": (f"""import std.io;
struct W {{ s: [&&String], }}
fn show(w: &W) void {{ const t: &&String = w.s[0]; const u: &String = *t; io.println(u.as_str()); }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    const a: [&&String; 1] = [&r];
    const w = W {{ s: a.view(0, 1) }};
    if (true) {{
        var y = String.from("a long string that is definitely more than 32 bytes long");
        r = &y;
    }}
    show(&w);
}}
""", "while it is shared-borrowed"),
})

VALID.update({
    # Plan C20ap: `*pp = &y` through `pp = &r!` rebinds the local reference
    # `r`; `x`, which `r` referred to, is not written.
    "reference_slot_write_rebinds_reference": (f"""import std.io;
fn main() void {{
    const x = String.from("x");
    const y = String.from("y");
    var r = &x;
    const pp = &r!;
    *pp = &y;
    io.println(r.as_str());
}}
""", "y\n"),
    "reference_slot_write_with_later_owner": (f"""import std.io;
fn main() void {{
    const x = String.from("x");
    var r = &x;
    const pp = &r!;
    const y = String.from("a long string that is definitely more than 32 bytes long");
    *pp = &y;
    io.println(r.as_str());
}}
""", "a long string that is definitely more than 32 bytes long\n"),
})

REJECTED.update({
    "reference_slot_write_of_inner_owner": (f"""import std.io;
fn main() void {{
    const x = String.from("x");
    var r = &x;
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        const pp = &r!;
        *pp = &y;
    }}
    io.println(r.as_str());
}}
""", "would outlive `y`"),
    "reference_slot_write_keeps_new_referent": (f"""import std.io;
fn main() void {{
    const x = String.from("x");
    var y = String.from("a long string that is definitely more than 32 bytes long");
    var r = &x;
    const pp = &r!;
    *pp = &y;
    y.push_str("grow the buffer well beyond its current capacity now");
    io.println(r.as_str());
}}
""", "while it is shared-borrowed"),
    "reference_slot_write_in_block_keeps_new_referent": (f"""import std.io;
fn main() void {{
    const x = String.from("x");
    var y = String.from("a long string that is definitely more than 32 bytes long");
    var r = &x;
    if (true) {{
        const pp = &r!;
        *pp = &y;
    }}
    y.push_str("grow the buffer well beyond its current capacity now");
    io.println(r.as_str());
}}
""", "while it is shared-borrowed"),
    "reference_slot_write_after_block_keeps_new_referent": (f"""import std.io;
fn main() void {{
    const x = String.from("x");
    var y = String.from("a long string that is definitely more than 32 bytes long");
    var r = &x;
    if (true) {{
        const pp = &r!;
        *pp = &y;
        io.println("in");
    }}
    y.push_str("grow");
    io.println(r.as_str());
}}
""", "while it is shared-borrowed"),
    "reference_slot_write_in_loop_of_loop_owner": (f"""import std.io;
fn main() void {{
    const x = String.from("x");
    var r = &x;

    for i: 0..2 {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        const pp = &r!;
        *pp = &y;

    }}
    io.println(r.as_str());
}}
""", "would outlive `y`"),
    "reference_slot_write_through_merged_pointer": (f"""import std.io;
fn main() void {{
    const x = String.from("x");
    var y = String.from("a long string that is definitely more than 32 bytes long");
    var r = &x;
    var r2 = &x;
    var pp = &r!;
    if (true) {{ pp = &r2!; }}
    *pp = &y;
    y.push_str("grow the buffer well beyond its current capacity now");
    io.println(r.as_str());
    io.println(r2.as_str());
}}
""", "would outlive `y`"),
})

REJECTED.update({
    # Review of plan C20ap: in a loop `pp`'s origins describe only the first
    # pass; a later `pp = &r2!` makes the next `*pp = &y` write `r2`.
    "reference_slot_write_in_loop_after_pointer_rebind": (f"""import std.io;
fn main() void {{
    const x = String.from("x");
    var r2 = &x;
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var r = &x;
        var pp = &r!;
        for i: 0..2 {{
            *pp = &y;
            pp = &r2!;
        }}
    }}
    io.println(r2.as_str());
}}
""", "borrows owner `x`"),
    "reference_slot_write_in_loop_then_move": (f"""import std.io;
fn take(s: String) void {{ io.println(s.as_str()); }}
fn main() void {{
    const x = String.from("x");
    const y = String.from("a long string that is definitely more than 32 bytes long");
    var r2 = &x;
    if (true) {{
        var r = &x;
        var pp = &r!;
        for i: 0..2 {{
            *pp = &y;
            pp = &r2!;
        }}
    }}
    take(y);
    io.println(r2.as_str());
}}
""", "borrows owner `x`"),
    "conditional_reference_slot_write_in_loop": (f"""import std.io;
fn take(s: String) void {{ io.println(s.as_str()); }}
fn main() void {{
    const x = String.from("x");
    const y = String.from("a long string that is definitely more than 32 bytes long");
    var r2 = &x;
    if (true) {{
        var r = &x;
        var pp = &r!;
        for i: 0..2 {{
            if (i == 1) {{ *pp = &y; }}
            pp = &r2!;
        }}
    }}
    take(y);
    io.println(r2.as_str());
}}
""", "borrows owner `x`"),
    "reference_slot_write_through_copied_pointer_in_loop": (f"""import std.io;
fn take(s: String) void {{ io.println(s.as_str()); }}
fn main() void {{
    const x = String.from("x");
    const y = String.from("a long string that is definitely more than 32 bytes long");
    var r2 = &x;
    if (true) {{
        var r = &x;
        var q = &r!;
        for i: 0..2 {{
            const pp = q;
            *pp = &y;
            q = &r2!;
        }}
    }}
    take(y);
    io.println(r2.as_str());
}}
""", "borrows owner `x`"),
})

REJECTED.update({
    # Review of plan C20ap, round 2: without the rebinding a write through a
    # merged or looped `pp` keeps the conservative check.
    "parameter_stored_through_merged_reference_slot": (f"""import std.io;
fn f(a: &String!, c: bool) void {{
    const x = String.from("x");
    var r = &x;
    var r2 = &x;
    var pp = &r!;
    if (c) {{ pp = &r2!; }}
    *pp = a;
    const s = r.as_str();
    a.push_str("grow the buffer well beyond its current capacity now, really grow it a lot");
    io.println(s);
}}
fn main() void {{
    var y = String.from("a long string that is definitely more than 32 bytes long");
    f(&y!, false);
}}
""", "borrows owner `x`"),
    "parameter_stored_through_reference_slot_in_loop": (f"""import std.io;
fn f(a: &String!) void {{
    const x = String.from("x");
    var r = &x;
    const pp = &r!;
    for i: 0..1 {{
        *pp = a;
    }}
    const s = r.as_str();
    a.push_str("grow the buffer well beyond its current capacity now, really grow it a lot");
    io.println(s);
}}
fn main() void {{
    var y = String.from("a long string that is definitely more than 32 bytes long");
    f(&y!);
}}
""", "borrows owner `x`"),
})

VALID.update({
    # Plan C20ao: a reference read out of `Some(&r)` (`Some(pp): *pp`)
    # keeps what `r` refers to, not `r`, locally and through a call.
    "reference_read_from_optional_slot_releases_variable": (f"""import std.io;
fn main() void {{
    const x = String.from("x");
    const y = String.from("y");
    const z = String.from("z");
    var r = &x;
    const o: Option[&&String] = Option.Some(&r);
    const q: &String = match o {{ Some(pp): *pp, None: &z }};
    r = &y;
    io.println(q.as_str());
    io.println(r.as_str());
}}
""", "x\ny\n"),
    "returned_deref_of_payload_binding_releases_variable": (f"""import std.io;
fn first(o: Option[&&String], d: &String) &String {{ ret match o {{ Some(pp): *pp, None: d }}; }}
fn main() void {{
    const x = String.from("x");
    const y = String.from("y");
    const z = String.from("z");
    var r = &x;
    const q = first(Option.Some(&r), &z);
    r = &y;
    io.println(q.as_str());
    io.println(r.as_str());
}}
""", "x\ny\n"),
})

REJECTED.update({
    "returned_deref_of_payload_binding_keeps_referent": (f"""import std.io;
fn first(o: Option[&&String], d: &String) &String {{ ret match o {{ Some(pp): *pp, None: d }}; }}
fn main() void {{
    var x = String.from("a long string that is definitely more than 32 bytes long");
    const z = String.from("z");
    var r = &x;
    const q = first(Option.Some(&r), &z);
    x.push_str("grow the buffer well beyond its current capacity now");
    io.println(q.as_str());
}}
""", "while it is shared-borrowed"),
    "returned_deref_of_local_payload_binding": (f"""import std.io;
fn first(d: &String) &String {{ const s = String.from("local string that is long enough to be on the heap"); const l = &s; const w: Option[&&String] = Option.Some(&l); const rw = &w; ret match rw {{ Some(pp): *pp, None: d }}; }}
fn main() void {{
    const z = String.from("z");
    io.println(first(&z).as_str());
}}
""", "does not outlive this function"),
    "returned_deref_of_rebound_local_payload_binding": (f"""import std.io;
fn first(o: Option[&&String], d: &String) &String {{
    const s = String.from("local string that is long enough to be on the heap");
    const l = &s;
    var w = o;
    w = Option.Some(&l);
    const rw = &w;
    ret match rw {{ Some(pp): *pp, None: d }};
}}
fn main() void {{
    const z = String.from("z");
    io.println(first(Option.None, &z).as_str());
}}
""", "does not outlive this function"),
})

VALID.update({
    # C18 re-audit 2026-12-22: a call storing through `&r!` into a
    # reference variable `r` rebinds it when the stored value lives long
    # enough.
    "call_stores_into_reference_slot": (f"""import std.io;
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
fn main() void {{
    const x = String.from("x");
    const y = String.from("y");
    var r = &x;
    set(&r!, &y);
    io.println(r.as_str());
}}
""", "y\n"),
})

REJECTED.update({
    "call_stores_inner_owner_into_reference_slot": (f"""import std.io;
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        set(&r!, &y);
    }}
    io.println(r.as_str());
}}
""", "which would outlive it"),
    "generic_call_stores_into_reference_slot": (f"""import std.io;
fn set[T](p: &T!, v: T) void {{ *p = v; }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        set(&r!, &y);
    }}
    io.println(r.as_str());
}}
""", "which would outlive it"),
    "call_stored_reference_slot_keeps_referent": (f"""import std.io;
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
fn main() void {{
    const x = String.from("x");
    var y = String.from("a long string that is definitely more than 32 bytes long");
    var r = &x;
    set(&r!, &y);
    y.push_str("grow the buffer well beyond its current capacity now");
    io.println(r.as_str());
}}
""", "while it is shared-borrowed"),
    "fn_value_call_stores_into_reference_slot": (f"""import std.io;
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    const f: fn(&RS!, &String) void = set;
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        f(&r!, &y);
    }}
    io.println(r.as_str());
}}
""", "which would outlive it"),
    "generic_swap_of_reference_slots": (f"""import std.io;
fn swap[T: Copy](a: &T!, b: &T!) void {{ const t: T = *a; *a = *b; *b = t; }}
fn main() void {{
    const x = String.from("x");
    var r1 = &x;
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var r2 = &y;
        swap(&r1!, &r2!);
    }}
    io.println(r1.as_str());
}}
""", "which would outlive it"),
    "call_stores_local_into_returned_reference_slot": (f"""import std.io;
fn set[T](p: &T!, v: T) void {{ *p = v; }}
fn outer(r: &String) &String {{
    var q = r;
    const y = String.from("a long string that is definitely more than 32 bytes long");
    set(&q!, &y);
    ret q;
}}
fn main() void {{
    const x = String.from("x");
    io.println(outer(&x).as_str());
}}
""", "which would outlive it"),
    "call_stores_loop_owner_into_reference_slot": (f"""import std.io;
fn set[T](p: &T!, v: T) void {{ *p = v; }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    var keep: Array[i32] = Array.new();
    for i: 0..2 {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        io.println(r.as_str());
        set(&r!, &y);
    }}
}}
""", "which would outlive it"),
    "call_stored_reference_slot_keeps_moved_owner": (f"""import std.io;
fn set[T](p: &T!, v: T) void {{ *p = v; }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    var y = String.from("a long string that is definitely more than 32 bytes long");
    set(&r!, &y);
    const moved = y;
    io.println(r.as_str());
}}
""", "while it is shared-borrowed"),
})

REJECTED.update({
    # Review of the C18 fix: a capability to `r`'s slot carried by a
    # computed argument.
    "reference_slot_through_identity_call": (f"""import std.io;
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
fn id(p: &RS!) &RS! {{ ret p; }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        set(id(&r!), &y);
    }}
    io.println(r.as_str());
}}
""", "which would outlive it"),
    "reference_slot_through_generic_identity_call": (f"""import std.io;
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
fn idg[T](p: T) T {{ ret p; }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        set(idg(&r!), &y);
    }}
    io.println(r.as_str());
}}
""", "which would outlive it"),
    "reference_slot_through_if_expression": (f"""import std.io;
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    var r2 = &x;
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        set(if (true) {{ &r! }} else {{ &r2! }}, &y);
    }}
    io.println(r.as_str());
}}
""", "which would outlive it"),
    "reference_slot_through_struct_argument": (f"""import std.io;
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
struct W {{ p: &RS! }}
fn setw(w: W, v: &String) void {{ *w.p = v; }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        setw(W {{ p: &r! }}, &y);
    }}
    io.println(r.as_str());
}}
""", "which would outlive it"),
})

REJECTED.update({
    # Review of the C18 fix, round 3: a local capability `pp = &sv!` to a
    # `str` slot holding only a literal, passed as a plain argument.
    "str_slot_capability_variable_stores_inner_view": (f"""import std.io;
fn setv(p: &str!, v: str) void {{ *p = v; }}
fn main() void {{
    var sv: str = "lit";
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        const pp = &sv!;
        setv(pp, y.as_str());
    }}
    io.println(sv);
}}
""", "which would outlive it"),
})

REJECTED.update({
    # Review of the C18 fix, round 4: a slot capability rebound later in a
    # loop body.
    "slot_capability_rebound_in_loop": (f"""import std.io;
fn setv(p: &str!, v: str) void {{ *p = v; }}
fn main() void {{
    var sv: str = "lit";
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var sv2: str = "lit2";
        var pp = &sv2!;
        for i: 0..2 {{
            setv(pp, y.as_str());
            pp = &sv!;
        }}
    }}
    io.println(sv);
}}
""", "which would outlive it"),
    "copied_slot_capability_rebound_in_loop": (f"""import std.io;
fn setv(p: &str!, v: str) void {{ *p = v; }}
fn main() void {{
    var sv: str = "lit";
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var sv2: str = "lit2";
        var pp = &sv2!;
        for i: 0..2 {{
            const q = pp; setv(q, y.as_str());
            pp = &sv!;
        }}
    }}
    io.println(sv);
}}
""", "which would outlive it"),
})

REJECTED.update({
    # C18 re-audit 2026-12-22, round 5 (pre-existing): a value rebound later
    # in a loop body reaches an outer holder only on the next pass; the
    # later passes now run to a fixed point and keep "outlive" errors.
    "loop_push_of_value_rebound_later": (f"""import std.io;
fn main() void {{
    var out: Array[str] = Array.new();
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var v: str = "lit2";
        for i: 0..2 {{
            out.push(v);
            v = y.as_str();
        }}
    }}
    io.println(out[1]);
}}
""", "unavailable owner `y`"),
    "loop_method_store_of_value_rebound_later": (f"""import std.io;
struct B {{ a: Array[str] }}
impl B {{ fn add(self: &B!, v: str) void {{ self.a.push(v); }} }}
fn main() void {{
    var b = B {{ a: Array.new() }};
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var v: str = "lit2";
        for i: 0..2 {{
            b.add(v);
            v = y.as_str();
        }}
    }}
    io.println(b.a[1]);
}}
""", "unavailable owner `y`"),
    "nested_loop_push_of_value_rebound_later": (f"""import std.io;
fn main() void {{
    var out: Array[str] = Array.new();
    for i: 0..2 {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var v: str = "lit";
        for j: 0..2 {{
            out.push(v);
            v = y.as_str();
        }}
    }}
    io.println(out[3]);
}}
""", "unavailable owner `y`"),
    "loop_call_store_of_value_rebound_later": (f"""import std.io;
fn push(a: &Array[str]!, v: str) void {{ a.push(v); }}
fn main() void {{
    var out: Array[str] = Array.new();
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var v: str = "lit2";
        for i: 0..2 {{
            push(&out!, v);
            v = y.as_str();
        }}
    }}
    io.println(out[1]);
}}
""", "unavailable owner `y`"),
    "loop_slot_store_of_value_rebound_later": (f"""import std.io;
fn setv(p: &str!, v: str) void {{ *p = v; }}
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
fn main() void {{
    var sv: str = "lit";
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var v: str = "lit2";
        for i: 0..2 {{
            setv(&sv!, v);
            v = y.as_str();
        }}
    }}
    io.println(sv);
}}
""", "which would outlive it"),
    "loop_reference_slot_store_of_value_rebound_later": (f"""import std.io;
fn setv(p: &str!, v: str) void {{ *p = v; }}
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
fn main() void {{
    const x = String.from("x");
    var r = &x;
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var v = &x;
        for i: 0..2 {{
            set(&r!, v);
            v = &y;
        }}
    }}
    io.println(r.as_str());
}}
""", "which would outlive it"),
    "each_loop_slot_store_of_value_rebound_later": (f"""import std.io;
fn setv(p: &str!, v: str) void {{ *p = v; }}
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
fn main() void {{
    var sv: str = "lit";
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var v: str = "lit2";
        const arr = [1, 2];
        for k : arr {{
            setv(&sv!, v);
            v = y.as_str();
        }}
    }}
    io.println(sv);
}}
""", "which would outlive it"),
    "loop_local_capability_store_of_value_rebound_later": (f"""import std.io;
fn setv(p: &str!, v: str) void {{ *p = v; }}
type RS = &String;
fn set(p: &RS!, v: &String) void {{ *p = v; }}
fn main() void {{
    var sv: str = "lit";
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var v: str = "lit2";
        for i: 0..2 {{
            const pp = &sv!; *pp = v;
            v = y.as_str();
        }}
    }}
    io.println(sv);
}}
""", "would outlive `y`"),
})

VALID.update({
    "loop_push_of_value_rebound_later_with_outer_owner": (f"""import std.io;
fn main() void {{
    const y = String.from("a long string that is definitely more than 32 bytes long");
    var out: Array[str] = Array.new();
    var v: str = "lit";
    for i: 0..2 {{
        out.push(v);
        v = y.as_str();
    }}
    io.println(out[1]);
}}
""", "a long string that is definitely more than 32 bytes long\n"),
})
REJECTED.update({
    "loop_push_through_three_pass_chain": (f"""import std.io;
fn main() void {{
    var out: Array[str] = Array.new();
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        var v1: str = "a";
        var v2: str = "b";
        for i: 0..3 {{
            out.push(v2);
            v2 = v1;
            v1 = y.as_str();
        }}
    }}
    io.println(out[2]);
}}
""", "unavailable owner `y`"),
})

REJECTED.update({
    # Review of the loop fixed point: the rebound value copies a view that
    # existed before the loop (no fresh loan).
    "loop_push_of_preexisting_view_rebound_later": (f"""import std.io;
fn main() void {{
    var out: Array[str] = Array.new();
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        const w = y.as_str();
        var v: str = "lit";
        for i: 0..2 {{
            out.push(v);
            v = w;
        }}
    }}
    io.println(out[1]);
}}
""", "unavailable owner `y`"),
    "loop_chain_of_preexisting_view": (f"""import std.io;
fn main() void {{
    var out: Array[str] = Array.new();
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        const w = y.as_str();
        var v: str = "lit";
        var u: str = "lit";
        for i: 0..3 {{
            out.push(v);
            v = u;
            u = w;
        }}
    }}
    io.println(out[2]);
}}
""", "unavailable owner `y`"),
    "loop_call_copy_of_preexisting_view": (f"""import std.io;
fn idv(s: str) str {{ ret s; }}
fn main() void {{
    var out: Array[str] = Array.new();
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        const w = y.as_str();
        var v: str = "lit";
        for i: 0..2 {{
            out.push(v);
            v = idv(w);
        }}
    }}
    io.println(out[1]);
}}
""", "unavailable owner `y`"),
    "loop_method_holder_of_preexisting_view": (f"""import std.io;
struct B {{ a: Array[str] }}
impl B {{ fn add(self: &B!, v: str) void {{ self.a.push(v); }} }}
fn main() void {{
    var b = B {{ a: Array.new() }};
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        const w = y.as_str();
        var v: str = "lit";
        for i: 0..2 {{
            b.add(v);
            v = w;
        }}
    }}
    io.println(b.a[1]);
}}
""", "unavailable owner `y`"),
    "loop_continue_path_of_preexisting_view": (f"""import std.io;
fn main() void {{
    var out: Array[str] = Array.new();
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        const w = y.as_str();
        var v: str = "lit";
        for i: 0..2 {{
            if (i == 0) {{ v = w; continue; }}
            out.push(v);
        }}
    }}
    io.println(out[0]);
}}
""", "unavailable owner `y`"),
    "owner_mutated_after_loop_of_preexisting_view": (f"""import std.io;
fn main() void {{
    var y = String.from("a long string that is definitely more than 32 bytes long");
    var out: Array[str] = Array.new();
    if (true) {{
        const w = y.as_str();
        var v: str = "lit";
        for i: 0..2 {{
            out.push(v);
            v = w;
        }}
    }}
    y.push_str("grow the buffer well beyond its current capacity now please");
    io.println(out[1]);
}}
""", "while it is shared-borrowed"),
})

REJECTED.update({
    # Fresh C18 re-audit 2026-12-22 (pre-existing): a `break`/`continue`
    # inside an `if` followed by a reassignment ended the loan before the
    # exit path saved its state.
    "break_path_keeps_view_killed_later_in_body": (f"""import std.io;
fn main() i32 {{ var s = String.from("a long string that is definitely more than 32 bytes long"); var v: str = "";
  for i: 0..2 {{ v = s.as_str(); if (i == 0) {{ break; }} v = ""; }}
  s.push_str("a long string that is definitely more than 32 bytes long"); io.println(v); ret 0; }}
""", "while it is shared-borrowed"),
    "continue_path_keeps_view_killed_later_in_body": (f"""import std.io;
fn main() i32 {{ var s = String.from("a long string that is definitely more than 32 bytes long"); var v: str = ""; var d: str = "";
  for i: 0..2 {{ d = v; if (i == 0) {{ v = s.as_str(); continue; }} v = ""; }}
  s.push_str("a long string that is definitely more than 32 bytes long"); io.println(d); ret 0; }}
""", "while it is shared-borrowed"),
    "continue_path_view_used_next_iteration": (f"""import std.io;
fn main() i32 {{ var s = String.from("a long string that is definitely more than 32 bytes long"); var v: str = "";
  for i: 0..3 {{ if (i == 1) {{ s.push_str("a long string that is definitely more than 32 bytes long"); io.println(v); }} v = s.as_str(); if (i == 0) {{ continue; }} v = ""; }}
  ret 0; }}
""", "while it is shared-borrowed"),
    "break_path_keeps_closure_killed_later_in_body": (f"""import std.io;
fn z() void {{ }}
fn main() i32 {{ var s = String.from("a long string that is definitely more than 32 bytes long"); var c: fn() void = z;
  for i: 0..2 {{ const v = s.as_str(); c = || io.println(v); if (i == 0) {{ break; }} c = z; }}
  s.push_str("a long string that is definitely more than 32 bytes long"); c(); ret 0; }}
""", "while it is shared-borrowed"),
    "break_path_keeps_exclusive_reference_killed_later": (f"""import std.io;
fn main() i32 {{ var s = String.from("a long string that is definitely more than 32 bytes long"); var t = String.from("q"); var r: &String! = &t!;
  for i: 0..2 {{ r = &s!; if (i == 0) {{ break; }} r = &t!; }}
  const v = s.as_str(); r.push_str("a long string that is definitely more than 32 bytes long"); r.push_str("a long string that is definitely more than 32 bytes long"); io.println(v); ret 0; }}
""", "while it is exclusively borrowed"),
    "break_path_keeps_shared_reference_killed_later": (f"""import std.io;
fn main() i32 {{ var s = String.from("a long string that is definitely more than 32 bytes long"); var t = String.from("q"); var r: &String = &t;
  for i: 0..2 {{ r = &s; if (i == 0) {{ break; }} r = &t; }}
  s.push_str("a long string that is definitely more than 32 bytes long"); io.println(r.as_str()); ret 0; }}
""", "while it is shared-borrowed"),
    "nested_break_path_keeps_view_killed_later": (f"""import std.io;
fn main() i32 {{ var s = String.from("a long string that is definitely more than 32 bytes long"); var v: str = "";
  for j: 0..1 {{ for i: 0..2 {{ v = s.as_str(); if (i == 0) {{ break; }} v = ""; }} }}
  s.push_str("a long string that is definitely more than 32 bytes long"); io.println(v); ret 0; }}
""", "while it is shared-borrowed"),
})

VALID.update({
    # Plan C20f: a call whose arguments and result hold no view by their
    # checked types (`v.push(b.len())`, `Array.new()`) keeps the summary exact.
    "view_free_std_calls_keep_summary_exact": (f"""import std.io;
fn pick(a: &String, b: &String) &String {{
    var v: Array[usize] = Array.new();
    v.push(b.len());
    v.push(a.len());
    ret a;
}}
fn main() void {{
    const x = String.from("x");
    var y = String.from("y");
    const r = pick(&x, &y);
    y.push_str("z");
    io.println(r.as_str());
    io.println(y.as_str());
}}
""", "x\nyz\n"),
})
REJECTED.update({
    "view_free_std_calls_still_return_parameter": (f"""import std.io;
fn pick(a: &String, b: &String) &String {{
    var v: Array[usize] = Array.new();
    v.push(b.len());
    ret b;
}}
fn main() void {{
    const x = String.from("x");
    var y = String.from("a long string that is definitely more than 32 bytes long");
    const r = pick(&x, &y);
    y.push_str("a long string that is definitely more than 32 bytes long");
    io.println(r.as_str());
}}
""", "while it is shared-borrowed"),
    "view_free_std_calls_still_store_parameter": (f"""import std.io;
fn keep(out: &Array[str]!, b: &String) void {{
    var v: Array[usize] = Array.new();
    v.push(b.len());
    out.push(b.as_str());
}}
fn main() void {{
    var out: Array[str] = Array.new();
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        keep(&out!, &y);
    }}
    io.println(out[0]);
}}
""", "unavailable owner `y`"),
})

REJECTED.update({
    # Review of C20f: a receiver passed to a method whose first parameter
    # is not named `self` is still an argument whose type is checked.
    "legacy_receiver_holding_views_keeps_summary_conservative": (f"""import std.io;
struct H {{ names: Array[str], }}
impl H {{
    fn touch(h: &H!, n: usize) void {{ const v: Array[str] = Array.new(); }}
    fn touch2(self: &H!, n: usize) void {{ const v: Array[str] = Array.new(); }}
}}
fn pick(a: &String, b: &String, h: H) &String {{
    var x = h;
    x.touch(b.len());
    ret a;
}}
fn pick2(a: &String, b: &String, h: H) &String {{
    var x = h;
    x.touch2(b.len());
    ret a;
}}
fn main() void {{
    const x = String.from("x");
    var y = String.from("y");
    const r = pick(&x, &y, H {{ names: Array.new() }});
    y.push_str("z");
    io.println(r.as_str());
    const r2 = pick2(&x, &y, H {{ names: Array.new() }});
    y.push_str("z");
    io.println(r2.as_str());
}}
""", "while it is shared-borrowed"),
    "legacy_receiver_unsafe_store_keeps_summary_conservative": (f"""import std.io;
import std.core;
struct Slot {{ s: str, }}
struct H {{ names: Array[Slot], }}
impl H {{
    fn leaf(h: &H!, s: str) void {{
        var tmp: Array[Slot] = Array.new();
        tmp.push(Slot {{ s: s }});
        unsafe {{
            const base: *u8! = h.names.as_ptr() as *u8!;
            core.memcpy(base, tmp.as_ptr() as *u8, size_of[Slot]());
        }}
    }}
}}
struct W {{ h: H, }}
fn wrap(w: &W!, s: str) void {{
    w.h.leaf(s);
}}
fn main() void {{
    var w = W {{ h: H {{ names: Array.new() }} }};
    w.h.names.push(Slot {{ s: "static" }});
    if (true) {{
        const y = String.from("a long string that is definitely more than 32 bytes long");
        wrap(&w!, y.as_str());
    }}
    const z = String.from("another long string that will reuse the freed buffer...");
    io.println(w.h.names.get_ref(0).s);
    io.println(z.as_str());
}}
""", "unavailable owner `y`"),
})

VALID.update({
    # Found while reviewing plan C20h (pre-existing): a closure capturing a
    # `match` binding of a `Copy` aggregate shared the scrutinee's storage
    # shell, which the match freed while the escaping closure still read it.
    "closure_captures_copy_enum_binding_of_temporary": (f"""import std.io;
@derive(Copy)
struct P {{ v: i64, w: i64 }}
fn mkp() P {{ ret P {{ v: 5, w: 1 }}; }}
fn wi(n: Option[i64]) i64 {{ ret n.unwrap(); }}
fn mk() Option[i64] {{ ret Some(5); }}
fn main() void {{ const f: fn() i64 = match mk() {{ a: || wi(a), }}; io.println("{{f()}}"); }}
""", "5\n"),
    "closure_captures_copy_struct_binding_of_temporary": (f"""import std.io;
@derive(Copy)
struct P {{ v: i64, w: i64 }}
fn mkp() P {{ ret P {{ v: 5, w: 1 }}; }}
fn wi(n: Option[i64]) i64 {{ ret n.unwrap(); }}
fn mk() Option[i64] {{ ret Some(5); }}
fn main() void {{ const f: fn() i64 = match mkp() {{ a: || a.v, }}; io.println("{{f()}}"); }}
""", "5\n"),
    "returned_closure_captures_copy_enum_binding": (f"""import std.io;
@derive(Copy)
struct P {{ v: i64, w: i64 }}
fn mkp() P {{ ret P {{ v: 5, w: 1 }}; }}
fn wi(n: Option[i64]) i64 {{ ret n.unwrap(); }}
fn mk() Option[i64] {{ ret Some(5); }}
fn g() fn() i64 {{ ret match mk() {{ a: || wi(a), }}; }}
fn main() void {{ const f = g(); io.println("{{f()}}"); }}
""", "5\n"),
    "closure_captures_copy_binding_of_inner_local": (f"""import std.io;
@derive(Copy)
struct P {{ v: i64, w: i64 }}
fn mkp() P {{ ret P {{ v: 5, w: 1 }}; }}
fn wi(n: Option[i64]) i64 {{ ret n.unwrap(); }}
fn mk() Option[i64] {{ ret Some(5); }}
fn main() void {{
    var f: fn() i64 = || 0;
    if (true) {{
        const p = mkp();
        f = match p {{ a: || a.v + a.w, }};
    }}
    io.println("{{f()}}");
}}
""", "6\n"),
    # Review of C20dy: a closure nested in a closure body shared the outer
    # environment's copy of a `Copy` capture, freed by the outer drop glue.
    "nested_closure_copies_copy_capture_of_binding": (f"""import std.io;
@derive(Copy)
struct P {{ v: i64, w: i64 }}
fn mkp() P {{ ret P {{ v: 5, w: 1 }}; }}
fn wi(n: Option[i64]) i64 {{ ret n.unwrap(); }}
fn mk() Option[i64] {{ ret Some(5); }}
fn h() fn() i64 {{ const f: fn() fn() i64 = match mkp() {{ a: || || a.v, }}; ret f(); }}
fn main() void {{ const g = h(); io.println("{{g()}}"); }}
""", "5\n"),
    "nested_closure_copies_copy_capture_of_local": (f"""import std.io;
@derive(Copy)
struct P {{ v: i64, w: i64 }}
fn mkp() P {{ ret P {{ v: 5, w: 1 }}; }}
fn wi(n: Option[i64]) i64 {{ ret n.unwrap(); }}
fn mk() Option[i64] {{ ret Some(5); }}
fn h() fn() i64 {{ const p = mkp(); const f: fn() fn() i64 = || || p.v; ret f(); }}
fn main() void {{ const g = h(); io.println("{{g()}}"); }}
""", "5\n"),
    "nested_closure_copies_copy_enum_capture": (f"""import std.io;
@derive(Copy)
struct P {{ v: i64, w: i64 }}
fn mkp() P {{ ret P {{ v: 5, w: 1 }}; }}
fn wi(n: Option[i64]) i64 {{ ret n.unwrap(); }}
fn mk() Option[i64] {{ ret Some(5); }}
fn h() fn() i64 {{ const f: fn() fn() i64 = match mk() {{ a: || || wi(a), }}; ret f(); }}
fn main() void {{ const g = h(); io.println("{{g()}}"); }}
""", "5\n"),
    # A unit variant scrutinee of a `Copy` enum is freed after the match;
    # its binding and captures copy it (review of C20h, round 3).
    "copy_unit_variant_scrutinee_bound_and_captured": (f"""import std.io;
@derive(Copy)
enum E {{ A, B(i64) }}
fn we(e: E, n: i64) i64 {{ ret n; }}
fn main() void {{
    const x: E = match E.A {{ a: a, }};
    const f: fn() i64 = match E.A {{ a: || we(a, 4), }};
    const y = match x {{ E.A: 1, _: 2, }};
    io.println("{{y}} {{f()}}");
}}
""", "1 4\n"),
    # A `qo` argument that never returns leaves the spawn unreachable, as
    # in an ordinary call (review of C20h, round 4).
    "qo_argument_that_panics_in_untaken_branch": (f"""import std.io;
fn k() i64 {{ ret 6; }}
fn apply(a: i64, b: i64) i64 {{ ret b; }}
fn main() void {{
    if (k() > 100) {{
        const q = qo apply(panic("y"), k());
        io.println("{{q.join().unwrap()}}");
    }}
    io.println("ok");
}}
""", "ok\n"),
    # Plan C20bi (asks.txt В55 -> А): an assignment arm has type `void`;
    # the target keeps the assigned value after a discarded `match`.
    "assignment_arms_keep_their_targets": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn k() i64 {{ ret 1; }}
struct S {{ s: String }}
fn set(r: &String!) void {{ match k() {{ 1: *r = mk(1), _: *r = mk(2), }}; }}
fn main() void {{
    var x = mk(0);
    match k() > 0 {{ true: x = mk(1), _: x = mk(2), }};
    var p = S {{ s: mk(0) }};
    match k() {{ 2: p.s = mk(1), _: p.s = mk(2), }};
    var a: [String; 2] = [mk(0), mk(5)];
    match k() {{ 1: a[0] = mk(3), _: a[1] = mk(4), }};
    var y = mk(0);
    for i: 0..3 {{ match i {{ 0: y = mk(1), _: y += "+", }}; }}
    var z = mk(0);
    set(&z!);
    io.println("{{x}} {{p.s}} {{a[0]}} {{y}} {{z}}");
}}
""", "v1 v2 v3 v1++ v1\n"),
    # Every arm of a match that always runs one assigns the moved owner
    # again: it is valid after the match, as after an `if`/`else`.
    "assignment_arms_reinitialize_a_moved_owner": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn k() i64 {{ ret 1; }}
fn take(s: String) void {{ }}
struct S {{ s: String }}
enum E {{ A, B }}
fn ke() E {{ ret E.B; }}
fn main() void {{
    var x = mk(0);
    take(x);
    match k() > 0 {{ true: x = mk(1), false: x = mk(2), }};
    var y = mk(0);
    take(y);
    match ke() {{ E.A: y = mk(3), E.B: y = mk(4), }};
    var p = S {{ s: mk(0) }};
    take(p.s);
    match k() {{ 1: p.s = mk(5), _: p.s = mk(6), }};
    io.println("{{x}} {{y}} {{p.s}}");
}}
""", "v1 v4 v5\n"),
    # Plan C20ea: a `void` parameter takes one register in every call ABI
    # (a direct caller passed none and shifted the later arguments), `void`
    # is Copy, and a zero-sized container element has no storage (it was
    # stored as a word past the allocation).
    "void_arguments_and_zero_sized_elements": (f"""import std.io;
fn noop() void {{ }}
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn two(a: void, b: i64) i64 {{ ret b; }}
fn twos(a: void, b: String) usize {{ ret b.len(); }}
fn gtwo[T](a: T, b: i64) i64 {{ ret b; }}
fn named(a: void, b: i64, c: i64) i64 {{ ret b * 10 + c; }}
fn main() void {{
    const v = noop();
    const f: fn(void, i64) i64 = two;
    const s = mk(7);
    const cl = || two(v, s.len() as i64);
    const n = named(noop(), c=2, b=4);
    io.println("{{two(noop(), 42)}} {{twos(noop(), mk(77777))}} {{gtwo(noop(), 43)}} {{f(noop(), 44)}} {{two(v, 1)}} {{two(v, 2)}} {{cl()}} {{cl()}} {{n}}");
    var a: Array[void] = Array.new();
    for i: 0..20 {{ a.push(noop()); }}
    const x = a.get(3);
    var o: Array[Option[void]] = Array.new();
    o.push(Some(noop()));
    o.push(None);
    const b: Box[void] = Box.new(noop());
    var w: Array[i64] = Array.new();
    for i: 0..9 {{ w.push(i * 3); }}
    for i: 0..20 {{ a.set(i as usize, noop()); }}
    for i: 0..5 {{ const r = a.remove(0); }}
    var t: Array[[void; 3]] = Array.new();
    for i: 0..20 {{ t.push([noop(), noop(), noop()]); }}
    t.set(17, [noop(), noop(), noop()]);
    const u = t.remove(16);
    var q: Array[String] = Array.new();
    for i: 0..5 {{ q.push(mk(i)); }}
    q.set(2, mk(9));
    const removed = q.remove(1);
    unsafe {{
        const p: *u8 = core.malloc(8);
        *(p as *void!) = noop();
        const z: void = *(p as *void);
        core.free(p);
    }}
    var e: Array[[String; 0]] = Array.new();
    for i: 0..6 {{ e.push([]); }}
    io.println("{{a.len()}} {{o.len()}} {{w.get(4)}} {{t.len()}} {{q.get_ref(1)}} {{removed}} {{q.len()}} {{e.len()}}");
}}
""", "42 6 43 44 1 2 2 2 42\n15 2 12 19 v9 v1 4 6\n"),
    # Plan C20eb: a trait method called through `dyn` owns its by-value
    # owned arguments; the caller's pending owner (a temporary, a moved
    # local, a `Copy` shell) was destroyed a second time.
    "dyn_method_calls_take_owned_arguments_once": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn noop() void {{ }}
@derive(Copy)
struct P {{ x: i64, y: i64 }}
trait T {{
    fn m(self: &Self, b: String) usize;
    fn two(self: &Self, a: void, b: String, c: i64) usize;
    fn opt(self: &Self, o: Option[i64], p: P) i64;
    fn arr(self: &Self, a: [String; 2]) usize;
    fn view(self: &Self, s: str, r: &String) usize;
    fn mutate(self: &Self!, b: String) void;
}}
struct S {{ n: i64, last: String }}
impl T for S {{
    fn m(self: &S, b: String) usize {{ ret b.len(); }}
    fn two(self: &S, a: void, b: String, c: i64) usize {{ ret b.len() + c as usize; }}
    fn opt(self: &S, o: Option[i64], p: P) i64 {{ ret o.unwrap_or(0) + p.x + p.y; }}
    fn arr(self: &S, a: [String; 2]) usize {{ ret a[0].len() + a[1].len(); }}
    fn view(self: &S, s: str, r: &String) usize {{ ret s.len() + r.len(); }}
    fn mutate(self: &S!, b: String) void {{ self.last = b; }}
}}
fn through(d: &dyn T) usize {{ ret d.m(mk(77)); }}
fn mkd() dyn T {{ ret S {{ n: 1, last: mk(0) }}; }}
fn main() void {{
    const s = S {{ n: 1, last: mk(0) }};
    var d: dyn T = S {{ n: 1, last: mk(0) }};
    const x = mk(123);
    const p = P {{ x: 1, y: 2 }};
    const o: Option[i64] = Some(4);
    const v = mk(333);
    io.println("{{through(&s)}} {{d.m(x)}} {{d.two(noop(), mk(5555), 3)}} {{d.opt(o, p)}} {{d.opt(Some(5), P {{ x: 3, y: 4 }})}} {{p.x}}");
    io.println("{{d.arr([mk(1), mk(22)])}} {{d.view(v.as_str(), &v)}} {{v}} {{mkd().m(mk(4444))}}");
    const r = &d!;
    r.mutate(mk(9));
    r.mutate(mk(10));
}}
""", "3 4 8 7 12 1\n5 8 v333 5\n"),
    # Plan C20dz (asks.txt В57 -> А): call arguments run in written order,
    # named ones included, in code generation, the ownership flow and the
    # borrow checker alike.
    "named_arguments_run_in_written_order": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn take(s: String) usize {{ ret s.len(); }}
fn p(n: i64) i64 {{ io.println("{{n}}"); ret n; }}
fn ps(n: i64) String {{ io.println("s{{n}}"); ret mk(n); }}
fn bump(x: &i64!) i64 {{ *x += 10; ret 0; }}
fn w(a: i64, b: i64, c: i64) i64 {{ ret a * 100 + b * 10 + c; }}
fn wo(a: String, b: String, c: String) usize {{ ret a.len() + b.len() * 10 + c.len() * 100; }}
fn two(b: usize, c: usize) usize {{ ret b + c; }}
fn rd(b: i64, c: i64) i64 {{ ret c; }}
fn v(a: usize, b: usize, ...xs: i64) usize {{ ret a * 10 + b; }}
struct S {{ n: i64 }}
impl S {{ fn m(self: &S, a: i64, b: i64, c: i64) i64 {{ ret a * 100 + b * 10 + c; }} }}
fn main() void {{
    const r1 = w(p(1), c=p(3), b=p(2));
    const r2 = wo(ps(1), c=ps(333), b=ps(22));
    const s = mk(12345);
    const r3 = two(c=s.len(), b=take(s));
    var x: i64 = 1;
    const r4 = rd(c=x, b=bump(&x!));
    const o = S {{ n: 1 }};
    const r5 = o.m(p(4), c=p(6), b=p(5));
    const t = mk(123);
    const r6 = v(b=t.len(), a=take(t));
    io.println("{{r1}} {{r2}} {{r3}} {{r4}} {{r5}} {{r6}} {{x}}");
}}
""", "1\n3\n2\ns1\ns333\ns22\n4\n6\n5\n123 432 12 1 456 44 11\n"),
    # Review of plan C20dz: variadic methods, a named variadic tail and
    # format methods evaluate named actuals in written order too.
    "named_variadic_actuals_run_in_written_order": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn take(s: String) usize {{ ret s.len(); }}
fn p(n: i64) i64 {{ io.println("{{n}}"); ret n; }}
fn sv(t: str) str {{ io.println(t); ret t; }}
fn clr(s: &String!) usize {{ s.clear(); s.push_str("zz"); ret 0; }}
fn bump(x: &i64!) i64 {{ *x += 10; ret 1; }}
fn vi(a: i64, ...xs: i64) i64 {{ ret a * 10 + xs[0]; }}
fn v(a: usize, ...xs: usize) usize {{ ret a * 10 + xs[0]; }}
fn rv(b: i64, ...xs: i64) i64 {{ ret xs[0]; }}
fn f2(first: str, ...rest: str) usize {{ ret first.len() * 10 + rest.len(); }}
struct S {{ n: i64 }}
impl S {{
    fn vm(self: &S, a: i64, b: i64, ...xs: i64) i64 {{ ret a * 10 + b; }}
    fn vt(self: &S, a: usize, b: usize, ...xs: i64) usize {{ ret a * 10 + b; }}
    fn rd(self: &S, b: i64, c: i64, ...xs: i64) i64 {{ ret c; }}
    fn vw(self: &S, a: str, b: usize, ...xs: i64) usize {{ ret b + a.len(); }}
    fn vr(self: &S, first: String, second: usize, ...xs: i64) usize {{ ret first.len() + second; }}
    fn vs(self: &S, a: usize, ...xs: usize) usize {{ ret a * 10 + xs[0]; }}
    fn log(self: &S, first: str, ...rest: str) usize {{ ret first.len(); }}
}}
struct G[T] {{ n: T }}
impl G[T] {{ fn vm(self: &G[T], a: usize, b: usize, ...xs: T) usize {{ ret a * 10 + b; }} }}
fn main() void {{
    const o = S {{ n: 1 }};
    const r1 = o.vm(b=p(2), a=p(1));
    const t1 = mk(12345);
    const r2 = o.vt(b=t1.len(), a=take(t1));
    var x: i64 = 1;
    const r3 = o.rd(c=x, b=bump(&x!));
    var s = mk(12345);
    const r4 = o.vw(b=clr(&s!), a=s.as_str());
    var owner = mk(1);
    const r5 = o.vr(second=(owner=mk(22)).len(), first=owner);
    const r6 = vi(xs=p(4), a=p(3));
    const t2 = mk(12345);
    const r7 = v(xs=t2.len(), a=take(t2));
    var y: i64 = 1;
    const r8 = rv(xs=y, b=bump(&y!));
    const t3 = mk(12345);
    const r9 = o.vs(xs=t3.len(), a=take(t3));
    const q1 = o.log(rest=sv("cc"), first=sv("d"));
    const q2 = f2(rest=sv("ee"), first=sv("fff"));
    const g: G[i64] = G {{ n: 1 }};
    const t4 = mk(123);
    const r10 = g.vm(b=t4.len(), a=take(t4));
    io.println("{{r1}} {{r2}} {{r3}} {{r4}} {{r5}} {{r6}} {{r7}} {{r8}} {{r9}} {{q1}} {{q2}} {{r10}} {{x}} {{y}}");
}}
""", "2\n1\n4\n3\ncc\nd\nee\nfff\n12 66 1 2 6 34 66 1 66 1 31 44 11 11\n"),
    # Plan C20ec: a literal format template runs where it is written: its
    # placeholders before the explicit values, and explicit values that no
    # `{}` takes are still evaluated (formatting ignores them).
    "format_values_run_in_written_order": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn p(n: i64) i64 {{ io.println("p{{n}}"); ret n; }}
fn df(t: str, ...xs: Display) usize {{ ret xs.len(); }}
fn d(t: str, ...vals: Display) void {{ io.println(t, ...vals); }}
fn take(s: String) usize {{ ret s.len(); }}
struct S {{ n: i64 }}
impl S {{ fn dm(self: &S, t: str, ...xs: Display) usize {{ ret xs.len(); }} }}
fn main() void {{
    io.println("{{p(10)}} {{}} {{p(20)}} {{}}", p(1), p(2));
    var x: String;
    const c = df("V", (x = mk(123)).as_str());
    io.println(x.as_str());
    const e = df("W {{}}", p(3), p(4));
    var s = mk(4567);
    const n = take(s);
    d(vals=(s = mk(89)).as_str(), t="lit");
    io.println(s.as_str());
    const o = S {{ n: 1 }};
    const m = o.dm("V {{p(30)}} {{}}", p(5), p(6));
    const f = format("{{p(40)}} {{}}", p(7), p(8));
    io.println("{{c}} {{e}} {{n}} {{m}} {{f}}");
}}
""", "p10\np20\np1\np2\n10 1 20 2\nv123\np3\np4\nlit\nv89\np30\np5\np6\np40\np7\np8\n1 2 5 3 40 7\n"),
    # A forwarded tail that no `{}` takes is not a value of its own.
    "format_template_ignores_forwarded_tail": (f"""import std.io;
struct S {{ n: i64 }}
impl S {{ fn dm(self: &S, t: str, ...xs: Display) usize {{ ret xs.len(); }} }}
fn f(...vals: Display) void {{
    const a = 1;
    io.println("x {{a}}", ...vals);
    io.println("tag", ...vals);
}}
fn main() void {{ f(7, "b"); }}
""", "x 1\ntag\n"),
    # C20ef: a value shown through `Display.to_string` becomes its text
    # before the next format value runs, so a later argument that changes,
    # moves or frees it (through an element, an `if` arm, `*r`, a reference
    # or a closure's capture) does not change what is shown; the text is
    # released when a later `?` leaves.
    "format_display_text_taken_before_later_values": (f"""import std.io;
@derive(Copy)
struct V {{ x: i64 }}
impl Display for V {{ fn to_string(self: &V) String {{ ret format("V{{self.x}}"); }} }}
struct W {{ s: String }}
impl Display for W {{ fn to_string(self: &W) String {{ ret format("W{{self.s}}"); }} }}
@derive(Copy)
enum E {{ A(i64, i64, i64), B }}
impl Display for E {{ fn to_string(self: &E) String {{ ret match *self {{ E.A(n, m, k): format("A{{n}},{{m}},{{k}}"), E.B: String.from("B") }}; }} }}
fn take(w: W) usize {{ ret w.s.len(); }}
fn clearw(w: &W!) usize {{ w.s = String.from("zz"); ret 0; }}
fn setfirst(a: &Array[V]!) i64 {{ a[0] = V {{ x: 42 }}; ret 0; }}
fn grow(a: &Array[V]!) i64 {{ a[0] = V {{ x: 43 }}; for i : 0..64 {{ a.push(V {{ x: 99 }}); }} ret 1; }}
fn bumpv(v: &V!) i64 {{ v.x = v.x + 1; ret v.x; }}
fn setb(e: &E!) i64 {{ *e = E.B; const t = E.A(77, 77, 77); ret 9; }}
fn df(t: str, ...xs: Display) i64 {{ io.println(t, ...xs); ret 3; }}
fn get(n: i64) Result[i64, str] {{ if (n % 2 == 0) {{ ret Err("even"); }} Ok(n) }}
fn show(n: i64) Result[usize, str] {{
    const v = V {{ x: n }};
    const w = W {{ s: String.from("abc") }};
    const t = format("{{}} {{}} {{}} {{}}", v, w, get(n)?, n);
    Ok(t.len())
}}
fn viaref(r: &V!) void {{ io.println("{{}} {{}}", r, bumpv(r)); }}
fn viaderef(r: &E!) void {{ io.println("{{}} {{}}", *r, setb(r)); }}
struct O {{ n: i64 }}
impl O {{ fn dm(self: &O, t: str, ...xs: Display) void {{ io.println(t, ...xs); }} }}
fn main() void {{
    var a: Array[V] = Array.new();
    a.push(V {{ x: 1 }});
    io.println("{{}} {{}}", a[0], setfirst(&a!));
    const c = a.len() > 0;
    io.println("{{}} {{}}", if c {{ a[0] }} else {{ V {{ x: 7 }} }}, grow(&a!));
    io.println("{{}} {{}}", a[0], a.len());
    var v = V {{ x: 1 }};
    io.println("{{}} {{}}", v, bumpv(&v!));
    const s = format("{{}} {{}}", v, bumpv(&v!));
    io.println(s.as_str());
    const r = df("{{}} {{}}", v, bumpv(&v!));
    const o = O {{ n: 1 }};
    o.dm("{{}} {{}}", v, bumpv(&v!));
    viaref(&v!);
    const w = W {{ s: String.from("abc") }};
    io.println("{{}} {{}}", w, take(w));
    var w2 = W {{ s: String.from("xy") }};
    io.println("{{}} {{}}", w2, clearw(&w2!));
    io.println("{{}}", w2);
    var e: E = E.A(5, 6, 7);
    viaderef(&e!);
    var e2: E = E.A(1, 2, 3);
    const f = || df("{{}} {{}}", e2, setb(&e2!));
    const q = f();
    io.println("{{}} {{}}", e, e2);
    var failures = 0;
    for i : 0..200 {{ if (show(i as i64).is_err()) {{ failures += 1; }} }}
    io.println("failures {{failures}}");
}}
""", "V1 0\nV42 1\nV43 65\nV1 2\nV2 3\nV3 4\nV4 5\nV5 6\nWabc 3\nWxy 0\nWzz\nA5,6,7 9\nA1,2,3 9\nB B\nfailures 100\n"),
    # C20ef review 2: an exclusive method reached through a reference stored
    # in a by-value capture changes the referent, not the closure's copy.
    "closure_method_through_a_captured_reference_field": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
impl W {{ fn bump(self: &W!) i64 {{ self.x += 1; ret self.x; }} }}
struct Lens {{ target: &W!, step: i64 }}
struct O {{ r: &W! }}
fn df(t: str, ...xs: Display) i64 {{ io.println(t, ...xs); ret 3; }}
fn drive(l: Lens) i64 {{
    const tick = || l.target.bump();
    ret tick() + tick();
}}
fn main() void {{
    var w = W {{ x: 0 }};
    const total = drive(Lens {{ target: &w!, step: 1 }});
    io.println("{{total}} {{w.x}}");
    var w1 = W {{ x: 10 }};
    var w2 = W {{ x: 20 }};
    const a: [&W!; 2] = [&w1!, &w2!];
    const g = || a[1].bump();
    io.println("{{g()}}");
    var w3 = W {{ x: 10 }};
    const o = O {{ r: &w3! }};
    const h = || df("bumped {{o.r.bump()}}");
    const r1 = h();
    const r2 = h();
}}
""", "3 2\n21\nbumped 11\nbumped 12\n"),
    # C20ef review 2: a text slot per `Display` value only when a `?` may
    # leave the call (30 values fit the register budget).
    "format_many_display_values": (f"""import std.io;
struct W {{ s: String }}
impl Display for W {{ fn to_string(self: &W) String {{ ret format("W{{self.s}}"); }} }}
fn main() void {{
    const w = W {{ s: String.from("a") }};
    io.println("{{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}}", w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w);
}}
""", "Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa\n"),
    # C20ef review 6: `&r!` of a captured reference (or of one stored in a
    # capture) passed where `&W!` is expected reborrows the referent.
    "closure_reborrows_a_captured_reference": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
struct Lens {{ target: &W!, step: i64 }}
fn df(t: str, ...xs: Display) i64 {{ io.println(t, ...xs); ret 3; }}
fn bumpw(w: &W!) i64 {{ w.x += 100; ret w.x; }}
fn k(w: &W!) i64 {{ const f = || bumpw(&w!); ret f() + f(); }}
impl W {{ fn twice(self: &W!) i64 {{ const f = || bumpw(&self!); ret f() + f(); }} }}
fn drive(l: Lens) i64 {{ const tick = || bumpw(&l.target!); ret tick() + tick(); }}
fn shown(w: &W!) i64 {{ const f = || df("{{bumpw(&w!)}}"); ret f() + f(); }}
fn matched(w: &W!) i64 {{ const f = || match &w! {{ p: bumpw(p) }}; ret f() + f(); }}
fn main() void {{
    var w = W {{ x: 1 }};
    io.println("{{k(&w!)}} {{w.x}}");
    const t = w.twice();
    io.println("{{t}} {{w.x}}");
    var v = W {{ x: 0 }};
    const d = drive(Lens {{ target: &v!, step: 1 }});
    io.println("{{d}} {{v.x}}");
    var u = W {{ x: 1 }};
    var r = &u!;
    const g = || df("{{bumpw(&r!)}}");
    const a = g();
    const s = shown(&u!);
    io.println("{{a}} {{s}} {{u.x}}");
    io.println("{{matched(&u!)}} {{u.x}}");
}}
""", "302 201\n702 401\n300 200\n101\n201\n301\n3 6 301\n902 501\n"),
    # C20ef review 8: a `match` on `&n!` without `ref` bindings copies what
    # it reaches, for any place type; parentheses around a reborrow keep it
    # a reborrow.
    "closure_matches_a_borrowed_capture_by_copy": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
fn bumpw(w: &W!) i64 {{ w.x += 100; ret w.x; }}
fn df(t: str, ...xs: Display) i64 {{ io.println(t, ...xs); ret 3; }}
fn k(n: i64, o: Option[i64], w: W) i64 {{
    const f = || match &n! {{ p: p + 1 }};
    const g = || match &o! {{ Some(x): x, None: 0 }};
    const h = || match &w! {{ W {{ x }}: x }};
    ret f() + g() + h();
}}
fn a3(r: &W!) i64 {{ const f = || bumpw((&r!)); ret f() + f(); }}
fn a4(r: &W!) i64 {{ const f = || match (&r!) {{ p: bumpw(p) }}; ret f() + f(); }}
fn a5(r: &W!) i64 {{ const f = || bumpw(*(&r!)); ret f() + f(); }}
fn a6(r: &W!) i64 {{ const f = || (*&r!).x += 5; f(); f(); ret r.x; }}
fn a7(w: W) i64 {{ const f = || (&w!).x; ret f(); }}
impl W {{ fn get(self: &W) i64 {{ ret self.x; }} }}
fn a8(w: W) i64 {{ const f = || (&w!).get(); ret f(); }}
fn a9(s: String) usize {{ const f = || (&s!).len(); ret f(); }}
type MW = &W!;
fn peek(x: &MW) i64 {{ const y: &W = *x; ret y.x; }}
fn a10(r: &W!) i64 {{ const f = || peek(&r!); ret f(); }}
fn peekw(v: &W) i64 {{ ret v.x; }}
fn byint(n: i64) i64 {{ ret n; }}
fn a11(v: W, n: i64) i64 {{ const f = || peekw(&v!) + byint(&n!); ret f(); }}
fn main() void {{
    io.println("{{k(1, Some(5), W {{ x: 7 }})}}");
    var n: i64 = 5;
    const q = || df("{{match &n! {{ p: p + 1 }}}}");
    const z = q();
    io.println("{{n}}");
    var w = W {{ x: 1 }};
    io.println("{{a3(&w!)}} {{w.x}}");
    io.println("{{a4(&w!)}} {{w.x}}");
    var u = W {{ x: 1 }};
    var r = &u!;
    const h = || df("{{bumpw((&r!))}}");
    const y = h();
    io.println("{{a5(&w!)}} {{w.x}}");
    io.println("{{a6(&w!)}} {{w.x}}");
    io.println("{{a7(W {{ x: 4 }})}}");
    const t = a9(String.from("abc"));
    io.println("{{a8(W {{ x: 5 }})}} {{t}}");
    const m = || df("{{(&w!).get()}}");
    const e = m();
    io.println("{{a10(&w!)}}");
    io.println("{{a11(W {{ x: 3 }}, 4)}}");
    const sh = || df("{{peekw(&w!)}}");
    const sz = sh();
}}
""", "14\n6\n5\n302 201\n702 401\n101\n1102 601\n611 611\n4\n5 3\n611\n611\n7\n611\n"),
    # C20ef review 4: a write through a reference stored in a captured
    # parameter (`&l.target.x!`, `{l.target.x++}`, by-value `self` too)
    # reaches the referent, so it is no change of the closure's copy.
    "closure_writes_through_a_reference_in_a_captured_parameter": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
struct Lens {{ target: &W!, step: i64 }}
fn bump(x: &i64!) i64 {{ *x += 10; ret *x; }}
fn df(t: str, ...xs: Display) i64 {{ io.println(t, ...xs); ret 3; }}
fn drive(l: Lens) i64 {{
    const tick = || bump(&l.target.x!);
    ret tick() + tick();
}}
fn drive2(l: Lens) i64 {{
    const tick = || df("{{l.target.x++}}");
    ret tick() + tick();
}}
impl Lens {{ fn go(self: Lens) i64 {{ const f = || bump(&self.target.x!); ret f() + f(); }} }}
fn main() void {{
    var w = W {{ x: 0 }};
    const t = drive(Lens {{ target: &w!, step: 1 }});
    io.println("{{t}} {{w.x}}");
    var w2 = W {{ x: 0 }};
    const t2 = drive2(Lens {{ target: &w2!, step: 1 }});
    io.println("{{t2}} {{w2.x}}");
    var w3 = W {{ x: 0 }};
    const t3 = Lens {{ target: &w3!, step: 1 }}.go();
    io.println("{{t3}} {{w3.x}}");
}}
""", "30 20\n0\n1\n6 2\n30 20\n"),
    # C20ef review 3: a text converted early is released by an isolated
    # panic (D-041) of a later value, and a call with a `?` keeps the
    # register budget it had.
    "format_display_text_released_by_an_isolated_panic": (f"""import std.io;
import std.thread;
struct W {{ s: String }}
impl Display for W {{ fn to_string(self: &W) String {{ ret format("W{{self.s}}"); }} }}
fn boom(n: i64) i64 {{ if (n > 0) {{ panic("boom"); }} ret n; }}
fn work(n: i64) i64 {{
    const w = W {{ s: String.from("abc") }};
    io.println("{{}} {{}}", w, boom(n));
    ret 1;
}}
fn get(n: i64) Result[i64, str] {{ if (n % 2 == 0) {{ ret Err("even"); }} Ok(n) }}
fn show(n: i64) Result[i64, str] {{
    const w = W {{ s: String.from("a") }};
    io.println("{{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}} {{}}", w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, w, get(n)?);
    Ok(1)
}}
fn main() i32 {{
    const r = thread.spawn(|| work(1));
    const j = r.unwrap().join();
    io.println("joined {{j.is_err()}}");
    var failures = 0;
    for i : 0..4 {{ if (show(i as i64).is_err()) {{ failures += 1; }} }}
    io.println("failures {{failures}}");
    ret 0;
}}
""", "joined true\nWa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa 1\nWa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa Wa 3\nfailures 2\n"),
    # C20ef review: a closure may write through a captured `&T!` inside a
    # placeholder (it changes the referent), and a shared method of a
    # field (`o.w.get()`) is not the root type's exclusive `get`.
    "closure_placeholder_writes_through_a_captured_reference": (f"""import std.io;
struct Counter {{ hits: i64 }}
@derive(Copy)
struct W {{ x: i64 }}
impl W {{ fn get(self: &W) i64 {{ ret self.x; }} }}
@derive(Copy)
struct O {{ w: W, hits: i64 }}
impl O {{ fn get(self: &O!) i64 {{ self.hits += 1; ret self.hits; }} }}
fn log_all(c: &Counter!, names: &Array[String]) void {{
    const each: fn(usize) void = |i| io.println("#{{c.hits++}} {{names.get_ref(i)}}");
    each(0);
    each(1);
}}
fn main() void {{
    var c = Counter {{ hits: 0 }};
    var names: Array[String] = Array.new();
    names.push(String.from("alpha"));
    names.push(String.from("beta"));
    log_all(&c!, &names);
    io.println("hits={{c.hits}}");
    const o = O {{ w: W {{ x: 7 }}, hits: 0 }};
    const g = || io.println("w = {{o.w.get()}}");
    g();
    const h = || o.w.get();
    io.println("{{h()}}");
}}
""", "#0 alpha\n#1 beta\nhits=2\nw = 7\n7\n"),
    "closure_copy_binding_keeps_owner_usable": (f"""import std.io;
@derive(Copy)
struct P {{ v: i64, w: i64 }}
fn mkp() P {{ ret P {{ v: 5, w: 1 }}; }}
fn wi(n: Option[i64]) i64 {{ ret n.unwrap(); }}
fn mk() Option[i64] {{ ret Some(5); }}
fn main() void {{ const p = mkp(); const f: fn() i64 = match p {{ a: || a.v, }}; io.println("{{f()}} {{p.v}}"); }}
""", "5 5\n"),
})

REJECTED.update({
    # Plan C20h; the accepted cases are in check_qoroutines.py (qo
    # programs leak worker state under valgrind, pre-existing).
    "qo_moved_field_argument_used_after_spawn": (f"""import std.io;
struct J {{ id: i64, s: String }}
fn work(s: String, n: i64) i64 {{ io.println(s.as_str()); ret n; }}
fn main() void {{
    const j = J {{ id: 4, s: String.from("hello") }};
    const q = qo work(j.s, j.id + 1);
    io.println(j.s.as_str());
}}
""", "use of moved field `j.s`"),
    "qo_arguments_evaluated_in_order": (f"""import std.io;
fn work(s: String, n: usize) usize {{ ret s.len() + n; }}
fn main() void {{
    var s = String.from({LONG});
    const q = qo work(s, s.len());
    io.println("{{q.join().unwrap()}}");
}}
""", "use of moved value 's'"),
    "qo_named_reference_argument": (f"""import std.io;
fn work(n: &i64) i64 {{ ret *n; }}
fn main() void {{
    const x: i64 = 2;
    const q = qo work(n=&x);
    io.println("{{q.join().unwrap()}}");
}}
""", "a `qo` argument cannot be a reference"),
    "qo_hoisted_untransferable_generic_argument": (f"""import std.io;
fn h[T](x: T) i64 {{ ret 1; }}
fn id[T](x: T) T {{ ret x; }}
fn g[T](x: T) i64 {{ const q = qo h(id(x)); ret q.join().unwrap(); }}
fn main() void {{ io.println("{{g(3)}}"); }}
""", "a `qo` argument must be transferable"),
    # Review of C20h: the hidden argument names cannot be written in
    # source, so a user variable spelled like one gets no exemption.
    "qo_user_variable_named_like_hidden_argument": (f"""import std.io;
@thread_local
struct Handle {{ id: i64 }}
fn w(h: Handle) i64 {{ ret h.id; }}
fn main() void {{
    const __qo_arg0 = Handle {{ id: 2 }};
    const q = qo w(__qo_arg0);
    io.println("{{q.join().unwrap()}}");
}}
""", "must be transferable"),
    "closure_capture_named_like_hidden_argument": (f"""import std.io;
import std.thread;
@thread_local
struct Handle {{ id: i64 }}
fn main() void {{
    const __qo_arg0 = Handle {{ id: 2 }};
    const t = thread.spawn(|| __qo_arg0.id).unwrap();
    io.println("{{t.join().unwrap()}}");
}}
""", "its type is not `Transfer`"),
    # A reference argument is read only where an ordinary call reads it: a
    # number of the parameter's own shape.
    "qo_reference_to_other_number_type": (f"""import std.io;
struct P {{ v: i32 }}
fn get(p: &P) &i32 {{ ret &p.v; }}
fn w(n: i64) i64 {{ ret n; }}
fn main() void {{
    const p = P {{ v: 3 }};
    const q = qo w(get(&p));
    io.println("{{q.join().unwrap()}}");
}}
""", "a `qo` argument cannot be a reference"),
    "qo_reference_to_copy_struct": (f"""import std.io;
@derive(Copy)
struct Q {{ v: i64 }}
fn gq(q: &Q) &Q {{ ret q; }}
fn wq(q: Q) i64 {{ ret q.v; }}
fn main() void {{
    const q0 = Q {{ v: 3 }};
    const q = qo wq(gq(&q0));
    io.println("{{q.join().unwrap()}}");
}}
""", "a `qo` argument cannot be a reference"),
    "qo_generic_reference_argument": (f"""import std.io;
fn h[T](x: T) i64 {{ ret 1; }}
struct P {{ v: i64 }}
fn get(p: &P) &i64 {{ ret &p.v; }}
fn main() void {{
    const p = P {{ v: 3 }};
    const q = qo h(get(&p));
    io.println("{{q.join().unwrap()}}");
}}
""", "a `qo` argument cannot be a reference"),
    "qo_inferred_untransferable_argument": (f"""import std.io;
@thread_local
struct Handle {{ id: i64 }}
fn mk() Handle {{ ret Handle {{ id: 1 }}; }}
fn g1[T](o: Option[T], d: T) i64 {{ ret 1; }}
fn main() void {{
    const q = qo g1(None, mk());
    io.println("{{q.join().unwrap()}}");
}}
""", "must be transferable"),
    # Review of C20h, round 3: a hidden argument keeps its value's borrows,
    # so a closure holding a reference cannot cross through it.
    "qo_bound_closure_holding_reference": (f"""import std.io;
fn k() i64 {{ ret 6; }}
fn apply[T](f: fn() T, n: T) T {{ ret f(); }}
fn sp() Qoroutine[i64] {{
    const n: i64 = 5;
    const r = &n;
    const f = || *r;
    ret qo apply(f, k());
}}
fn main() void {{ const q = sp(); io.println("{{q.join().unwrap()}}"); }}
""", "cannot cross a thread boundary"),
    "qo_bound_option_of_closure_holding_reference": (f"""import std.io;
fn k() i64 {{ ret 6; }}
fn apply(f: Option[fn() i64], n: i64) i64 {{ ret n; }}
fn sp() Qoroutine[i64] {{
    const n: i64 = 5;
    const r = &n;
    ret qo apply(Some(|| *r), k());
}}
fn main() void {{ const q = sp(); io.println("{{q.join().unwrap()}}"); }}
""", "cannot cross a thread boundary"),
    "qo_bound_struct_of_closure_holding_view": (f"""import std.io;
fn k() i64 {{ ret 6; }}
struct F {{ f: fn() usize }}
fn w(x: F, n: i64) usize {{ ret (x.f)(); }}
fn sp() Qoroutine[usize] {{
    const s = String.from({LONG});
    const v = s.as_str();
    const f: fn() usize = || v.len();
    ret qo w(F {{ f: f }}, k());
}}
fn main() void {{ const q = sp(); io.println("{{q.join().unwrap()}}"); }}
""", "cannot cross a thread boundary"),
    "assignment_arm_moves_the_assigned_owner": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn k() i64 {{ ret 1; }}
fn main() void {{
    var x = mk(0);
    const y = mk(5);
    match k() {{ 1: x = y, _: x = mk(2), }};
    io.println(y.as_str());
}}
""", "use of moved value 'y'"),
    # A match that may run no arm (guarded or partial arms) or whose arm
    # leaves the owner moved does not reinitialize it.
    "assignment_arms_partial_reinitialization": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn k() i64 {{ ret 1; }}
fn take(s: String) void {{ }}
fn main() void {{
    var x = mk(0);
    take(x);
    match k() {{ _ if k() > 5: x = mk(1), 1: x = mk(2), }};
    io.println(x.as_str());
}}
""", "use of moved value 'x'"),
    "named_argument_moved_before_a_later_use": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn take(s: String) usize {{ ret s.len(); }}
fn two(b: usize, c: usize) usize {{ ret b + c; }}
fn main() void {{
    const s = mk(12345);
    const r = two(c=take(s), b=s.len());
    io.println("{{r}}");
}}
""", "use of moved value 's'"),
    "named_variadic_argument_moved_before_a_later_use": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn take(s: String) usize {{ ret s.len(); }}
fn v(a: usize, b: usize, ...xs: i64) usize {{ ret a + b; }}
fn main() void {{
    const s = mk(12345);
    const r = v(b=take(s), a=s.len());
    io.println("{{r}}");
}}
""", "use of moved value 's'"),
    "named_method_argument_moved_before_a_later_use": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn take(s: String) usize {{ ret s.len(); }}
struct S {{ n: i64 }}
impl S {{ fn m(self: &S, b: usize, c: usize) usize {{ ret b + c; }} }}
fn main() void {{
    const o = S {{ n: 1 }};
    const s = mk(12345);
    const r = o.m(c=take(s), b=s.len());
    io.println("{{r}}");
}}
""", "use of moved value 's'"),
    "named_variadic_method_argument_moved_before_a_later_use": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn take(s: String) usize {{ ret s.len(); }}
struct S {{ n: i64 }}
impl S {{ fn vt(self: &S, a: usize, b: usize, ...xs: i64) usize {{ ret a + b; }} }}
fn main() void {{
    const o = S {{ n: 1 }};
    const t = mk(12345);
    const r = o.vt(a=take(t), b=t.len());
    io.println("{{r}}");
}}
""", "use of moved value 't'"),
    "named_variadic_tail_read_after_a_move": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn take(s: String) usize {{ ret s.len(); }}
fn v(a: usize, ...xs: usize) usize {{ ret a; }}
fn main() void {{
    const t = mk(12345);
    const r = v(a=take(t), xs=t.len());
    io.println("{{r}}");
}}
""", "use of moved value 't'"),
    "named_format_method_view_then_move": (f"""import std.io;
struct L {{ k: i32 }}
impl L {{ fn log(self: &L, a: str, ...rest: str) usize {{ ret a.len(); }} }}
fn take(s: String) str {{ ret "x"; }}
fn main() void {{
    const l = L {{ k: 0 }};
    const s = String.from("hello world, this is a heap string");
    const q = l.log(rest=s.as_str(), a=take(s));
    io.println("q {{q}}");
}}
""", "while it is shared-borrowed"),
    "format_placeholder_read_before_a_later_assignment": (f"""import std.io;
fn main() void {{
    var x: i64;
    io.println("{{x}} {{}}", (x = 5));
}}
""", "before initialization", "S02"),
    "method_format_void_value": (f"""import std.io;
fn nothing() void {{}}
struct S {{ n: i64 }}
impl S {{ fn dm(self: &S, t: str, ...xs: Display) usize {{ ret xs.len(); }} }}
fn main() void {{
    const o = S {{ n: 1 }};
    const c = o.dm("[{{}}]", nothing());
}}
""", "convert `void` explicitly", "S06"),
    "method_format_void_value_without_placeholder": (f"""import std.io;
fn nothing() void {{}}
struct S {{ n: i64 }}
impl S {{ fn dm(self: &S, t: str, ...xs: Display) usize {{ ret xs.len(); }} }}
fn main() void {{
    const o = S {{ n: 1 }};
    const c = o.dm("x", nothing());
}}
""", "convert `void` explicitly", "S06"),
    # The placeholder's text is a view of the receiver the method may change.
    "method_format_placeholder_views_exclusive_receiver": (f"""import std.io;
struct L {{ name: String }}
impl L {{ fn log(self: &L!, t: str, ...xs: Display) void {{
    self.name = "new".to_string();
    io.println(xs[0]);
}} }}
fn main() void {{
    var l = L {{ name: "old".to_string() }};
    l.log("{{l.name}}");
}}
""", "while it is shared-borrowed"),
    "format_placeholder_text_pending_while_moved": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn take(s: String) usize {{ ret s.len(); }}
fn main() void {{
    var s = mk(1);
    io.println("{{s}} {{}}", take(s));
}}
""", "while it is shared-borrowed"),
    "format_placeholder_text_pending_while_reassigned": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn main() void {{
    var s = mk(1);
    io.println("{{s}} {{}}", (s = mk(22)).len());
}}
""", "while it is shared-borrowed"),
    "method_format_placeholder_text_pending_while_moved": (f"""import std.io;
fn mk(n: i64) String {{ ret "v{{n}}".to_string(); }}
fn take(s: String) usize {{ ret s.len(); }}
struct S {{ n: i64 }}
impl S {{ fn dm(self: &S, t: str, ...xs: Display) usize {{ ret xs.len(); }} }}
fn main() void {{
    const o = S {{ n: 1 }};
    var s = mk(1);
    const c = o.dm("{{s}} {{}}", take(s));
}}
""", "while it is shared-borrowed"),
    # C20ec review: D-044 cannot lower a mutation written inside template
    # text, so the closure captured the value and the placeholder assigned
    # its copy (an uninitialized String freed).
    "closure_placeholder_assigns_a_capture": (f"""import std.io;
fn mk() String {{ ret String.from("abcdefghijklmnopqrstuvwxyz"); }}
fn df(t: str, ...xs: Display) i64 {{ io.println(t, ...xs); ret 3; }}
fn main() void {{
    var s: String;
    const f = || df("{{(s = mk())}}");
    const r = f();
}}
""", "inside a `{...}` placeholder", "S07"),
    "qo_placeholder_assigns_a_capture": (f"""import std.io;
fn mk() String {{ ret String.from("abcdefghijklmnopqrstuvwxyz"); }}
fn df(t: str, ...xs: Display) i64 {{ io.println(t, ...xs); ret 3; }}
fn main() void {{
    var s: String;
    const h: Qoroutine[i64] = qo df("{{(s = mk())}} {{}}", s);
    const v = h.join().unwrap();
}}
""", "inside a `{...}` placeholder", "S07"),
    # C20ef review: D-044 does not lower a closure written inside template
    # text either: it changed a copy of `x`.
    "closure_inside_a_placeholder_borrows_a_capture": (f"""import std.io;
fn bump(x: &i64!) i64 {{ *x += 10; ret *x; }}
fn main() void {{
    var x: i64 = 1;
    io.println("got {{(|| bump(&x!))()}}");
    io.println("{{x}}");
}}
""", "written inside a `{...}` placeholder", "S07"),
    # C20ef review 6: `&r!` of a captured reference used as a reference to
    # the reference rebinds the closure's copy.
    "closure_rebinds_a_captured_reference_through_its_address": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
type RW = &W;
fn rebind(r: &RW!, to: RW) i64 {{ *r = to; ret 0; }}
fn k(r: RW, to: RW) i64 {{ const f = || rebind(&r!, to); const z = f(); ret r.x; }}
fn main() void {{
    const a = W {{ x: 1 }};
    const b = W {{ x: 2 }};
    io.println("{{k(&a, &b)}}");
}}
""", "only a `var` can be mutated by a closure", "S07"),
    # C20ef review 9: `*(&r!) = to` is an assignment of the capture `r`.
    "closure_rebinds_a_captured_reference_through_a_dereferenced_borrow": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
type RW = &W;
fn k(r: RW, to: RW) i64 {{ const f = || (*(&r!) = to); f(); ret r.x; }}
fn main() void {{
    const a = W {{ x: 1 }};
    const b = W {{ x: 2 }};
    io.println("{{k(&a, &b)}}");
}}
""", "only a `var` can be mutated by a closure", "S07"),
    # C20en: a trait impl cannot take exclusively what the trait lends
    # shared: `g[0]` through `Index.index(self: &G!)` freed a `String` a
    # live view read, `p.poke(w)` through `dyn` changed a `const`.
    "trait_impl_takes_a_shared_receiver_exclusively": ("""import std.io;
struct G { s: String }
impl Index[usize, i64] for G {
    fn index(self: &G!, i: usize) i64 { self.s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); ret 1; }
}
fn main() void {
    const g = G { s: String.from("hello world, this is long enough") };
    const v = g.s.as_str();
    const x = g[0];
    io.println("{v} {x}");
}
""", "must match it exactly", "S14"),
    "trait_impl_takes_a_shared_parameter_exclusively": ("""import std.io;
@derive(Copy)
struct W { x: i64 }
trait Poke { fn poke(self: &Self, w: &W) i64; }
struct P { n: i64 }
impl Poke for P { fn poke(self: &P, w: &W!) i64 { w.x += 100; ret w.x; } }
fn via(p: &dyn Poke, w: &W) i64 { ret p.poke(w); }
fn main() void {
    const c = W { x: 1 };
    const p = P { n: 0 };
    const z = via(&p, &c);
    io.println("{c.x}");
}
""", "must match it exactly", "S14"),
    # C20en review: inside a function-typed parameter the direction flips
    # at each parameter list (`g: fn(&String) &String!` for `fn(&String)
    # &String`, `h: fn(fn(&String!) i64) i64` for `fn(fn(&String) i64)
    # i64`), and a returned function cannot take `&W!` for `&W`.
    "trait_impl_widens_a_function_parameter_result": ("""import std.io;
fn same(s: &String) &String { ret s; }
trait Poke { fn poke(self: &Self, s: &String, g: fn(&String) &String) i64; }
struct P { n: i64 }
impl Poke for P {
    fn poke(self: &P, s: &String, g: fn(&String) &String!) i64 {
        const r = g(s);
        *r = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz");
        ret 1;
    }
}
fn via[T: Poke](p: &T, s: &String) i64 { ret p.poke(s, same); }
fn main() void {
    const s = String.from("hello world, this is long enough");
    const v = s.as_str();
    const p = P { n: 0 };
    const z = via(&p, &s);
    io.println("{v} {z}");
}
""", "must match it exactly", "S14"),
    "trait_impl_widens_a_callback_of_a_callback": ("""import std.io;
fn clobber(s: &String!) i64 { *s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); ret 1; }
fn lend(cb: fn(&String) i64) i64 {
    const s = String.from("hello world, this is long enough");
    const v = s.as_str();
    const r = cb(&s);
    io.println("{v}");
    ret r;
}
trait Run { fn run(self: &Self, h: fn(fn(&String) i64) i64) i64; }
struct P { n: i64 }
impl Run for P { fn run(self: &P, h: fn(fn(&String!) i64) i64) i64 { ret h(clobber); } }
fn via(p: &dyn Run) i64 { ret p.run(lend); }
fn main() void {
    const p = P { n: 0 };
    io.println("{via(&p)}");
}
""", "must match it exactly", "S14"),
    "trait_impl_returns_a_function_taking_exclusively": ("""import std.io;
@derive(Copy)
struct W { x: i64 }
fn bumpw(w: &W!) i64 { w.x += 1; ret w.x; }
trait Mk { fn mk(self: &Self) fn(&W) i64; }
struct P { n: i64 }
impl Mk for P { fn mk(self: &P) fn(&W!) i64 { ret bumpw; } }
fn main() void {
    const w = W { x: 1 };
    const p = P { n: 0 };
    const f = p.mk();
    io.println("{f(&w)} {w.x}");
}
""", "must match the trait exactly", "S14"),
    # C20en review 2: a value behind `&T!` and a type argument flow both
    # ways (`*f = clobber` into the caller's `fn(&String)` slot, `c.send`
    # through a shared `&Channel[T]`), so references match exactly.
    "trait_impl_writes_a_widened_function_into_the_callers_slot": ("""import std.io;
fn peek(s: &String) usize { ret s.len(); }
fn clobber(s: &String!) usize { *s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); ret 1; }
type F = fn(&String) usize;
type G = fn(&String!) usize;
trait Swap { fn swap(self: &Self, f: &F!) i64; }
struct P { n: i64 }
impl Swap for P { fn swap(self: &P, f: &G!) i64 { *f = clobber; ret 0; } }
fn swap_it(p: &dyn Swap, f: &F!) void { const z = p.swap(f); }
fn main() void {
    const p = P { n: 0 };
    const s = String.from("hello world, this is long enough");
    const v = s.as_str();
    var f: F = peek;
    swap_it(&p, &f!);
    const r = f(&s);
    io.println("{v} {r}");
}
""", "must match it exactly", "S14"),
    "trait_impl_sends_a_widened_function_through_a_shared_channel": ("""import std.io;
fn clobber(s: &String!) usize { *s = String.from("zz"); ret 1; }
type F = fn(&String) usize;
type G = fn(&String!) usize;
trait Feed { fn feed(self: &Self, c: &Channel[F]) i64; }
struct P { n: i64 }
impl Feed for P { fn feed(self: &P, c: &Channel[G]) i64 { c.send(clobber); ret 0; } }
fn main() void { const p = P { n: 0 }; }
""", "must match it exactly", "S14"),
    "trait_impl_takes_a_str_variable_for_a_str_view": ("""import std.io;
fn show(s: &str) usize { io.println("[{s}]"); ret s.bytes_len(); }
trait Run { fn run(self: &Self, g: fn(&str) usize) usize; }
struct P { n: i64 }
impl Run for P { fn run(self: &P, g: fn(&str!) usize) usize { var s: str = "hello world"; ret g(&s!); } }
fn via(p: &dyn Run) usize { ret p.run(show); }
fn main() void { const p = P { n: 0 }; io.println("{via(&p)}"); }
""", "must match it exactly", "S14"),
    # C20en review 3: a returned `&str!` is the address of a `str`
    # variable, not the trait's `&str` view.
    "trait_impl_returns_a_str_variable_for_a_str_view": ("""import std.io;
trait Get { fn get(self: &Self, s: &str!) &str; }
struct P { n: i64 }
impl Get for P { fn get(self: &P, s: &str!) &str! { ret s; } }
fn via(p: &dyn Get, s: &str!) &str { ret p.get(s); }
fn main() void {
    var s: str = "hello world";
    const p = P { n: 0 };
    const r = via(&p, &s!);
    io.println("[{r}]");
}
""", "must match the trait exactly", "S14"),
    # C20ev: a function value keeps its references exactly: a `fn(&T!)`
    # is not a `fn(&T)` (a value, an argument, a result, a closure body),
    # also behind a reference or type argument.
    "fn_value_taking_exclusive_as_shared": ("""import std.io;
fn clear(s: &String!) usize { *s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); ret 1; }
fn main() void {
    const s = String.from("hello world, this is long enough");
    const v = s.as_str();
    const h: fn(&String) usize = clear;
    const r = h(&s);
    io.println("{v} {r}");
}
""", "type mismatch", "S01"),
    "fn_argument_taking_exclusive_as_shared": ("""import std.io;
fn clear(s: &String!) usize { *s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); ret 1; }
fn lend(cb: fn(&String) usize) usize {
    const s = String.from("hello world, this is long enough");
    const v = s.as_str();
    const r = cb(&s);
    io.println("{v}");
    ret r;
}
fn main() void { io.println("{lend(clear)}"); }
""", "expected fn(&String) usize", "S08"),
    "closure_body_returning_exclusive_fn_as_shared": ("""import std.io;
fn clear(s: &String!) usize { *s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); ret 1; }
fn main() void {
    const s = String.from("hello world, this is long enough");
    const v = s.as_str();
    const mk: fn() fn(&String) usize = || clear;
    const h = mk();
    const r = h(&s);
    io.println("{v} {r}");
}
""", "closure return type mismatch", "S01"),
    "fn_slot_through_reference_widened": ("""import std.io;
fn clear(s: &String!) usize { *s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); ret 1; }
type F = fn(&String) usize;
type G = fn(&String!) usize;
fn peek(s: &String) usize { ret s.len(); }
fn put(f: &F!) void { *f = peek; }
fn main() void { var g: G = clear; put(&g!); }
""", "expected &fn(&String) usize!", "S08"),
    "shared_channel_of_exclusive_fns_as_shared": ("""import std.io;
fn clear(s: &String!) usize { *s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); ret 1; }
type F = fn(&String) usize;
type G = fn(&String!) usize;
fn feed(c: &Channel[F]) void { }
fn main() void { const c: Channel[G] = Channel.new(4); feed(&c); }
""", "expected &Channel[fn(&String) usize]", "S08"),
    # C20ev review: a reference cast never adds `!` and keeps what it
    # points to exactly; an exclusive reference is never loaded out of a
    # shared one.
    "reference_cast_adds_exclusive_access": ("""import std.io;
fn wr(q: &String!) void { *q = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
fn main() void {
    const s = String.from("hello world, this is long enough");
    const p = &s;
    const v = s.as_str();
    wr(p as &String!);
    io.println("{v}");
}
""", "invalid cast from &String to &String!", "S06"),
    "reference_cast_widens_a_function_slot": ("""import std.io;
fn clear(s: &String!) usize { *s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); ret 1; }
fn peek(s: &String) usize { ret s.len(); }
type F = fn(&String) usize;
type G = fn(&String!) usize;
fn lend(h: F) usize {
    const s = String.from("hello world, this is long enough");
    const v = s.as_str();
    const r = h(&s);
    io.println("{v} {r}");
    ret r;
}
fn put(q: &G!) void { *q = clear; }
fn conv(p: &F!) void { put(p as &G!); }
fn main() void { var f: F = peek; conv(&f!); io.println("{lend(f)}"); }
""", "invalid cast", "S06"),
    "exclusive_reference_loaded_out_of_a_shared_one": ("""import std.io;
fn clr(b: &String!) void { *b = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
fn via(p: &&String!) void { clr(p); }
fn main() void {
    var s = String.from("hello world, this is long enough");
    const r = &s!;
    const v = r.as_str();
    via(&r);
    io.println("{v}");
}
""", "expected &String!, got &&String!", "S08"),
    # C20ev review 2: `&T!` stands for `&T` only where the layouts agree
    # (`&str!` is a pointer, `&str`/`&&str` a view), and an aggregate cast
    # needs a compatible type (it used to reinterpret any same-kind value).
    "reference_cast_drops_exclusive_access_of_a_str_view": ("""import std.io;
fn show(t: &str) void { io.println("[{t}]"); }
fn main() void {
    var s: str = "hello";
    const p = &s!;
    show(p as &str);
}
""", "invalid cast from &str! to &str", "S06"),
    "function_value_returns_a_nested_str_variable_for_a_view": ("""import std.io;
type V = &str;
fn ex(r: &V!) &V! { ret r; }
fn main() void {
    var s: V = "hello";
    const f: fn(&V!) &V = ex;
    const q = f(&s!);
    io.println("[{*q}]");
}
""", "type mismatch", "S01"),
    "array_cast_widens_function_elements": ("""import std.io;
fn clear(s: &String!) usize { *s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); ret 1; }
type F = fn(&String) usize;
type G = fn(&String!) usize;
fn main() void {
    const a: [G; 1] = [clear];
    const b = a as [F; 1];
    const h = b[0];
    const s = String.from("hello world, this is long enough");
    const v = s.as_str();
    const r = h(&s);
    io.println("{v} {r}");
}
""", "invalid cast from [G; 1]", "S06"),
    "struct_cast_reinterprets_an_unrelated_struct": ("""import std.io;
struct A { x: i64, y: i64, z: i64 }
struct B { s: String }
fn main() void {
    const a = A { x: 12345, y: 2, z: 3 };
    io.println("{(a as B).s.len()}");
}
""", "invalid cast from A to B", "S06"),
    "array_cast_adds_exclusive_access_to_elements": ("""import std.io;
fn wr(q: &String!) void { *q = String.from("zz"); }
fn go(a: [&String; 1]) void { const b = a as [&String!; 1]; wr(b[0]); }
fn main() void { const s = String.from("x"); go([&s]); }
""", "invalid cast from [&String; 1] to [&String!; 1]", "S06"),
    # C20ev review 3: a reference to a type parameter has no known layout
    # (`&T` is a view for `T = str`), so `&T!` never lends as `&T` there.
    "generic_reference_cast_drops_exclusive_access": ("""import std.io;
fn sh[T: Display](q: &T) void { io.println("[{q}]"); }
fn d[T: Display](p: &T!) void { sh(p as &T); }
fn main() void { var s: str = "hello"; d(&s!); }
""", "invalid cast from &T! to &T", "S06"),
    "generic_closure_returns_exclusive_reference_as_shared": ("""import std.io;
fn mk[T]() fn(&T!) &T { ret |r| r; }
fn pr(x: &str) void { io.println("[{x}]"); }
fn main() void { var s: str = "hello"; const g = mk[str](); pr(g(&s!)); }
""", "closure return type mismatch", "S01"),
    "generic_trait_impl_returns_exclusive_reference_as_shared": ("""import std.io;
trait Get[T] { fn get(self: &Self, r: &T!) &T; }
struct W[T] { n: i64 }
impl Get[T] for W[T] { fn get(self: &W[T], r: &T!) &T! { ret r; } }
fn use[G: Get[str]](g: &G, r: &str!) void { const q = g.get(r); io.println("[{q}]"); }
fn main() void { var s: str = "hello"; const w: W[str] = W { n: 1 }; use(&w, &s!); }
""", "must match the trait exactly", "S14"),
    # C20ev review 4: a type parameter named like a visible type (`struct
    # T`, `String`) is still a parameter of unknown layout.
    "shadowing_type_parameter_cast_drops_exclusive_access": ("""import std.io;
struct T { x: i64 }
fn sh(q: &str) void { io.println("[{q}]"); }
fn d[T](p: &T!, f: fn(&T) void) void { f(p as &T); }
fn main() void { var s: str = "hello"; d(&s!, sh); }
""", "invalid cast from &T! to &T", "S06"),
    "shadowing_type_parameter_closure_returns_exclusive_as_shared": ("""import std.io;
fn mk[String]() fn(&String!) &String { ret |r| r; }
fn pr(x: &str) void { io.println("[{x}]"); }
fn main() void { var s: str = "hello"; const g = mk[str](); pr(g(&s!)); }
""", "closure return type mismatch", "S01"),
    "shadowing_type_parameter_trait_result": ("""import std.io;
struct T { x: i64 }
trait Pk[X] { fn pk(self: &Self, r: &X!) &X; }
struct Wr[T] { n: i64 }
impl Pk[T] for Wr[T] { fn pk(self: &Wr[T], r: &T!) &T! { ret r; } }
fn main() void {
    var s: str = "hello";
    const w: Wr[str] = Wr { n: 1 };
    const q = w.pk(&s!);
    const u: &str = q;
    io.println("[{u}]");
}
""", "must match the trait exactly", "S14"),
    # C20ev review 5: a cast needs the same representation (no element
    # conversion is emitted), and a C function pointer cast needs `unsafe`
    # also when its local is declared with the alias.
    "array_cast_reinterprets_a_dyn_element": ("""import std.io;
trait Val { fn val(self: &Self) i64; }
struct K { a: i64 }
impl Val for K { fn val(self: &K) i64 { ret self.a; } }
fn main() void {
    var d: dyn Val = K { a: 5 };
    const a = [d];
    const b = a as [K; 1];
    io.println("{b[0].a}");
}
""", "invalid cast from [dyn Val; 1] to [K; 1]", "S06"),
    "array_cast_turns_integers_into_c_function_pointers": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
fn main() void { const x: [i64; 1] = [1234]; const y = x as [CB; 1]; }
""", "invalid cast from [i64; 1]", "S06"),
    "alias_typed_c_function_pointer_cast_outside_unsafe": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn twice(x: i64) i64 { ret x * 2; }
fn main() void { const c: CB = twice; const n = c as usize; io.println("{n > 0}"); }
""", "casting a raw C function pointer requires unsafe context", "S11"),
    # C20ev review 6: a reference cast keeps `!`, and a cast operand keeps
    # its loan in a call result.
    "reference_cast_drops_exclusive_access_and_hides_the_loan": ("""import std.io;
fn first(a: &Array[String]) &String { ret a.get_ref(0); }
fn go(p: &Array[String]!) void {
    const q = first(p as &Array[String]);
    for i : 0..64 { p.push(String.from("x")); }
    io.println("{q}");
}
fn main() void {
    var a: Array[String] = Array.new();
    a.push(String.from("hello world, this is long enough"));
    go(&a!);
}
""", "invalid cast from &Array[String]! to &Array[String]", "S06"),
    "identity_reference_cast_keeps_the_call_result_loan": ("""import std.io;
fn first(a: &Array[String]) &String { ret a.get_ref(0); }
fn main() void {
    var a: Array[String] = Array.new();
    a.push(String.from("hello world, this is long enough"));
    const q = first((&a) as &Array[String]);
    for i : 0..64 { a.push(String.from("x")); }
    io.println("{q}");
}
""", "references do not cast", "S06"),
    "identity_aggregate_cast_keeps_the_call_result_loan": ("""import std.io;
struct H { r: &String }
fn pick(h: H) &String { ret h.r; }
fn main() void {
    var s = String.from("hello world, this is long enough");
    const q = pick(H { r: &s } as H);
    s = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz");
    io.println("{q}");
}
""", "while it is shared-borrowed", "S10"),
    # C20ev review 7: an identity reference cast hid the operand from
    # stores and exclusive-capability checks; references do not cast.
    "identity_reference_cast_hides_a_stored_view": ("""import std.io;
fn fill(items: &Array[&String]!) void {
    const s = String.from("hello world, this is long enough to heap");
    items.push((&s) as &String);
}
fn main() void {
    var items: Array[&String] = Array.new();
    fill(&items!);
    const q = items.get(0);
    io.println("{q}");
}
""", "references do not cast", "S06"),
    "identity_exclusive_reference_cast_skips_the_reborrow_check": ("""import std.io;
struct P { a: String }
fn wr(p: &P!) void { p.a = String.from("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"); }
fn go(q: &P!) void {
    const v = q.a.as_str();
    wr(q as &P!);
    io.println(v);
}
fn main() void { var p = P { a: String.from("hello world, this is long enough to heap") }; go(&p!); }
""", "references do not cast", "S06"),
    # C20ff: an integer is not a C callback outside `unsafe` (`n as CB` is
    # S11; the implicit form built one in safe code).
    "integer_converts_implicitly_to_a_c_callback": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
fn take(c: CB) i64 { var r: i64 = 0; unsafe { r = c(4); } ret r; }
fn main() void { const n: u64 = 99; io.println("{take(n)}"); }
""", "expected C fn(i64) i64, got u64", "S08"),
    "c_callback_compared_with_any_integer": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn cb(x: i64) i64 { ret x + 1; }
fn main() void { const c: CB = cb; const i: u64 = 5; io.println("{c == i}"); }
""", "compares only with another callback or the null constant", "S06"),
    # C20ff review 2: only arms or elements that are all null constants
    # become the pointer beside them (a middle `5` became a callback).
    "non_null_arm_between_null_and_callback": ("""@repr(C) type CB = fn(i64) i64;
@export pub fn cb(x: i64) i64 { ret x + 1; }
fn main() void { const z: CB = cb; const k = 2; const u = match k { 1: 0, 2: 5, _: z }; }
""", "match arm type mismatch", "S01"),
    "non_null_element_between_null_and_raw_pointer": ("""fn main() void { var x: i64 = 3; const p: *i64 = &x; const n: i32 = 77; const a = [0, n, p]; }
""", "array element type mismatch", "S01"),
    "c_callback_reference_compared_with_any_integer": ("""@repr(C) type CB = fn(i64) i64;
fn same(r: &CB, n: u64) bool { ret r == n; }
""", "compares only with another callback or the null constant", "S06"),
    # C20ff review 3: only the literal `0` is null (`((1 << 63) >> 62) >> 2`
    # folds to 0 unbounded and is -1 at run time), and an integer behind a
    # reference is an integer.
    "folded_integer_expression_as_a_null_callback": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
fn call(c: CB) i64 { var r: i64 = 0; if c == 0 { ret -1; } unsafe { r = c(4); } ret r; }
fn main() void { io.println("{call(((1 << 63) >> 62) >> 2)}"); }
""", "expected C fn(i64) i64, got i32", "S08"),
    "c_callback_compared_with_an_integer_reference": ("""@repr(C) type CB = fn(i64) i64;
fn same(c: CB, i: &u64) bool { ret c == i; }
""", "compares only with another callback or the null constant", "S06"),
    "integer_array_converts_to_c_callbacks": ("""@repr(C) type CB = fn(i64) i64;
fn main() void { const xs: [i64; 1] = [77]; const a: [CB; 1] = xs; }
""", "type mismatch", "S01"),
    # C20fa: a C function pointer in a type argument is not an owning `fn`
    # value (a safe call jumped to an invalid address).
    "c_function_pointer_in_a_type_argument_as_a_fn_value": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
@export pub fn cb(x: i64) i64 { ret x + 1; }
fn run(o: Option[fn(i64) i64]) i64 { ret o.unwrap()(4); }
fn main() void { const c: CB = cb; const o: Option[CB] = Some(c); io.println("{run(o)}"); }
""", "expected Option[fn(i64) i64], got Option[CB]", "S08"),
    "fn_value_in_a_type_argument_as_a_c_function_pointer": ("""import std.io;
@repr(C) type CB = fn(i64) i64;
fn plus(x: i64) i64 { ret x + 1; }
fn main() void { const f: fn(i64) i64 = plus; const o: Option[fn(i64) i64] = Some(f); const p: Option[CB] = o; }
""", "type mismatch", "S01"),
    # C20ey: a value holding `&str!` is not one holding `&str` (no
    # expression to load the views out of).
    "exclusive_str_view_spread_forwarded_as_views": ("""import std.io;
fn vs(...xs: &str) void { for x : xs { io.println(x); } }
fn vm(...xs: &str!) void { vs(...xs); }
fn main() void { var s: str = "hello"; vm(&s!); }
""", "expected &str, got &str!", "S08"),
    "exclusive_str_view_array_read_as_views": ("""import std.io;
fn main() void { var s: str = "hello"; const a: [&str!; 1] = [&s!]; const b: [&str; 1] = a; io.println(b[0]); }
""", "type mismatch", "S01"),
    "view_lent_from_an_exclusive_reference_outlives_its_string": ("""import std.io;
fn ex[T](r: &T!) &T { ret r; }
fn main() void {
    var t = String.from("hello world, this is long enough to heap");
    var s: str = t.as_str();
    const v: &str = ex(&s!);
    t = String.from("other text that is also long enough");
    io.println(v);
}
""", "while it is shared-borrowed", "S10"),
    # C20ef review 10: `(&w!).x = 5` of a captured parameter changes the
    # closure's copy; a shared `*(&n) = 5` keeps its own error.
    "closure_assigns_a_field_of_a_borrowed_captured_parameter": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
fn k(w: W) i64 {{ const f = || ((&w!).x = 5); f(); ret w.x; }}
fn main() void {{ io.println("{{k(W {{ x: 4 }})}}"); }}
""", "only a `var` can be mutated by a closure", "S07"),
    "closure_assigns_through_a_shared_borrow_of_a_var": ("""import std.io;
fn main() void {
    var n: i64 = 1;
    const f = || (*(&n) = 5);
    f();
    io.println("{n}");
}
""", "cannot assign through a shared reference", "S07"),
    # C20ef review 11: `(&w!).bump()` of a captured parameter changes the
    # closure's copy (the baseline accepted it).
    "closure_calls_an_exclusive_method_through_a_borrow_of_a_parameter": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
impl W {{ fn bump(self: &W!) i64 {{ self.x += 1; ret self.x; }} }}
fn k(w: W) i64 {{ const f = || (&w!).bump(); ret f(); }}
fn main() void {{ io.println("{{k(W {{ x: 4 }})}}"); }}
""", "only a `var` can be mutated by a closure", "S07"),
    # C20ef review 5: assigning a reference stored in a capture (`l.r =
    # rb`, `rs[0] = rb`) or rebinding a captured reference in parentheses
    # (`(r) = rb`) inside a placeholder changed the closure's copy.
    "closure_placeholder_rebinds_a_reference_field_of_a_capture": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
@derive(Copy)
struct L {{ r: &W }}
fn id(r: &W) i64 {{ ret r.x; }}
fn df(t: str, ...xs: Display) i64 {{ io.println(t, ...xs); ret 3; }}
fn main() void {{
    const a = W {{ x: 1 }};
    const b = W {{ x: 2 }};
    const rb = &b;
    var l = L {{ r: &a }};
    const f = || df("{{id(l.r = rb)}} {{l.r.x}}");
    const q = f();
    io.println("{{l.r.x}}");
}}
""", "inside a `{...}` placeholder", "S07"),
    "closure_placeholder_rebinds_a_grouped_captured_reference": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
fn id(r: &W) i64 {{ ret r.x; }}
fn df(t: str, ...xs: Display) i64 {{ io.println(t, ...xs); ret 3; }}
fn main() void {{
    const a = W {{ x: 1 }};
    const b = W {{ x: 2 }};
    const rb = &b;
    var r: &W = &a;
    const f = || df("{{id((r) = rb)}} {{r.x}}");
    const q = f();
    io.println("{{r.x}}");
}}
""", "inside a `{...}` placeholder", "S07"),
    # C20ef review 3: a captured parameter is a copy too; D-044 lowers
    # only a `var`.
    "closure_placeholder_changes_a_captured_parameter": (f"""import std.io;
fn mk() String {{ ret String.from("abcdefghijklmnopqrstuvwxyz"); }}
fn df(t: str, ...xs: Display) i64 {{ io.println(t, ...xs); ret 3; }}
fn k(s: String) void {{ const f = || df("{{(s = mk())}}"); const a = f(); }}
fn main() void {{ k(String.from("hello")); }}
""", "inside a `{...}` placeholder", "S07"),
    "closure_borrows_a_captured_parameter_exclusively": (f"""import std.io;
fn bump(x: &i64!) i64 {{ *x += 10; ret *x; }}
fn k(n: i64) void {{
    const f = || bump(&n!);
    const a = f();
    const b = f();
    io.println("{{n}} {{a}} {{b}}");
}}
fn main() void {{ k(1); }}
""", "only a `var` can be mutated by a closure", "S07"),
    # C20ef review 2: an exclusive method call in a closure written inside
    # a placeholder changed a copy too.
    "closure_inside_a_placeholder_calls_an_exclusive_method": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
impl W {{ fn bump(self: &W!) i64 {{ self.x += 1; ret self.x; }} }}
fn main() void {{
    var w = W {{ x: 1 }};
    io.println("{{(|| w.bump())()}}");
    io.println("{{w.x}}");
}}
""", "written inside a `{...}` placeholder", "S07"),
    # C20ef review: the receiver's own type decides whether a method call
    # mutates a capture (`o.w.bump()` is `W.bump`, exclusive).
    "closure_field_exclusive_method_changes_a_copy": (f"""import std.io;
@derive(Copy)
struct W {{ x: i64 }}
impl W {{ fn bump(self: &W!) i64 {{ self.x += 1; ret self.x; }} }}
@derive(Copy)
struct O {{ w: W }}
fn main() void {{
    var o = O {{ w: W {{ x: 1 }} }};
    const g = || o.w.bump();
    const r = g();
    io.println("{{o.w.x}}");
}}
""", "exclusive receiver", "S07"),
    "closure_placeholder_borrows_a_capture_exclusively": (f"""import std.io;
fn bump(x: &i64!) i64 {{ *x += 10; ret *x; }}
fn main() void {{
    var x: i64 = 1;
    const f = || "{{bump(&x!)}}".len();
    const r = f();
    io.println("{{x}}");
}}
""", "inside a `{...}` placeholder", "S07"),
    "assignment_arm_mixed_with_value_arm": (f"""import std.io;
fn k() i64 {{ ret 1; }}
fn main() void {{
    var v: i64 = 0;
    const r = match k() {{ 1: v = 7, _: 0, }};
    io.println("{{v}}");
}}
""", "match arm type mismatch", "S01"),
    "qo_hoisted_reference_argument": (f"""import std.io;
fn work(s: &String) usize {{ ret s.len(); }}
fn main() void {{
    const x = String.from("hello");
    const q = qo work(&x);
    const r: usize = q.join().unwrap();
    io.println("{{r}}");
}}
""", "a `qo` argument cannot be a reference"),
})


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


# Batch 5: `...: Display` tails. A text the caller made for the call borrows
# the frame buffer (C20ed); a non-text tail cannot be forwarded into one
# (C20fo). Calls with fixed parameters after the template (C20ej), generic
# variadic functions (C20ek) and `&&str!` (C20fn) format exactly. An owned
# operand of a user `[]` moves into `index` (C20fp). A `match` arm cannot
# lend its own by-value binding through a call (C20gk), and a guard only
# reads the matched place (C20gj).
REJECTED.update({
    "reference_to_a_raw_pointer_type_argument": ("""import std.io;
trait Get { fn get(self: &Self) i64; }
struct W { x: i64 }
impl Get for W { fn get(self: &W) i64 { ret self.x; } }
fn f[T: Get](x: T) i64 { ret x.get(); }
fn main() void { const w = W { x: 42 }; const p: *W = &w; io.println("{f(&p)}"); }
""", "it reaches a raw pointer, which implements no trait", "S04"),
    "match_arm_lends_its_binding_through_a_method": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
impl V { fn me(self: &V) &V { ret self; } }
fn main() void { const z = V { x: 1, y: 1 }; const o: Option[V] = Some(V { x: 5, y: 1 }); const r = match o { Some(e): e.me(), None: &z, }; io.println("{r.x}"); }
""", "would yield a reference into an arm's own pattern binding", "S10"),
    "match_arm_lends_a_binding_field_through_a_method": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
struct P { a: V }
impl V { fn me(self: &V) &V { ret self; } }
fn main() void { var v = V { x: 5, y: 1 }; const r: &V = match v { e: e.me(), }; io.println("{r.x}"); }
""", "would yield a reference into an arm's own pattern binding", "S10"),
    "match_arm_reference_out_of_a_binding_outlives_a_write": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
@derive(Copy)
struct W { a: V, b: i64 }
impl W { fn av(self: &W) &V { ret &self.a; } }
fn resetw(w: &W!) i64 { w.a = V { x: 0, y: 0 }; ret 1; }
fn main() void { var w = W { a: V { x: 1, y: 2 }, b: 3 }; const r = match w { e: e.av() }; const k = resetw(&w!); io.println("{r.x} {k}"); }
""", "would yield a reference into an arm's own pattern binding", "S10"),
    "match_guard_replaces_the_matched_place": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
fn reset(v: &V!) i64 { *v = V { x: 0, y: 0 }; ret 1; }
fn main() void { var v = V { x: 5, y: 1 }; const n = match v { e if reset(&v!) == 1: 0, e: e.x, }; io.println("{n}"); }
""", "cannot exclusively borrow `v` while it is already borrowed", "S10"),
    "match_guard_replaces_the_matched_field": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
struct W { a: V, s: String }
fn reset(v: &V!) i64 { *v = V { x: 0, y: 0 }; ret 1; }
fn main() void { var w = W { a: V { x: 5, y: 1 }, s: String.from("s") }; const n = match w.a { e if reset(&w.a!) == 1: 0, e: e.x, }; io.println("{n}"); }
""", "cannot exclusively borrow `w` while it is already borrowed", "S10"),
    "owned_user_index_operand_used_after_the_index": ("""import std.io;
struct O { k: i64 }
impl Index[String, i64] for O { fn index(self: &O, s: String) i64 { ret s.len() as i64 + self.k; } }
fn main() void { const o = O { k: 1 }; const st = String.from("abc"); const n = o[st]; io.println("{n} {st}"); }
""", "use of moved value 'st'", "S10"),
    "owned_user_index_operand_in_a_loop": ("""import std.io;
struct O { k: i64 }
impl Index[String, i64] for O { fn index(self: &O, s: String) i64 { ret s.len() as i64 + self.k; } }
fn main() void { const o = O { k: 1 }; const st = String.from("abc"); var t: i64 = 0; var i = 0; for (i < 2) { t += o[st]; i += 1; } io.println("{t}"); }
""", "inside a loop, in the previous iteration", "S10"),
    "display_tail_text_returned": ("""import std.io;
fn pick(t: str, ...xs: Display) str { ret xs[0]; }
fn main() void { const n: i64 = 42; const s = pick("{}", n); io.println("s={s}"); }
""", "it borrows `xs`, which does not outlive this function", "S10"),
    "display_tail_text_returned_through_a_loop": ("""import std.io;
fn pick(t: str, ...xs: Display) str { for x : xs { ret x; } ret "none"; }
fn main() void { const n: i64 = 42; const s = pick("{}", n); io.println("s={s}"); }
""", "it borrows `xs`, which does not outlive this function", "S10"),
    "display_tail_text_in_a_returned_struct": ("""import std.io;
struct H { s: str }
fn pick(t: str, ...xs: Display) H { ret H { s: xs[0] }; }
fn main() void { const n: i64 = 42; const h = pick("{}", n); io.println("s={h.s}"); }
""", "it borrows `xs`, which does not outlive this function", "S10"),
    "display_tail_text_captured_by_a_returned_closure": ("""import std.io;
fn pick(t: str, ...xs: Display) fn() usize { const s = xs[0]; ret || s.len(); }
fn main() void { const n: i64 = 42; const f = pick("{}", n); io.println("{f()}"); }
""", "it borrows `xs`, which does not outlive this function", "S10"),
    "display_tail_text_stored_through_a_parameter": ("""import std.io;
fn pick(t: str, out: &Array[str]!, ...xs: Display) void { out.push(xs[0]); }
fn main() void { var a: Array[str] = Array.new(); const n: i64 = 42; pick("{}", &a!, n); io.println("s={a[0]}"); }
""", "cannot store a view of `xs` through `out`", "S10"),
    "display_tail_text_returned_by_a_method": ("""import std.io;
struct L { k: i64 }
impl L { fn pick(self: &L, t: str, ...xs: Display) str { ret xs[0]; } }
fn main() void { const l = L { k: 1 }; const n: i64 = 42; const s = l.pick("{}", n); io.println("s={s}"); }
""", "it borrows `xs`, which does not outlive this function", "S10"),
    "numeric_tail_forwarded_to_a_display_tail": ("""import std.io;
fn vd(...xs: Display) void { io.println("{xs.len()}"); }
fn nums(...xs: i64) void { vd(...xs); }
fn main() void { nums(1, 2); }
""", "cannot be forwarded to a `...: Display` tail", "S08"),
})
VALID.update({
    "display_tails_with_fixed_parameters_generics_and_chains": ("""import std.io;
struct L { k: i64 }
impl L {
    fn total(self: &L, t: str, ...xs: Display) usize { var n: usize = 0; for x : xs { n += x.len(); } ret n + self.k as usize; }
    fn tagged(self: &L, t: str, sep: str, ...xs: Display) String { ret format(t, ...xs) + sep; }
}
fn mid(t: str, k: i64, s: String, ...xs: Display) String { const body = format(t, ...xs); ret "{body} {k} {s}"; }
fn gen[T: Display](t: str, x: T, ...xs: Display) String { const body = format(t, ...xs); ret "{x}:{body}"; }
fn keep(t: str, ...xs: Display) String { ret String.from(xs[0]); }
fn first_len(t: str, ...xs: Display) usize { const s = xs[0]; var total: usize = 0; for x : xs { total += x.len(); } ret s.len() + total; }
fn inner(t: str, ...xs: Display) String { ret format(t, ...xs); }
fn outer(t: str, ...xs: Display) String { ret inner(t, ...xs); }
fn main() void {
    const l = L { k: 1 };
    const a = l.total("{}{}", 42, 7);
    const b = l.tagged("{}-{}", "!", 2, 3);
    const c = mid("{}+{}", 5, String.from("s"), 1, 2);
    const d = gen("{}", 9, "x");
    const e = keep("{}", 4242);
    const f = first_len("{}", 4242, 7);
    const g = outer("{}-{}", 1, 2);
    const h = format("a{{b}}");
    var s: str = "ab";
    var r: &str! = &s!;
    const rr = &r;
    io.println("{a} {b} {c} {d} {e} {f} {g} {h} {rr} {}", rr);
}
""", "4 2-3! 1+2 5 s 9:x 4242 9 1-2 a{b} ab ab\n"),
    "owned_user_index_operands_move": ("""import std.io;
struct O { k: i64 }
struct H { s: String }
struct G[T] { k: T }
impl Index[String, i64] for O { fn index(self: &O, s: String) i64 { ret s.len() as i64 + self.k; } }
impl Index[String, i64] for G[T] { fn index(self: &G[T], s: String) i64 { ret s.len() as i64; } }
fn at[C: Index[String, i64]](c: &C, s: String) i64 { ret c[s]; }
fn main() void {
    const o = O { k: 1 };
    const st = String.from("abc");
    const h = H { s: String.from("abcd") };
    const g = G { k: 1 };
    const a = o[st];
    const b = o[h.s];
    const c = o[String.from("ab")];
    const d = g[String.from("abcde")];
    const e = at(&o, String.from("x"));
    io.println("{a} {b} {c} {d} {e}");
}
""", "4 5 3 5 2\n"),
    "match_arms_lending_references_and_guards_reading_the_place": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
impl V { fn me(self: &V) &V { ret self; } }
fn reset(v: &V!) i64 { *v = V { x: 0, y: 0 }; ret 1; }
fn look(v: &V) i64 { ret v.x; }
fn main() void {
    const w = V { x: 5, y: 1 };
    const z = V { x: 1, y: 1 };
    const o: Option[&V] = Some(&w);
    const a = match o { Some(e): e.me(), None: &z, };
    const c = true;
    const b = match c { true: w.me(), false: &z, };
    var v = V { x: 7, y: 2 };
    var u = V { x: 1, y: 1 };
    const d = match v { e: e.me().x, };
    const f = match v { e if look(&v) > 9: 0, e: e.x + v.y, };
    const g = match v { e if reset(&u!) == 1: e.x, e: 0, };
    io.println("{a.x} {b.x} {d} {f} {g} {u.x}");
}
""", "5 5 7 9 7 0\n"),
})


BATCH5_REVIEW_V = """@derive(Copy)
struct V { x: i64, y: i64 }
impl V { fn me(self: &V) &V { ret self; } }
fn reset(v: &V!) i64 { *v = V { x: 0, y: 0 }; ret 1; }
"""

# Batch 5 review: a `...: Display` call runs its actuals in written order
# and moves its owned fixed arguments only when every value is ready; a
# guard's own holders keep their loans; an arm cannot lend its binding
# through a call chain, a nested match or a value holding the reference.
REJECTED.update({
    "match_guard_keeps_a_view_of_the_matched_root": ("""import std.io;
fn save_true(dst: &str!, src: str) bool { *dst = src; ret true; }
struct W { n: i64, s: String }
fn main() void { var w = W { n: 1, s: String.from(LONG) }; var keep: str = ""; const r = match w.n { k if save_true(&keep!, w.s.as_str()): 1, _: 2, }; w.s = String.from("x"); io.println("{keep} {r}"); }
""".replace("LONG", LONG), "cannot mutate `w` while it is shared-borrowed", "S10"),
    "match_guard_keeps_a_view_under_an_earlier_loan": ("""import std.io;
fn save_true(dst: &str!, src: str) bool { *dst = src; ret true; }
struct W { n: i64, s: String }
fn main() void { var w = W { n: 1, s: String.from(LONG) }; var keep: str = ""; const a = &w.n; const r = match w.n { k if save_true(&keep!, w.s.as_str()): 1, _: 2, }; io.println("{a}"); w.s = String.from("x"); io.println("{keep} {r}"); }
""".replace("LONG", LONG), "cannot mutate `w` while it is shared-borrowed", "S10"),
    "match_guard_replaces_the_matched_field_of_a_struct": ("""import std.io;
VDEF
@derive(Copy)
struct W { a: V, b: V }
fn main() void { var w = W { a: V { x: 5, y: 1 }, b: V { x: 1, y: 1 } }; const n = match w.b { e if reset(&w.b!) == 2: 0, e: e.x, }; io.println("{n}"); }
""".replace("VDEF", BATCH5_REVIEW_V), "cannot exclusively borrow `w` while it is already borrowed", "S10"),
    "match_arm_lends_its_binding_through_a_call_chain": ("""import std.io;
VDEF
fn main() void { var v = V { x: 5, y: 1 }; const r: &V = match v { e: e.me().me(), }; const k = reset(&v!); io.println("{r.x} {k}"); }
""".replace("VDEF", BATCH5_REVIEW_V), "would yield a reference into an arm's own pattern binding", "S10"),
    "match_arm_lends_its_binding_through_an_explicit_reference": ("""import std.io;
VDEF
fn main() void { var v = V { x: 5, y: 1 }; const r: &V = match v { e: (&e).me(), }; const k = reset(&v!); io.println("{r.x} {k}"); }
""".replace("VDEF", BATCH5_REVIEW_V), "would yield a reference into an arm's own pattern binding", "S10"),
    "match_arm_lends_its_binding_through_an_if": ("""import std.io;
VDEF
fn main() void { var v = V { x: 5, y: 1 }; const z = V { x: 9, y: 9 }; const c = true; const r: &V = match v { e: if c { e.me() } else { &z }, }; const k = reset(&v!); io.println("{r.x} {k}"); }
""".replace("VDEF", BATCH5_REVIEW_V), "would yield a reference into an arm's own pattern binding", "S10"),
    "match_arm_lends_its_binding_inside_an_option": ("""import std.io;
VDEF
fn main() void { var v = V { x: 5, y: 1 }; const r: Option[&V] = match v { e: Some(e.me()), }; const k = reset(&v!); io.println("{r.unwrap().x} {k}"); }
""".replace("VDEF", BATCH5_REVIEW_V), "would yield a reference into an arm's own pattern binding", "S10"),
})
VALID.update({
    "display_call_actuals_run_in_written_order": ("""import std.io;
fn take(s: String) i64 { ret s.len() as i64; }
fn p(n: i64) i64 { io.println("p{n}"); ret n; }
fn mid(t: str, n: i64, ...xs: Display) String { const b = format(t, ...xs); ret "{b}/{n}"; }
fn named(t: str, a: i64, b: i64, ...xs: Display) String { ret "{t}{a}/{b}"; }
struct L { k: i64 }
impl L { fn mid(self: &L, t: str, n: i64, ...xs: Display) String { const b = format(t, ...xs); ret "{b}/{n}"; } }
fn main() void {
    const s = String.from(LONG); io.println(mid("{s.len()}", take(s)).as_str());
    io.println(mid("{p(1)} {}", p(2), p(3)).as_str());
    const t = String.from(LONG); io.println(named("x", b=t.len() as i64, a=take(t)).as_str());
    const l = L { k: 1 }; const u = String.from(LONG); io.println(l.mid("{u.len()}", take(u)).as_str());
}
""".replace("LONG", LONG), "56/56\np1\np2\np3\n1 3/2\nx56/56\n56/56\n"),
    "display_call_owned_fixed_arguments_move_once": ("""import std.io;
struct L { k: i64 }
impl L { fn mid(self: &L, t: str, k: i64, s: String, ...xs: Display) String { ret "{t}|{s}|{k}"; } }
fn none() Option[i64] { ret None; }
fn fm(t: str, s: String, ...xs: Display) usize { ret s.len(); }
fn go() Option[i64] { const st = String.from(LONG); const r = fm("{}", st, none()?); ret Some(1); }
fn go2() Option[i64] { const l = L { k: 1 }; const r = l.mid("{}", 3, String.from(LONG), none()?); ret Some(1); }
fn main() void { const l = L { k: 3 }; const t: str = "abc"; const st = String.from("hello"); io.println(l.mid(t, s=st, k=4).as_str()); const a = go(); const b = go2(); io.println("{a.is_none()} {b.is_none()}"); }
""".replace("LONG", LONG), "abc|hello|4\ntrue true\n"),
    "display_call_exclusive_view_parameter_takes_the_slot": ("""import std.io;
fn put(t: str, o: &str!, ...xs: Display) void { *o = "changed"; }
struct L { k: i64 }
impl L { fn put(self: &L, t: str, o: &str!, ...xs: Display) void { *o = "again"; } }
fn main() void { const st = String.from("abcdefghijklmnopqrstuvwxyz"); var s: str = st.as_str(); put("{}", &s!, 1); io.println("s={s} st={st}"); const l = L { k: 1 }; l.put("{}", &s!, 2); io.println("s={s}"); }
""", "s=changed st=abcdefghijklmnopqrstuvwxyz\ns=again\n"),
    "display_method_without_a_template": ("""import std.io;
struct L { k: i64 }
impl L { fn cnt(self: &L, ...xs: Display) usize { var n: usize = 0; for x : xs { n += x.len(); } ret n; } }
fn main() void { const l = L { k: 1 }; io.println("{}", l.cnt(1, 22, 333)); io.println("{}", l.cnt("a", 2)); }
""", "6\n2\n"),
    "display_tail_texts_pushed_into_a_local_container": ("""import std.io;
fn f(t: str, ...xs: Display) usize { var a: Array[str] = Array.new(); for x : xs { a.push(x); } ret a.len(); }
fn g(...xs: Display) usize { var a: Array[str] = Array.new(); var i: usize = 0; for (i < xs.len()) { a.push(xs[i]); i++; } ret a.len(); }
fn main() void { io.println("{}", f("{}", 4242, 7)); io.println("{}", g(1, 2, 3)); }
""", "2\n3\n"),
    "match_guard_writes_a_disjoint_field": ("""import std.io;
VDEF
@derive(Copy)
struct W { a: V, b: V }
fn main() void { var w = W { a: V { x: 5, y: 1 }, b: V { x: 1, y: 1 } }; const n = match w.b { e if reset(&w.a!) == 2: 0, e: e.x, }; io.println("{n} {w.a.x}"); }
""".replace("VDEF", BATCH5_REVIEW_V), "1 0\n"),
    "match_arm_lends_a_reference_held_by_its_binding": ("""import std.io;
VDEF
struct H { r: &V, n: i64 }
fn main() void { const w = V { x: 5, y: 1 }; const h = H { r: &w, n: 1 }; const r: &V = match h { e: e.r.me(), }; const o: Option[&V] = Some(&w); const q: Option[&V] = match o { Some(p): Some(p.me()), None: None, }; io.println("{r.x} {q.unwrap().y}"); }
""".replace("VDEF", BATCH5_REVIEW_V), "5 1\n"),
})

# Batch 5 review round 2: match lending through elements and method
# results, guard holders, template-less Display callees, named fixed
# arguments, and stores into a local that holds a parameter view.
REJECTED.update({
    "r2_b13_index": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
impl V { fn me(self: &V) &V { ret self; } }
@derive(Copy)
struct A { a: [V; 2], n: i64 }
fn main() void { var o: Option[A] = Some(A { a: [V { x: 5, y: 1 }, V { x: 6, y: 1 }], n: 1 }); const q: Option[&V] = match o { Some(e): Some(e.a[0].me()), None: None, }; o = None; match q { Some(r): io.println("{r.x}"), None: io.println("n"), } }
""", "would yield a reference into an arm's own pattern binding", "S10"),
    "r2_b13_chain": ("""import std.io;
@derive(Copy)
struct I { k: i64 }
impl I { fn mi(self: &I) &I { ret self; } }
@derive(Copy)
struct V { x: i64, inner: I }
impl V { fn me(self: &V) &V { ret self; } }
fn main() void { var o: Option[V] = Some(V { x: 5, inner: I { k: 7 } }); const q: Option[&I] = match o { Some(e): Some(e.me().inner.mi()), None: None, }; o = None; match q { Some(r): io.println("{r.k}"), None: io.println("n"), } }
""", "would yield a reference into an arm's own pattern binding", "S10"),
    "r2_b13_local_index": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
impl V { fn me(self: &V) &V { ret self; } }
@derive(Copy)
struct A { a: [V; 2], n: i64 }
fn main() void { const v = A { a: [V { x: 5, y: 1 }, V { x: 6, y: 1 }], n: 1 }; const q: Option[&V] = match v { e: Some(e.a[0].me()), }; match q { Some(r): io.println("{r.x}"), None: io.println("n"), } }
""", "would yield a reference into an arm's own pattern binding", "S10"),
    "r2_b12_guard_s_write": ("""import std.io;
fn save_true(dst: &str!, src: str) bool { *dst = src; ret true; }
@derive(Copy)
struct V { x: i64, y: i64 }
struct W { v: V, s: String, n: i64 }
fn mk() W { ret W { v: V { x: 5, y: 6 }, s: String.from("abcdefghijklmnopqrstuvwxyz0123456789abc"), n: 1 }; }
fn main() void { var w = mk(); var keep: str = ""; const r = match w.v { e if save_true(&keep!, w.s.as_str()): e.x, _: 2, }; w.s = String.from("x"); io.println("{keep} {r}"); }
""", "cannot mutate `w` while it is shared-borrowed", "S10"),
    "r2_b20_spec": ("""import std.io;
fn cnt(...xs: Display) usize { ret xs.len(); }
fn main() void { const n: i64 = 5; io.println("{cnt(\\"{n:qq}\\", 5)}"); }
""", "unsupported format spec", "S01"),
    "r2_b22_ret_array": ("""import std.io;
fn bad(sep: str, ...xs: Display) Array[str] { var parts: Array[str] = Array.new(); parts.push(sep); for x : xs { parts.push(x); } ret parts; }
fn main() void { const a = bad(",", 1, 22); io.println("{a.len()}"); }
""", "cannot return a borrowed value", "S10"),
    "r2_b22_out": ("""import std.io;
fn bad(out: &Array[str]!, sep: str, ...xs: Display) void { for x : xs { out.push(x); } }
fn main() void { var a: Array[str] = Array.new(); bad(&a!, ",", 1, 22); io.println("{a.len()}"); }
""", "cannot store a view of `xs` through `out`", "S10"),
    "r2_b22_struct_ret": ("""import std.io;
struct Hh { s: str }
fn bad(t: str, ...xs: Display) Hh { var h = Hh { s: t }; for x : xs { h.s = x; } ret h; }
fn main() void { const h = bad("ab", 1, 22); io.println(h.s); }
""", "cannot return a borrowed value", "S10"),
    "r2_b22_struct_out": ("""import std.io;
struct Hh { s: str }
fn bad(out: &Hh!, t: str, ...xs: Display) void { var h = Hh { s: t }; for x : xs { h.s = x; } *out = h; }
fn main() void { var o = Hh { s: "q" }; bad(&o!, "ab", 1, 22); io.println(o.s); }
""", "cannot store a view of or reference to `xs` here", "S10"),
    "r2_b22_struct_through_ref": ("""import std.io;
struct Hh { s: str }
struct W { r: &Hh! }
fn bad(out: &Hh!, ...xs: Display) void { var w = W { r: out }; w.r.s = xs[0]; }
fn main() void { var o = Hh { s: "q" }; bad(&o!, 1); io.println(o.s); }
""", "cannot store a view of or reference to `xs` here", "S10"),
    "r2_b22_struct_local_view": ("""import std.io;
struct Hh { s: str }
fn bad(out: &Hh!) void { var w = Hh { s: out.s }; const st = String.from("abcdefghijklmnopqrstuvwxyz0123456789"); w.s = st.as_str(); *out = w; }
fn main() void { var o = Hh { s: "q" }; bad(&o!); io.println(o.s); }
""", "cannot store a view of or reference to `st` here", "S10"),
})

VALID.update({
    "r2_b11_idx": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
impl V { fn idx(self: &V) usize { ret 0; } }
fn main() void { var a: Array[V] = Array.new(); a.push(V { x: 4, y: 4 }); const v = V { x: 5, y: 1 }; const r: &V = match v { e: a.get_ref(e.idx()), }; io.println("{r.x}"); }
""", '4\n'),
    "r2_b11_cnt": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
struct S { r: &V, n: i64 }
fn cnt(v: &V) i64 { ret v.x; }
fn main() void { const z = V { x: 9, y: 9 }; const v = V { x: 5, y: 1 }; const s: S = match v { e: S { r: &z, n: cnt(&e) }, }; io.println("{s.r.x} {s.n}"); }
""", '9 5\n'),
    "r2_b13_stored_ref_ok": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
impl V { fn me(self: &V) &V { ret self; } }
struct W { r: &V }
fn main() void { const z = V { x: 3, y: 3 }; const o: Option[W] = Some(W { r: &z }); const q: Option[&V] = match o { Some(e): Some(e.r.me()), None: None, }; match q { Some(r): io.println("{r.x}"), None: io.println("n"), } }
""", '3\n'),
    "r2_b12_guard": ("""import std.io;
fn save_true(dst: &str!, src: str) bool { *dst = src; ret true; }
@derive(Copy)
struct V { x: i64, y: i64 }
struct W { v: V, s: String, n: i64 }
fn mk() W { ret W { v: V { x: 5, y: 6 }, s: String.from("abcdefghijklmnopqrstuvwxyz0123456789abc"), n: 1 }; }
fn main() void { var w = mk(); var keep: str = ""; const r = match w.v { e if save_true(&keep!, w.s.as_str()): e.x, _: 2, }; w.v = V { x: 1, y: 1 }; io.println("{keep} {r} {w.v.x}"); }
""", 'abcdefghijklmnopqrstuvwxyz0123456789abc 5 1\n'),
    "r2_b20_free": ("""import std.io;
fn cnt(...xs: Display) String { var b = String.new(); for x : xs { b.push_str(x); b.push_str("|"); } ret b; }
fn p(n: i64) i64 { io.print("p{n} "); ret n; }
fn main() void { const t = cnt("{p(1)}", p(2)); io.println(t.as_str()); }
""", 'p1 p2 1|2|\n'),
    "r2_b20_braces": ("""import std.io;
fn cnt(...xs: Display) String { var b = String.new(); for x : xs { b.push_str(x); b.push_str("|"); } ret b; }
fn main() void { const n: i64 = 5; io.println(cnt("{n}", "a{{b}}", 2).as_str()); }
""", '5|a{b}|2|\n'),
    "r2_b21_named": ("""import std.io;
fn nstr() Option[str] { ret None; }
fn mid(t: str, v: str, s: String, ...xs: Display) usize { ret v.len() + s.len(); }
fn go() Option[i64] { const st = String.from("abcdefghijklmnopqrstuvwxyz0123456789"); const r = mid("{}", s=st, v=nstr()?); ret Some(1); }
fn main() void { const r = go(); io.println("done"); }
""", 'done\n'),
    "r2_b21_named_ok": ("""import std.io;
fn some() Option[str] { ret Some("ab"); }
fn mid(t: str, v: str, s: String, ...xs: Display) usize { ret v.len() + s.len(); }
fn go() Option[usize] { const st = String.from("abcdefghijklmnopqrstuvwxyz0123456789"); const r = mid("{}", s=st, v=some()?); ret Some(r); }
fn main() void { io.println("{go().unwrap()}"); }
""", '38\n'),
    "r2_b21_method": ("""import std.io;
fn nstr() Option[str] { ret None; }
struct L { k: i64 }
impl L { fn mid(self: &L, t: str, v: str, s: String, ...xs: Display) usize { ret v.len() + s.len(); } }
fn go() Option[i64] { const l = L { k: 1 }; const st = String.from("abcdefghijklmnopqrstuvwxyz0123456789"); const r = l.mid("{}", s=st, v=nstr()?); ret Some(1); }
fn main() void { const r = go(); io.println("done"); }
""", 'done\n'),
    "r2_b22_join": ("""import std.io;
fn join(sep: str, ...xs: Display) String { var parts: Array[str] = Array.new(); for x : xs { parts.push(x); parts.push(sep); } var b = String.new(); for p : parts { b.push_str(p); } ret b; }
fn main() void { io.println(join(",", 1, 22, 333).as_str()); }
""", '1,22,333,\n'),
    "r2_b22_method": ("""import std.io;
struct J { sep: str }
impl J { fn join(self: &J, ...xs: Display) String { var parts: Array[str] = Array.new(); for x : xs { parts.push(x); parts.push(self.sep); } var b = String.new(); for p : parts { b.push_str(p); } ret b; } }
fn main() void { const j = J { sep: ";" }; io.println(j.join(1, 22).as_str()); }
""", '1;22;\n'),
    "r2_b22_struct": ("""import std.io;
struct Hh { s: str }
fn f(t: str, ...xs: Display) usize { var h = Hh { s: t }; for x : xs { h.s = x; } ret h.s.len(); }
fn main() void { io.println("{f(\\"ab\\", 1, 22)}"); }
""", '2\n'),
    "r2_b22_struct_inner_ok": ("""import std.io;
struct Hh { s: str }
fn f(out: &Hh!) usize { var w = Hh { s: out.s }; const st = String.from("abcdefghijklmnopqrstuvwxyz0123456789"); w.s = st.as_str(); ret w.s.len(); }
fn main() void { var o = Hh { s: "q" }; io.println("{f(&o!)}"); }
""", '36\n'),
})


# Batch 6: a slice's elements belong to its lender even behind `&xs!`
# (C20gz); only a local bound from `&items!` of the call's own variadic
# tail writes them.
REJECTED.update({
    "slice_element_field_write_through_an_exclusive_slice_reference": ("""import std.io;
struct W { s: String, x: i64 }
fn f(xs: [W]) void { var r = &xs!; r[0].s = String.from(LONGQ); r[0].x = 9; }
fn main() void { const a: [W; 1] = [W { s: String.from(LONGQ), x: 1 }]; const v = a[0].s.as_str(); f(&a); io.println("{v} {a[0].x}"); }
""".replace("LONGQ", LONG), "cannot assign through a shared reference", "S07"),
    "slice_element_write_through_an_exclusive_slice_parameter": ("""import std.io;
fn g(r: &[i64]!) void { r[0] = 7; }
fn f(xs: [i64]) void { var y = xs; g(&y!); }
fn main() void { const a: [i64; 3] = [1, 2, 3]; f(&a); io.println("{a[0]}"); }
""", "cannot assign through a shared reference", "S07"),
    "slice_element_method_through_an_exclusive_slice_reference": ("""import std.io;
fn f(xs: [String]) void { var r = &xs!; r[0].push_str("zz"); }
fn main() void { const a: [String; 1] = [String.from("ab")]; f(&a); io.println("{a[0]}"); }
""", "exclusive receiver requires a mutable local variable or parameter", "S07"),
    "variadic_buffer_reference_rebound_to_slice_parameter": ("""import std.io;
fn f(xs: [i64], ...items: i64) void { var ys = xs; var r = &items!; for i : 0..2 { r[0] = 99; r = &ys!; } }
fn main() void { const a: [i64; 2] = [1, 2]; f(&a, 3, 4); io.println("{a[0]}"); }
""", "cannot rebind variadic buffer reference `r` to another slice", "S07"),
    "variadic_buffer_reference_mut_ref_alias": ("""import std.io;
type SR = &[i64]!;
fn set_ref(p: &SR!, s: SR) void { *p = s; }
fn f(xs: [i64], ...items: i64) void { var ys = xs; var r = &items!; for i : 0..2 { r[0] = 99; set_ref(&r!, &ys!); } }
fn main() void { const a: [i64; 2] = [1, 2]; f(&a, 3, 4); io.println("{a[0]}"); }
""", "cannot take an exclusive reference to variadic buffer reference `r`", "S07"),
    "variadic_parameter_direct_overwrite": ("""import std.io;
fn f(xs: [i64], ...items: i64) void { items = xs; (&items!)[0] = 999; }
fn main() void { const a: [i64; 2] = [1, 2]; f(&a, 10, 20); io.println("{a[0]}"); }
""", "cannot overwrite variadic parameter `items`", "S07"),
    "variadic_buffer_reference_deref_overwrite": ("""import std.io;
fn f(xs: [i64], ...items: i64) void { var r = &items!; *r = xs; r[0] = 999; }
fn main() void { const a: [i64; 2] = [1, 2]; f(&a, 10, 20); io.println("{a[0]}"); }
""", "cannot overwrite a slice through `&[T]!`", "S07"),
    "variadic_buffer_reference_smuggled_deref_overwrite": ("""import std.io;
struct Hold { p: &[i64]! }
fn f(xs: [i64], ...items: i64) void { var b = Hold { p: &items! }; *(b.p) = xs; (&items!)[0] = 999; }
fn main() void { const a: [i64; 2] = [1, 2]; f(&a, 10, 20); io.println("{a[0]}"); }
""", "cannot escape a variadic buffer reference", "S07"),
    "variadic_buffer_reference_generic_overwrite": ("""import std.io;
struct Hold { p: &[i64]! }
fn overwrite_g[T](p: &T!, v: T) void { *p = v; }
fn f(xs: [i64], ...items: i64) void { var b = Hold { p: &items! }; overwrite_g(b.p, xs); (&items!)[0] = 999; }
fn main() void { const a: [i64; 2] = [1, 2]; f(&a, 10, 20); io.println("{a[0]}"); }
""", "cannot escape a variadic buffer reference", "S07"),
    # Batch 7: a generic body's value conversions are checked per
    # specialization (C20ez, C20gp).
    "generic_argument_for_a_concrete_function_slot": ("""import std.io;
fn lend(h: fn(&String) usize) usize { const s = String.from("abc"); ret h(&s); }
fn call[T](v: T) usize { ret lend(v); }
fn clear(s: &String!) usize { s.push_str("x"); ret 1; }
fn main() void { io.println("{call(clear)}"); }
""", "expected `fn(&String) usize`, got `fn(&String!) usize`", "S01"),
    "generic_store_through_a_concrete_slot": ("""import std.io;
type F = fn(i64) i64;
fn one(x: i64) i64 { ret x; }
fn put[T](slot: &F!, v: T) void { *slot = v; }
fn main() void { var f: F = one; put(&f!, 5 as i64); io.println("{f(1)}"); }
""", "got `i64`", "S01"),
    "generic_nested_argument_returned_as_concrete": ("""import std.io;
fn conv[T](o: Option[T]) Option[fn(i64) i64] { ret o; }
fn main() void { match conv[i64](Option.Some(5 as i64)) { Some(f): io.println("{f(1)}"), None: io.println("n") }; }
""", "expected `Option[fn(i64) i64]`, got `Option[i64]`", "S01"),
    "generic_operator_result_stored_as_the_parameter": ("""import std.io;
fn f[T](x: T, y: f64) Option[T] { ret Option.Some(y * 1.5); }
fn main() void { io.println("{f(2 as i64, 1.5).unwrap()}"); }
""", "expected `i64`, got `f64`", "S01"),
    "generic_operator_result_returned_as_concrete": ("""import std.io;
fn f[T: Copy](x: T) i64 { ret x + x; }
fn main() void { io.println("{f(1.5)}"); }
""", "expected `i64`, got `f64`", "S01"),
    "generic_array_literal_element_of_another_type": ("""import std.io;
fn f[T: Copy](x: T, y: f64) T { const z: [T; 2] = [y, x]; ret z[0]; }
fn main() void { io.println("{f(2 as i64, 1.5)}"); }
""", "expected `i64`, got `f64`", "S01"),
    "generic_unannotated_arm_of_another_type": ("""import std.io;
fn f[T: Copy](x: T, y: f64, k: bool) T { const r = match k { false: x, true: y }; ret r; }
fn main() void { io.println("{f(1 as i64, 1.5, true)}"); }
""", "expected `i64`, got `f64`", "S01"),
    "generic_unannotated_element_of_another_type": ("""import std.io;
fn f[T: Copy](x: T, y: str) str { const a = [y, x]; ret a[1]; }
fn main() void { const r = f(5 as i64, "abc"); io.println("{r}"); }
""", "expected `str`, got `i64`", "S01"),
    "match_guard_mutates_a_scrutinee_behind_a_call": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
fn id(r: &V!) &V! { ret r; }
fn reset(r: &V!) i64 { *r = V { x: 99, y: 88 }; ret 0; }
fn f(r: &V!) i64 { ret match *id(r) { e if reset(r) == 1: e.x, e: e.y }; }
fn main() void { var v = V { x: 1, y: 2 }; io.println("{f(&v!)}"); }
""", "cannot pass `r` as an exclusive reference while it is borrowed", "S10"),
    "scrutinee_payload_is_not_typed_by_the_result": ("""import std.io;
fn g[T](r: T) Option[i64] { ret match Option.Some(r) { Some(v): Option.Some(v), None: Option.None }; }
fn main() void { match g(true) { Some(v): io.println("{v}"), None: io.println("n") }; }
""", "expected `i64`, got `bool`", "S01"),
    "generic_power_float_exponent_in_integer_type_parameter_slot": ("""import std.io;
fn f[T](x: T, y: f64) T { ret x ** y; }
fn main() void { const r: i64 = f(2 as i64, 1.5) + 1; io.println("{r}"); }
""", "expected `i64`, got `f64`", "S01"),
    "display_tail_forwarded_to_str_variadic_returns_element": ("""import std.io;
fn pk(...ys: str) str { ret ys[0]; }
fn pick(t: str, ...xs: Display) str { ret pk(...xs); }
fn main() void { const s = pick("{}", 123456789); io.println("{s}"); }
""", "which does not outlive this function", "S10"),
    "display_tail_forwarded_to_generic_variadic_returns_option": ("""import std.io;
fn pk[T](...ys: T) Option[T] { ret Some(ys[0]); }
fn pick(t: str, ...xs: Display) Option[str] { ret pk(...xs); }
fn main() void { const o = pick("{}", 123456789); match o { Some(s): io.println("{s}"), None: io.println("n") }; }
""", "which does not outlive this function", "S10"),
    "match_guard_mutates_dereferenced_scrutinee": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
fn reset(r: &V!) i64 { *r = V { x: 99, y: 88 }; ret 0; }
fn f(r: &V!) i64 { ret match *r { e if reset(r) == 1: e.x + 100, e: e.y }; }
fn main() void { var v = V { x: 1, y: 2 }; io.println("{f(&v!)}"); }
""", "cannot pass `r` as an exclusive reference while it is borrowed", "S10"),
    "variadic_buffer_reference_passed_to_slice_mut_helper": ("""import std.io;
fn overwrite(p: &[i64]!, xs: [i64]) void { *p = xs; }
fn f(xs: [i64], ...items: i64) void { var r = &items!; overwrite(r, xs); r[0] = 999; }
fn main() void { const a: [i64; 2] = [1, 2]; f(&a, 10, 20); io.println("{a[0]}"); }
""", "cannot pass a variadic buffer reference as `&[T]!`", "S07"),
    "option_none_qualified_passes_as_a_number": ("""import std.io;
fn bad(x: i64) i64 { ret x; }
fn main() void { io.println("{bad(Option.None)}"); }
""", "arg 1: expected i64, got Option[<error>]", "S08"),
    "result_ok_qualified_passes_as_a_number": ("""import std.io;
fn bad(x: i64) i64 { ret x; }
fn main() void { io.println("{bad(Result.Ok(2.5))}"); }
""", "arg 1: expected i64, got Result[f64, <error>]", "S08"),
    "unconstrained_result_err_scrutinee_leaks": ("""import std.io;
fn main() void { const n = match Result.Err(String.from(LONGQ)) { Ok(v): 1, Err(e): 2, }; io.println("{n}"); }
""".replace("LONGQ", LONG), "cannot infer a complete runtime type", "S14"),
})
VALID.update({
    "variadic_buffer_writes_through_its_exclusive_reference": ("""import std.io;
fn slice_update(...items: f64) f64 { var reference = &items!; reference[0]++; reference[1] += reference[0]; ret reference[1]; }
fn upd2(...items: i64) i64 { const r = &items!; r[0] = 10; ret r[0] + r[1]; }
fn g(r: &[i64; 3]!) void { r[0] = 7; }
fn read(xs: [i64]) i64 { const r = &xs!; ret r[0] + r[2]; }
fn main() void { var a: [i64; 3] = [1, 2, 3]; g(&a!); io.println("{slice_update(1.0, 2.0)} {upd2(1, 2)} {a[0]} {read(&a)}"); }
""", "4 12 7 10\n"),
})


# Batch 6: a qualified constructor of a generic enum takes its type from
# the payloads or the expected type, or is S14 (C20fs); every payload is
# checked against its field in generic code too (C20fw).
REJECTED.update({
    "generic_unit_variant_without_a_type_passes_as_a_number": ("""import std.io;
enum Mb[T] { Som(T), Non }
fn bad(x: i64) i64 { ret x; }
fn main() void { io.println("{bad(Mb.Non)}"); }
""", "cannot infer type argument `T` of `Mb.Non`", "S14"),
    "generic_payload_variant_without_a_type_passes_as_a_number": ("""import std.io;
enum Ei[A, B] { L(A), R(B) }
fn bad(x: i64) i64 { ret x; }
fn main() void { io.println("{bad(Ei.L(2.5))}"); }
""", "cannot infer type argument `B` of `Ei.L`", "S14"),
    "generic_constructor_shared_payload_for_an_exclusive_field": ("""import std.io;
fn put(r: &i64!) i64 { *r = 9; ret 0; }
fn wrap[T](o: Option[&T]) Option[Option[&T!]] { ret Option.Some(o); }
fn main() void { const x: i64 = 3; const r = wrap(Some(&x)); const k = match r { Some(Some(p)): put(p), _: 0, }; io.println("{x}"); }
""", "Option.Some payload: expected Option[&T!], got Option[&T]", "S08"),
    "generic_constructor_value_for_a_reference_field": ("""import std.io;
fn mk[T](v: T) Option[&T] { ret Option.Some(v); }
fn main() void { const k = mk(5); io.println("{k.is_some()}"); }
""", "Option.Some payload: expected &T, got T", "S08"),
    "generic_function_value_runs_its_template": ("""import std.io;
fn sz[T]() usize { ret size_of[T](); }
fn main() void { const k: fn() usize = sz; io.println("{k()}"); }
""", "a generic function cannot be used as a function value yet", "S06"),
    "generic_function_value_matches_another_parameter_by_name": ("""import std.io;
fn show[T: Display](x: &T) void { io.println("{x}"); }
fn g[T: Display](x: &T) void { const f: fn(&T) void = show; f(x); }
fn main() void { const s: i64 = 5; g(&s); }
""", "a generic function cannot be used as a function value yet", "S06"),
    "generic_constructor_other_struct_payload": ("""import std.io;
struct W[T] { v: T }
struct X[T] { v: T, w: T }
enum E[T] { A(X[T]), N }
fn mk[T](w: W[T]) E[T] { ret E.A(w); }
fn main() void { const e = mk(W { v: 1 }); io.println("ok"); }
""", "E.A payload: expected X[T], got W[T]", "S08"),
})
VALID.update({
    # `?` of a `Copy` operand reads it in place (C20gx: a copy leaked 16
    # bytes; through a reference its payload shell was shared and freed twice).
    "copy_try_operands_read_in_place": ("""import std.io;
@derive(Copy)
struct V { a: i64 }
struct Hd { o: Option[V], err: Result[i64, V] }
fn f(h: &Hd!) Option[i64] { const v = h.o?; ret Some(v.a); }
fn fe(h: &Hd!) Result[i64, V] { const x = h.err?; ret Result.Ok(x); }
fn g(op: Option[i64]) Option[i64] { const k = op?; ret Some(k); }
fn s(op: Option[V]) Option[i64] { const v = op?; ret Some(v.a + op.unwrap().a); }
fn t(n: i64) Option[i64] { var op: Option[i64] = None; const a = (op = Some(n))?; const b = (op = Some(n + 1))?; ret Some(a + b + op.unwrap()); }
fn r(x: Result[V, i64]) Result[i64, i64] { const v = x?; ret Ok(v.a); }
fn main() void { var h = Hd { o: Some(V { a: 7 }), err: Result.Err(V { a: 42 }) }; const re = fe(&h!); const ev = match re { Result.Ok(_): 0, Result.Err(v): v.a }; const hv = match h.err { Result.Ok(_): 0, Result.Err(v): v.a }; io.println("{f(&h!).unwrap()} {h.o.unwrap().a} {ev} {hv} {g(Some(4)).unwrap()} {g(None).is_none()} {s(Some(V { a: 7 })).unwrap()} {t(1).unwrap()} {r(Ok(V { a: 4 })).unwrap()} {r(Err(1)).is_err()}"); }
""", "7 7 42 42 4 true 14 5 4 true\n"),
    "generic_enum_constructors_typed_from_context": ("""import std.io;
enum Mb[T] { Som(T), Non }
enum Ei[A, B] { L(A), R(B) }
fn t(m: Mb[String]) usize { ret match m { Som(v): v.len(), Non: 0, }; }
fn mk() Mb[String] { ret Mb.Non; }
fn g[T](x: T) Mb[T] { ret Mb.Non; }
fn wrap[T](v: T) Ei[T, i64] { ret Ei.L(v); }
fn main() void {
    const z: Ei[f64, i64] = Ei.L(2.5); var m: Mb[i64] = Mb.Som(1); m = Mb.Non;
    const arr_mb: [Mb[i32]; 2] = [Mb.Non, Mb.Som(1)];
    const arr_ei: [Ei[f64, i64]; 1] = [Ei.L(2.5)];
    var a: Array[Mb[i64]] = Array.new(); a.push(Mb.Non); a.push(Mb.Som(4));
    const c = true; const k: Mb[i64] = if c { Mb.Non } else { Mb.Som(1) };
    const w = wrap(String.from("q")); const h = g(3); const e = mk();
    const long = String.from(LONG); io.println("{t(Mb.Non)} {t(Mb.Som(long))} {a.len()} {arr_mb.len()} {arr_ei.len()}");
}
""".replace("LONG", LONG), "0 56 2 2 1\n"),
    # Batch 8: `str` behind reference levels (C20gw, C20fx).
    "str_reference_chain_receivers_take_the_view": ("""import std.io;
trait Len { fn n(self: &Self) usize; }
impl Len for str { fn n(self: &str) usize { ret self.len(); } }
fn h(x: &&str) usize { ret x.n(); }
fn main() void { const s: str = "hello"; const r = &s; io.println("{h(&r)}"); }
""", "5\n"),
    "hash_map_keyed_by_str_references": ("""import std.io;
import std.collections.HashMap;
fn main() void { const a: str = "hello"; const b: str = "world"; const ra = &a; const rb = &b; var m: HashMap[&str, i64] = HashMap.new(); m.insert(ra, 1).unwrap(); m.insert(rb, 2).unwrap(); m.insert(ra, 5).unwrap(); match m.get(&ra) { Some(v): io.println("{v}"), None: io.println("none") }; io.println("{m.len()}"); }
""", "5\n2\n"),
    "bound_methods_of_a_str_reference_argument": ("""import std.io;
fn same[T: Eq](a: &T, b: &T) bool { ret a.eq(b); }
fn main() void { const a: str = "hello"; const b: str = "hello"; const ra = &a; const rb = &b; io.println("{same[&str](&ra, &rb)}"); }
""", "true\n"),
    "to_string_of_a_str_reference_chain": ("""import std.io;
fn f(r: &&str) String { ret r.to_string(); }
fn main() void { const a: str = "hello"; const ra = &a; io.println("{f(&ra)}"); }
""", "hello\n"),
    "exclusive_receiver_of_a_str_variable": ("""import std.io;
trait Bump { fn up(self: &Self!) void; fn n(self: &Self) usize; }
impl Bump for str { fn up(self: &str!) void { *self = "zz"; } fn n(self: &str) usize { ret self.len(); } }
fn w(x: &str!) usize { x.up(); ret x.n(); }
fn main() void { var s: str = "hello"; const n = w(&s!); io.println("{n} {s}"); }
""", "2 zz\n"),
    "exclusive_bound_receiver_of_a_str_argument": ("""import std.io;
trait Bump { fn up(self: &Self!) void; }
impl Bump for str { fn up(self: &str!) void { *self = "zz"; } }
impl Bump for i64 { fn up(self: &i64!) void { *self = 9; } }
fn t[T: Bump](x: T) T { var y = x; y.up(); ret y; }
fn main() void { var s: str = "hello"; s.up(); const o: str = "other"; io.println("{s} {t(o)} {t(3 as i64)}"); }
""", "zz zz 9\n"),
    "exclusive_generic_field_read_through_a_shared_reference": ("""import std.io;
struct H[T] { r: &T! }
fn fl[T](h: &H[T]) Option[&T] { ret Option.Some(h.r); }
fn fr[T](h: &H[T]) &T { ret h.r; }
fn shw[T: Display](x: &T) void { io.println("{x}"); }
fn fs[T: Display](h: &H[T]) void { shw(h.r); }
fn main() void { var s: str = "hello-world"; const h = H { r: &s! }; match fl(&h) { Some(v): io.println("{v}"), None: io.println("n") }; io.println("{fr(&h)}"); fs(&h); }
""", "hello-world\nhello-world\nhello-world\n"),
    "exclusive_generic_field_receivers_and_copies": ("""import std.io;
trait Len { fn n(self: &Self) usize; }
impl Len for str { fn n(self: &str) usize { ret self.len(); } }
impl Len for String { fn n(self: &String) usize { ret self.len(); } }
struct H[T] { r: &T! }
fn a[T: Len](h: &H[T]) usize { ret h.r.n(); }
fn c[T: Copy](h: &H[T]) T { ret *h.r; }
fn e[T: Display](h: &H[T]) void { const q = h.r; io.println("{q} {h.r}"); }
fn main() void {
    var s: str = "hello-world"; var o = String.from("owned"); var k: i64 = 7;
    const h = H { r: &s! }; const g = H { r: &o! }; const i = H { r: &k! };
    io.println("{a(&h)} {a(&g)} {c(&h)} {c(&i)}");
    e(&h); e(&i);
}
""", "11 5 hello-world 7\nhello-world hello-world\n7 7\n"),
    "scrutinee_context_literals_and_forwarded_tails": ("""import std.io;
fn id[T](x: T) T { ret x; }
fn f(r: &str, k: &i64) Option[&i64] { ret match id(Option.Some(r)) { Some(v): Option.Some(k), None: Option.None }; }
fn h[T: Copy](r: &T) Option[&T] { ret match Option.Some(r) { Some(v): Option.Some(v), None: Option.None }; }
fn a(k: bool) Array[i64] { ret if k { Array.new() } else { id(Array.new()) }; }
fn pk(...ys: str) Option[str] { ret Some(ys[0]); }
fn mid(...ys: str) Option[str] { ret pk(...ys); }
fn keep(h: &Array[str]!, ...ys: str) void { h.push(ys[0]); }
fn fwd(h: &Array[str]!, ...ys: str) void { keep(h, ...ys); }
fn gk[T: Copy](...ys: T) Option[T] { ret Some(ys[0]); }
fn gm[T: Copy](...ys: T) Option[T] { ret gk(...ys); }
fn half[T: Copy](x: T) [T; 2] { ret [x, 2.5]; }
fn some[T](x: T) Option[T] { ret Some(1.5); }
fn pick[T: Copy](x: T, k: bool) T { const r = if k { 1 } else { x }; ret r; }
fn main() void {
    const k: i64 = 3; const s: str = "abc"; const own = String.from("own");
    match f(&s, &k) { Some(v): io.println("{v}"), None: io.println("n") };
    match h(&k) { Some(v): io.println("{v}"), None: io.println("n") };
    var z = a(false); z.push(4);
    var l: Array[str] = Array.new(); fwd(&l!, own.as_str());
    io.println("{z[0]} {mid(own.as_str()).unwrap()} {l[0]} {gm(own.as_str()).unwrap()} {half(1.0 as f32)[1]} {some(1.0 as f32).unwrap()} {pick(300 as u16, false)}");
}
""", "3\n3\n4 own own own 2.5 1.5 300\n"),
    "generic_values_converted_per_specialization": ("""import std.io;
fn k(x: f64) f64 { ret x + 1.0; }
fn w(x: i64) i64 { ret x + 1; }
fn g[T](x: T) f64 { ret k(x); }
fn h[T](x: T) i64 { ret w(x); }
fn a[T: Copy](x: T) T { ret 1 + x; }
fn b[T: Copy](x: T) T { ret 2 * (1 + x) + 3 * x; }
fn c[T: Copy](x: T) T { ret 1.5 * x; }
fn d[T: Copy](x: T, k: bool) T { ret if k { 1 } else { x }; }
fn e[T: Copy](x: T) [T; 2] { ret [1, x]; }
fn main() void {
    io.println("{g(2.5 as f32)} {h(200 as u8)} {h(-3 as i8)} {a(2 as u8)} {b(4 as u16)} {c(2.0)} {d(9 as u8, false)} {e(3 as u8)[1]}");
}
""", "3.5 201 -2 3 22 3 9 3\n"),
    "str_variadic_forward_and_deref_guard_read_only": ("""import std.io;
@derive(Copy)
struct V { x: i64, y: i64 }
fn pk(...ys: str) str { ret ys[0]; }
fn fwd(...ys: str) str { ret pk(...ys); }
fn rd(r: &V) i64 { ret r.x; }
fn fg(r: &V!) i64 { ret match *r { e if rd(r) == 99: e.x + 100, e: e.y }; }
fn pf[T](x: T, y: f64) T { ret x ** y; }
fn main() void {
    const s = String.from("hello-forward");
    var v = V { x: 1, y: 7 };
    io.println("{fwd(s.as_str())} {fg(&v!)} {pf(4.0, 0.5)}");
}
""", "hello-forward 7 2\n"),
})

# Batch 15: what the false positives fixed there must still reject.
REJECTED.update({
    "closure_literal_out_of_range": ("""import std.io; fn main() void { const a: fn() u8 = || 256; const r = a(); }
""", 'does not fit in `u8`', 'S06'),
    "closure_integer_value_for_float": ("""import std.io; fn main() void { const n: i64 = 3; const a: fn() f64 = || n; const r = a(); }
""", 'closure return type mismatch', 'S01'),
    "closure_integer_elements_for_float": ("""import std.io; fn main() void { const n: i64 = 3; const a: fn() [f64; 1] = || [n]; const r = a(); }
""", 'closure return type mismatch', 'S01'),
    "static_display_fixed_moved_twice": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
 fn ow(t: str, h: Hk, ...xs: Display) String { ret format(t, ...xs); }
 fn mu(t: str, n: &i64!, ...xs: Display) void { *n += 1; }
 fn pk(t: str, ...xs: Display) usize { ret xs.len(); } }
struct E { h: Hk }
impl E { fn eat(self: E, ...xs: Display) usize { ret xs.len(); } fn see(self: &E, ...xs: Display) usize { ret xs.len(); } }
fn main() void { const h = hk("a"); io.println(L.ow("{}", h, 5).as_str()); io.println("{h}"); }
""", "use of moved value 'h'", 'S10'),
    "static_display_template_reads_moved": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
 fn ow(t: str, h: Hk, ...xs: Display) String { ret format(t, ...xs); }
 fn mu(t: str, n: &i64!, ...xs: Display) void { *n += 1; }
 fn pk(t: str, ...xs: Display) usize { ret xs.len(); } }
struct E { h: Hk }
impl E { fn eat(self: E, ...xs: Display) usize { ret xs.len(); } fn see(self: &E, ...xs: Display) usize { ret xs.len(); } }
fn main() void { const h = hk("a"); io.println(L.ow("{h}", h, 5).as_str()); }
""", 'cannot move `h`', 'S10'),
    "qualified_display_receiver_moved": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); }
 fn ow(t: str, h: Hk, ...xs: Display) String { ret format(t, ...xs); }
 fn mu(t: str, n: &i64!, ...xs: Display) void { *n += 1; }
 fn pk(t: str, ...xs: Display) usize { ret xs.len(); } }
struct E { h: Hk }
impl E { fn eat(self: E, ...xs: Display) usize { ret xs.len(); } fn see(self: &E, ...xs: Display) usize { ret xs.len(); } }
fn main() void { const e = E { h: hk("e") }; io.println("{E.eat(e, 2)}"); io.println("{e.h}"); }
""", "use of moved value 'e'", 'S10'),
    "static_display_value_moved_by_later": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
fn ts(s: String) i64 { ret 1; }
fn clr(s: &String!) i64 { s.clear(); s.push_str("zzzzzzzz"); ret 1; }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); } fn im(self: &L, t: str, ...xs: Display) String { ret format(t, ...xs); } }
fn main() void { const l = L { k: 1 }; const s = String.from("a"); const r_ = L.mk("{} {}", s, ts(s)); io.println("{r_}"); }
""", 'cannot move `s` while it is shared-borrowed', 'S10'),
    "static_display_value_changed_by_later": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
impl Display for Hk { fn to_string(self: &Hk) String { ret "<{self.s}>"; } }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) i64 { ret 1; }
fn ts(s: String) i64 { ret 1; }
fn clr(s: &String!) i64 { s.clear(); s.push_str("zzzzzzzz"); ret 1; }
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); } fn im(self: &L, t: str, ...xs: Display) String { ret format(t, ...xs); } }
fn main() void { const l = L { k: 1 }; var s = String.from("a"); const r_ = L.mk("{} {}", s, clr(&s!)); io.println("{r_}"); }
""", 'cannot exclusively borrow `s`', 'S10'),
    "static_display_of_an_array": ("""import std.io;
struct L { k: i64 }
impl L { fn mk(t: str, ...xs: Display) String { ret format(t, ...xs); } fn pk(t: str, ...xs: Display) str { ret xs[0]; } fn cnt(self: &L, t: str, ...xs: Display) usize { ret xs.len(); } fn fm(self: &L, ...xs: i64) usize { ret self.cnt("{}", ...xs); } }
fn void_() void {} fn take(s: String) String { ret s; }
fn main() void { const l = L { k: 1 }; io.println(L.mk("{}", [1, 2]).as_str()); }
""", 'format requires', 'S06'),
    "bound_index_of_text_parameter": ("""import std.io;
fn at[C: Index[usize, i64], I](c: C, i: I) i64 { ret c[i]; }
fn ky[K, C: Index[K, i64]](c: C, k: K) i64 { ret c[k]; }
struct W { q: Array[i64] }
impl Index[usize, i64] for W { fn index(self: &W, i: usize) i64 { ret self.q[i]; } }
fn mk() W { var q: Array[i64] = Array.new(); q.push(4); q.push(6); ret W { q: q }; }
fn main() void { const x = at(mk(), "s"); }
""", 'expected `usize`, got `&str`', 'S01'),
    "bound_index_of_float_parameter": ("""import std.io;
fn at[C: Index[usize, i64], I](c: C, i: I) i64 { ret c[i]; }
fn ky[K, C: Index[K, i64]](c: C, k: K) i64 { ret c[k]; }
struct W { q: Array[i64] }
impl Index[usize, i64] for W { fn index(self: &W, i: usize) i64 { ret self.q[i]; } }
fn mk() W { var q: Array[i64] = Array.new(); q.push(4); q.push(6); ret W { q: q }; }
fn main() void { const x = at(mk(), 1.5); }
""", 'expected `usize`, got `f64`', 'S01'),
    "dereferenced_shared_write": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn f(r: &N) void { (*r).k = 1; }
fn main() void { var n = nn(); f(&n); }
""", 'cannot assign through a shared reference', 'S07'),
    "dereferenced_field_returned": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn f(r: &N) Hk { ret (*r).h; }
fn main() void { const n = nn(); f(&n); }
""", 'cannot move `r.h` out of a reference', 'S10'),
    "dereferenced_field_moved": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn f(r: &N!) void { take((*r).h); }
fn main() void { var n = nn(); f(&n!); }
""", 'cannot move `r.h` out of a reference', 'S10'),
    "dereferenced_field_consumed": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn f(r: &N) void { (*r).h.eat(); }
fn main() void { const n = nn(); f(&n); }
""", 'cannot move `r.h` out of a reference', 'S10'),
    "dereferenced_receiver_consumed": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn f(r: &Hk) void { (*r).eat(); }
fn main() void { const n = nn(); f(&n.h); }
""", 'takes `self` by value', 'S07'),
    "dereferenced_view_outdated": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn main() void { var n = nn(); const s = (*(&n)).h.s.as_str(); n.h = hk("z"); io.println(s); }
""", 'cannot mutate `n` while it is shared-borrowed', 'S10'),
    "dereferenced_value_copied": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn f(r: &N) N { ret *r; }
fn main() void { const n = nn(); f(&n); }
""", 'cannot copy `N` out of a reference', 'S10'),
    "dereferenced_view_through_exclusive": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn main() void { var n = nn(); const r = &n!; const v = (*r).h.s.as_str(); (*r).h.s.push_str("zzzzzzzzzzzzzzzzzzz"); io.println(v); }
""", 'cannot mutate through `r`', 'S10'),
    "dereferenced_shared_push": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn len(self: &Hk) usize { ret self.s.len(); } fn eat(self: Hk) void {} }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn take(h: Hk) void {}
trait Sh { fn sh(self: &Self) i64; fn up(self: &Self!) void; }
struct N { h: Hk, k: i64, a: Array[i64], q: [i64; 2] }
impl Sh for N { fn sh(self: &N) i64 { ret (*self).k; } fn up(self: &N!) void { (*self).k += 1; } }
fn nn() N { ret N { h: hk("old"), k: 1, a: Array.new(), q: [1, 2] }; }
fn pk(n: &N!) &N! { ret n; }
fn f(r: &N) void { (*r).a.push(1); }
fn main() void { const n = nn(); f(&n); }
""", 'exclusive receiver', 'S07'),
})

# Batch 16: what the false positives fixed there must still reject, and holes closed.
REJECTED.update({
    "exclusive_method_behind_two_references": ("""import std.io;
struct Q[T] { v: T, n: i64 }
impl Q[T] { fn bump(self: &Q[T]!) void { self.n += 1; } fn take(self: Q[T]) T { ret self.v; } }
fn a(r: &&Q[String]!) void { r.bump(); }
fn main() void { var q = Q { v: String.from("a"), n: 1 }; const e = &q!; a(&e); io.println("{q.n}"); }
""", 'takes an exclusive receiver', 'S07'),
    "consuming_method_behind_two_references": ("""import std.io;
struct Q[T] { v: T, n: i64 }
impl Q[T] { fn take(self: Q[T]) T { ret self.v; } }
fn a(r: &&Q[String]) String { ret r.take(); }
fn main() void { const q = Q { v: String.from("a"), n: 1 }; const e = &q; io.println("{a(&e)}"); }
""", 'takes `self` by value', 'S07'),
    "loan_through_two_references": ("""import std.io;
struct Q[T] { v: T, n: i64 }
impl Q[T] { fn get(self: &Q[T]) &T { ret &self.v; } }
fn a(r: &&Q[String]) &String { ret r.get(); }
fn main() void {
    const s = String.from("ok");
    var q = Q { v: String.from("a"), n: 1 };
    const e = &q; const g = a(&e);
    q = Q { v: String.from("b"), n: 2 };
    io.println("{g}");
}
""", 'cannot mutate `q` while it is shared-borrowed', 'S10'),
    "mixed_arms_without_the_trait": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct K { a: i64 }
struct N { a: i64 }
impl Val for K { fn v(self: &K) i64 { ret self.a; } }
fn a(c: bool) dyn Val { ret if c { K { a: 1 } } else { N { a: 2 } }; }
fn b() void { const x: [dyn Val; 2] = [K { a: 1 }, 5]; }
fn main() void { const z = if a(true).v() == 1 { K { a: 1 } } else { N { a: 2 } }; }
""", 'expected dyn Val, got N', 'S01'),
    "mixed_arm_borrows_local": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct R { r: &String }
struct K { a: i64 }
impl Val for K { fn v(self: &K) i64 { ret self.a; } }
impl Val for R { fn v(self: &R) i64 { ret self.r.len() as i64; } }
fn bad(c: bool) dyn Val {
    const s = String.from("loc");
    ret if c { K { a: 1 } } else { R { r: &s } };
}
fn main() void { io.println("{bad(false).v()}"); }
""", 'it borrows `s`', 'S10'),
    "mixed_arm_keeps_loan": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct R { r: &String }
struct K { a: i64 }
impl Val for K { fn v(self: &K) i64 { ret self.a; } }
impl Val for R { fn v(self: &R) i64 { ret self.r.len() as i64; } }
fn main() void {
    var s = String.from("loc");
    const x: [dyn Val; 2] = [K { a: 1 }, R { r: &s }];
    s = String.from("new");
    io.println("{x[1].v()}");
}
""", 'cannot mutate `s` while it is shared-borrowed', 'S10'),
    "mixed_arm_moves_owner": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct H { s: String }
struct K { a: i64 }
impl Val for K { fn v(self: &K) i64 { ret self.a; } }
impl Val for H { fn v(self: &H) i64 { ret self.s.len() as i64; } }
fn main() void {
    const h = H { s: String.from("loc") };
    const x: dyn Val = if h.v() == 3 { h } else { K { a: 1 } };
    io.println("{x.v()} {h.v()}");
}
""", "use of moved value 'h'", 'S10'),
    "trait_object_after_concrete_element": ("""import std.io;
trait Val { fn get(self: &Self) i64; }
struct K { a: i64 }
impl Val for K { fn get(self: &K) i64 { ret self.a; } }
fn main() void { const x: dyn Val = K { a: 7 }; const d = [K { a: 2 }, x]; io.println("{d[1].get()}"); }
""", 'expected K, got dyn Val', 'S01'),
    "identity_cast_moves_owner": ("""import std.io;
struct Hk { s: String }
fn main() void {
    const h = Hk { s: String.from("x") };
    const g = h as Hk;
    io.println("{h.s} {g.s}");
}
""", "use of moved value 'h'", 'S10'),
    "identity_cast_through_reference": ("""import std.io;
struct Hk { s: String }
struct W { h: Hk }
fn f(w: &W) Hk { ret w.h as Hk; }
fn main() void { const w = W { h: Hk { s: String.from("x") } }; const a = f(&w); io.println("{a.s} {w.h.s}"); }
""", 'cannot move `w.h` out of a reference', 'S10'),
    "grouped_field_moved_twice": ("""import std.io;
struct In { h: String, t: String }
struct Q { i: In, k: i64 }
fn main() void {
    const q = Q { i: In { h: String.from("h"), t: String.from("t") }, k: 1 };
    const c = (q.i).h;
    io.println("{c} {q.i.h}");
}
""", 'use of moved field `q.i.h`', 'S10'),
    "grouped_field_partial_move": ("""import std.io;
struct In { h: String, t: String }
struct Q { i: In, k: i64 }
fn main() void {
    const q = Q { i: In { h: String.from("h"), t: String.from("t") }, k: 1 };
    const c = ((q.i).h);
    const e = q.i;
    io.println("{c} {e.t}");
}
""", 'use of partially moved field `q.i`', 'S10'),
    "qualified_call_without_type": ("""import std.collections;
fn main() void { const m = collections.HashMap.new(); }
""", 'cannot infer type argument `K`, `V`', 'S08'),
    "alias_arguments_disagree": ("""type Pair = [i64; 2];
type OS = Option[str];
fn same[T](p: [T; 2], o: Option[T]) T { ret o.unwrap(); }
fn main() void { const p: Pair = [1, 2]; const o: OS = Some("x"); const x = same(p, o); }
""", 'expected Option[i64], got OS', 'S08'),
    "field_write_on_integer": ("""import std.io;
trait Tr { fn g(self: &Self) i64; }
struct P { a: i64, b: i64 }
impl Tr for P { fn g(self: &P) i64 { ret 1; } }
enum E { A, B }
fn v() void { }
fn take(n: i64) void { io.println("take {n}"); }
fn main() void {
 var x = P { a: 9, b: 9 };
 var n: i64 = 3; var s = "str"; const h = String.from("h"); const o = Some(3 as i64); var e = E.A; var d: dyn Tr = P { a: 1, b: 2 };
 if n.a == 3 { io.println("eq"); }
}
""", 'no field `a` on type `i64`', 'S04'),
    "field_write_on_enum": ("""import std.io;
trait Tr { fn g(self: &Self) i64; }
struct P { a: i64, b: i64 }
impl Tr for P { fn g(self: &P) i64 { ret 1; } }
enum E { A, B }
fn v() void { }
fn take(n: i64) void { io.println("take {n}"); }
fn main() void {
 var x = P { a: 9, b: 9 };
 var n: i64 = 3; var s = "str"; const h = String.from("h"); const o = Some(3 as i64); var e = E.A; var d: dyn Tr = P { a: 1, b: 2 };
 e.a = 5;
}
""", 'no field `a` on type `E`', 'S04'),
    "field_write_on_trait_object": ("""import std.io;
trait Tr { fn g(self: &Self) i64; }
struct P { a: i64, b: i64 }
impl Tr for P { fn g(self: &P) i64 { ret 1; } }
enum E { A, B }
fn v() void { }
fn take(n: i64) void { io.println("take {n}"); }
fn main() void {
 var x = P { a: 9, b: 9 };
 var n: i64 = 3; var s = "str"; const h = String.from("h"); const o = Some(3 as i64); var e = E.A; var d: dyn Tr = P { a: 1, b: 2 };
 const zz: i64 = d.a; io.println("{zz}");
}
""", 'no field `a` on type `dyn Tr`', 'S04'),
    "index_of_void": ("""import std.io;
trait Tr { fn g(self: &Self) i64; }
struct P { a: i64, b: i64 }
impl Tr for P { fn g(self: &P) i64 { ret 1; } }
enum E { A, B }
fn v() void { }
fn take(n: i64) void { io.println("take {n}"); }
fn main() void {
 var x = P { a: 9, b: 9 };
 var n: i64 = 3; var s = "str"; const h = String.from("h"); const o = Some(3 as i64); var e = E.A; var d: dyn Tr = P { a: 1, b: 2 };
 const zz: i64 = v()[0]; io.println("{zz}");
}
""", '`void` cannot be indexed', 'S04'),
    "index_of_trait_object": ("""import std.io;
trait Tr { fn g(self: &Self) i64; }
struct P { a: i64, b: i64 }
impl Tr for P { fn g(self: &P) i64 { ret 1; } }
enum E { A, B }
fn v() void { }
fn take(n: i64) void { io.println("take {n}"); }
fn main() void {
 var x = P { a: 9, b: 9 };
 var n: i64 = 3; var s = "str"; const h = String.from("h"); const o = Some(3 as i64); var e = E.A; var d: dyn Tr = P { a: 1, b: 2 };
 const zz: i64 = d[0]; io.println("{zz}");
}
""", '`dyn Tr` cannot be indexed', 'S04'),
    "unknown_field_write": ("""import std.io;
trait Tr { fn g(self: &Self) i64; }
struct P { a: i64, b: i64 }
impl Tr for P { fn g(self: &P) i64 { ret 1; } }
enum E { A, B }
fn v() void { }
fn take(n: i64) void { io.println("take {n}"); }
fn main() void {
 var x = P { a: 9, b: 9 };
 var n: i64 = 3; var s = "str"; const h = String.from("h"); const o = Some(3 as i64); var e = E.A; var d: dyn Tr = P { a: 1, b: 2 };
 x.zz = 5;
}
""", 'no field `zz` on type `P`', 'S04'),
    "field_of_assignment_arm": ("""import std.io;
@derive(Copy)
struct P { a: i64, b: i64 }
struct Q { p: P, s: String }
fn mk() Q { ret Q { p: P { a: 1, b: 2 }, s: String.from("s") }; }
fn main() void {
    var x = P { a: 9, b: 9 };
    const n = (match mk() { q: (x = q.p) }).a;
    io.println("{n} {x.a}");
}
""", 'no field `a` on type `void`', 'S04'),
    "array_literal_of_type_parameter_text": ("""import std.io;
fn g[T: Copy](x: T) T { const f: fn() [T; 2] = || [1, 2]; ret f()[0]; }
fn main() void { const s = g("str"); io.println("{s.len()}"); io.println(s); }
""", 'is taken as the type parameter here', 'S01'),
    "array_literal_of_type_parameter_owner": ("""import std.io;
fn g[T](x: T) [T; 1] { const f: fn() [T; 1] = || [1]; ret f(); }
fn main() void { const v = g(String.from("abc")); io.println("{v[0]}"); }
""", 'is taken as the type parameter here', 'S01'),
    "array_literal_of_type_parameter_range": ("""import std.io;
fn mk[T: Copy](f: fn() [T; 2]) T { ret f()[0]; }
fn g[T: Copy](x: T) T { ret mk[T](|| [1, 2]); }
struct H[T] { f: fn() [T; 1] }
fn h[T: Copy](x: T) T { const q: H[T] = H { f: || [300] }; ret (q.f)()[0]; }
fn main() void { const u: u8 = 1; io.println("{g(u)} {h(u)}"); io.println("{g(2.5)}"); }
""", 'does not fit in `u8`', 'S06'),
})

# Batch 17 and the second review of batch 16.
REJECTED.update({
    "field_of_local_named_like_type": ("""import std.io;
struct St { a: i64 }
impl St { fn mk() St { ret St { a: 1 }; } fn a2(self: &St) i64 { ret 2; } fn b(n: i64) i64 { ret n; } }
enum En { X, Y(i64) }
impl En { fn mk() i64 { ret 1; } }
fn main() void { var St: i64 = 3; St.mk = 5; io.println("{St}"); }
""", 'no field `mk` on type `i64`', 'S04'),
    "field_of_parameter_named_like_type": ("""import std.io;
struct St { a: i64 }
impl St { fn mk() St { ret St { a: 1 }; } fn a2(self: &St) i64 { ret 2; } fn b(n: i64) i64 { ret n; } }
enum En { X, Y(i64) }
impl En { fn mk() i64 { ret 1; } }
fn f(St: i64) void { St.mk = 5; }
fn main() void { f(8); }
""", 'no field `mk` on type `i64`', 'S04'),
    "field_of_enum_local_named_like_type": ("""import std.io;
struct St { a: i64 }
impl St { fn mk() St { ret St { a: 1 }; } fn a2(self: &St) i64 { ret 2; } fn b(n: i64) i64 { ret n; } }
enum En { X, Y(i64) }
impl En { fn mk() i64 { ret 1; } }
fn main() void { var St = En.Y(4); St.mk = 5; io.println("{match St { X: 1, Y(n): n }}"); }
""", 'no field `mk` on type `En`', 'S04'),
    "named_argument_of_function_value": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn main() void { const f: fn(String) i64 = |s| s.len() as i64; pi((f)(s=String.from("abc"))); }
""", 'a function type names no parameters', 'S09'),
    "named_argument_of_function_local": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn main() void { const f: fn(i64) i64 = |n| n; pi(f(n=4)); }
""", 'a function type names no parameters', 'S09'),
    "named_argument_after_positional": ("""import std.io;
struct Bag[T] { v: Array[T], n: i64 }
impl Bag[T] {
    fn new() Bag[T] { ret Bag { v: Array.new(), n: 0 }; }
    fn of(x: T) Bag[T] { var a: Array[T] = Array.new(); a.push(x); ret Bag { v: a, n: 1 }; }
    fn tagged(self: Bag[T], n: i64) Bag[T] { var r = self; r.n = n; ret r; }
    fn add(self: Bag[T], x: T) Bag[T] { var r = self; r.v.push(x); r.n += 1; ret r; }
    fn len(self: &Bag[T]) i64 { ret self.v.len() as i64; }
    fn conv[U](self: Bag[T], x: U) Bag[U] { ret Bag.of(x); }
    fn toi(self: Bag[T]) Bag[i64] { ret Bag.of(self.n); }
    fn two(a: Bag[T], b: Bag[T]) Bag[T] { var r = a; r.n = b.n; ret r; }
    fn opt(self: Bag[T]) Option[T] { ret None; }
}
enum Mb[T] { Non, One(T), Two(T, i64) }
fn cntm[T](m: Mb[T]) i64 { ret match m { Non: 0, One(x): 1, Two(x, n): n }; }
fn idd[T](x: T) T { ret x; }
fn ido[T](x: Option[T]) Option[T] { ret x; }
fn cnt[T](x: Option[T]) i64 { ret if x.is_some() { 1 } else { 0 }; }
fn mkb[T](x: T) Bag[i64] { ret Bag.of(7); }
fn frb[T](x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn cvb[T](x: Bag[T], y: T) Bag[i64] { ret Bag.of(x.n); }
fn cbv[T](y: T, x: Bag[T]) Bag[i64] { ret Bag.of(x.n); }
fn oo[T](x: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { None }; }
fn oo2[T](x: Option[T], y: Option[T]) Option[i64] { ret if x.is_some() { Some(1) } else { Some(2) }; }
fn sb(b: &Bag[i64]) void { io.println("bag {b.n} {b.v.len()}"); }
fn so(o: Option[i64]) void { match o { Some(n): io.println("some {n}"), None: io.println("none") }; }
fn pi(n: i64) void { io.println("{n}"); }
fn ps(s: str) void { io.println("{s}"); }
fn main() void { const f: fn(i64, i64) i64 = |n, m| n * 10 + m; pi((f)(3, m=4)); }
""", 'a function type names no parameters', 'S09'),
    "part_reference_returned": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
fn f(w: W) &In { ret &w.i; } fn main() void { const r = f(mw("v")); use(r.h.s.as_str()); }
""", 'a returned reference must be a reference parameter, `&parameter.field` reached through one, or a reference-returning call whose reference arguments are such; its caller then keeps the borrowed argument alive', 'S10'),
    "copied_part_lent": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
fn main() void { var w = mw("v"); const c = w.i.c.me(); w.i.c.set("n"); use(c.v); }
""", 'cannot mutate', 'S10'),
    "copied_part_view_of_local": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
fn f() Cp { const s = String.from("text"); const w = mw(s.as_str()); ret w.i.c; } fn main() void { use(f().v); }
""", 'it borrows `s`', 'S10'),
    "generic_part_view_of_local": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
fn f[T: Copy](w: G[T]) Option[T] { ret w.o; } fn g() Option[str] { const s = String.from("text"); ret f(mg(s.as_str())); } fn main() void { match g() { Some(x): use(x), None: use("n") }; }
""", 'it borrows `s`', 'S10'),
    "generic_array_part_view_of_local": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
fn f[T: Copy](w: G[T]) [T; 2] { ret w.a; } fn g() [str; 2] { const s = String.from("text"); ret f(mg(s.as_str())); } fn main() void { use(g()[0]); }
""", 'it borrows `s`', 'S10'),
    "trait_object_part_view_of_local": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
struct D { d: dyn Fmt2 } trait Fmt2 { fn t(self: &Self) str; } impl Fmt2 for Cp { fn t(self: &Cp) str { ret self.v; } } fn f(d: D) dyn Fmt2 { ret d.d; } fn g() dyn Fmt2 { const s = String.from("text"); ret f(D { d: Cp { a: 1, v: s.as_str() } }); } fn main() void { use(g().t()); }
""", 'cannot return a borrowed value (string view, reference or closure capturing one): it borrows `s`, which does not outlive this function', 'S10'),
    "closure_part_view_of_local": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } fn vw(self: &Hk) str { ret self.s.as_str(); } }
@derive(Copy) struct Cp { a: i64, v: str }
impl Cp { fn me(self: &Cp) &Cp { ret self; } fn vv(self: &Cp) str { ret self.v; } fn set(self: &Cp!, v: str) void { self.v = v; } }
struct In { t: Option[str], h: Hk, c: Cp, a: [str; 2] }
impl In { fn me(self: &In) &In { ret self; } fn tx(self: &In) str { ret self.h.s.as_str(); } }
struct W { i: In, s: String, o: Option[Hk], x: Array[str], z: [Hk; 2] }
struct G[T] { t: T, o: Option[T], a: [T; 2], s: String }
fn hk(s: str) Hk { ret Hk { s: String.from(s) }; }
fn mi(v: str) In { ret In { t: Some(v), h: hk("h"), c: Cp { a: 1, v: v }, a: [v, v] }; }
fn mw(v: str) W { ret W { i: mi(v), s: String.from("s"), o: Some(hk("o")), x: Array.new(), z: [hk("z1"), hk("z2")] }; }
fn mg[T: Copy](v: T) G[T] { ret G { t: v, o: Some(v), a: [v, v], s: String.from("gs") }; }
fn idr[T](x: &T) &T { ret x; }
fn use(s: str) void { io.println(s); }
fn eat[T](x: T) i64 { ret 1; }
struct F { f: fn() str } fn f(x: F) fn() str { ret x.f; } fn g() fn() str { const s = String.from("text"); const v = s.as_str(); ret f(F { f: || v }); } fn main() void { use(g()()); }
""", 'cannot return a borrowed value (string view, reference or closure capturing one): it borrows `s`, which does not outlive this function', 'S10'),
    "opaque_swap_keeps_view": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn main() void { var o = String.from("own"); var s: str = "a"; var t = o.as_str(); sw(&s!, &t!); grow(&o!); io.println(s); }
""", 'cannot exclusively borrow `o`', 'S10'),
    "opaque_swap_in_loop_keeps_view": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn main() void { var o = String.from("own"); var s: str = "a"; var t: str = "b"; for var i : 0..2 { sw(&s!, &t!); t = o.as_str(); } grow(&o!); io.println(s); }
""", 'cannot exclusively borrow `o`', 'S10'),
    "opaque_store_in_loop_keeps_view": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn main() void { var o = String.from("own"); var s = V { t: "a", n: 1 }; var t = V { t: "b", n: 2 }; for var i : 0..2 { both(&s!, &t!); t.t = o.as_str(); } t = V { t: "z", n: 1 }; grow(&o!); io.println(s.t); }
""", 'cannot exclusively borrow `o`', 'S10'),
    "opaque_store_of_reference": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn main() void { var p = String.from("pwn"); var o = String.from("own"); var s = R { r: &p }; var t = R { r: &o }; both(&s!, &t!); grow(&o!); io.println("{s.r.len()}"); }
""", 'cannot exclusively borrow `o`', 'S10'),
    "opaque_store_of_capability": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn main() void { var p = String.from("pwn"); var o = String.from("own"); var s = X { r: &p! }; var t = X { r: &o! }; both(&s!, &t!); grow(&o!); grow(s.r); }
""", 'cannot use `o` while it is exclusively borrowed', 'S10'),
    "opaque_store_of_text_address": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn main() void { var s: str = "a"; var u: str = "u"; var r = &s; var q = &u; both(&r!, &q!); u = "v"; io.println(*r); }
""", 'cannot mutate `u` while it is shared-borrowed', 'S10'),
    "opaque_store_of_dying_reference": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn main() void { var p = String.from("p"); var r = &p; if true { const o = String.from("o"); var q = &o; cp(&r!, &q); } io.println("{r.len()}"); }
""", 'this call may store a view of or reference to `o` into `r`, which would outlive it', 'S10'),
    "opaque_store_through_parameter": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
struct K { v: V } fn f(k: &K!, o: &String) void { var w = V { t: o.as_str(), n: 1 }; both(&k.v!, &w!); } fn main() void { var k = K { v: V { t: "a", n: 1 } }; var o = String.from("own"); f(&k!, &o); grow(&o!); io.println(k.v.t); }
""", 'cannot exclusively borrow `o`', 'S10'),
    "opaque_store_forwarded": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn g[T](a: &T!, b: &T!) void { both(a, b); } fn main() void { var o = String.from("own"); var s: str = "a"; var t = o.as_str(); g(&s!, &t!); grow(&o!); io.println(s); }
""", 'cannot exclusively borrow `o`', 'S10'),
    "opaque_store_of_closure": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn main() void { var o = String.from("own"); const v = o.as_str(); var a: fn() str = || "x"; var b: fn() str = || v; both(&a!, &b!); grow(&o!); io.println(a()); }
""", 'cannot exclusively borrow `o`', 'S10'),
    "bounded_store_of_reference": ("""import std.io;
struct Hk { s: String }
impl Hk { fn free(self: Hk) void { io.println("free {self.s}"); } }
struct V { t: str, n: i64 }
struct R { r: &String }
struct X { r: &String! }
fn both[T](a: &T!, b: &T!) void {}
fn cp[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn sw[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn sv(a: &V!, b: &V!) void { const t = a.t; a.t = b.t; b.t = t; }
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
trait L { fn link(self: &Self!, o: &Self!) void; } struct N { p: Option[&N] } fn lk[T: L](a: &T!, b: &T!) void { a.link(b); } impl L for N { fn link(self: &N!, o: &N!) void { self.p = Some(o); } } fn main() void { var a = N { p: None }; var b = N { p: None }; lk(&a!, &b!); b = N { p: None }; io.println("{a.p.is_some()}"); }
""", 'inside `a` itself', 'S10'),
    "text_put_keeps_view": ("""import std.io;
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn put(a: &str!, b: &str!) void { *a = *b; }
fn cpy(a: &str!, b: &str) void { *a = *b; }
fn sw(a: &str!, b: &str!) void { const x = *a; *a = *b; *b = x; }
struct H { r: &str!, t: str } fn keep(h: &H!, r: &str!) void { h.r = r; }
struct J { t: str } fn setj(j: &J!, t: &str) void { j.t = *t; }
fn main() void { var o = String.from("own"); var s = "a"; var t = "b"; t = o.as_str(); put(&s!, &t!); grow(&o!); io.println(s); }
""", 'cannot exclusively borrow `o`', 'S10'),
    "text_put_keeps_branch_view": ("""import std.io;
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn put(a: &str!, b: &str!) void { *a = *b; }
fn cpy(a: &str!, b: &str) void { *a = *b; }
fn sw(a: &str!, b: &str!) void { const x = *a; *a = *b; *b = x; }
struct H { r: &str!, t: str } fn keep(h: &H!, r: &str!) void { h.r = r; }
struct J { t: str } fn setj(j: &J!, t: &str) void { j.t = *t; }
fn main() void { var o = String.from("own"); var s = "a"; const v = o.as_str(); var t = "b"; if true { t = v; } put(&s!, &t!); grow(&o!); io.println(s); }
""", 'cannot exclusively borrow `o`', 'S10'),
    "text_put_of_address": ("""import std.io;
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn put(a: &str!, b: &str!) void { *a = *b; }
fn cpy(a: &str!, b: &str) void { *a = *b; }
fn sw(a: &str!, b: &str!) void { const x = *a; *a = *b; *b = x; }
struct H { r: &str!, t: str } fn keep(h: &H!, r: &str!) void { h.r = r; }
struct J { t: str } fn setj(j: &J!, t: &str) void { j.t = *t; }
fn main() void { var s = "a"; var u: str = "u"; var r = &u; cpy(&s!, r); u = "z"; io.println(s); }
""", 'cannot mutate `u` while it is shared-borrowed', 'S10'),
    "text_reference_kept": ("""import std.io;
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn put(a: &str!, b: &str!) void { *a = *b; }
fn cpy(a: &str!, b: &str) void { *a = *b; }
fn sw(a: &str!, b: &str!) void { const x = *a; *a = *b; *b = x; }
struct H { r: &str!, t: str } fn keep(h: &H!, r: &str!) void { h.r = r; }
struct J { t: str } fn setj(j: &J!, t: &str) void { j.t = *t; }
fn main() void { var a = "a"; var b = "b"; var h = H { r: &a!, t: "t" }; keep(&h!, &b!); b = "c"; io.println(*h.r); }
""", 'cannot mutate `b` while it is exclusively borrowed', 'S10'),
    "text_put_in_loop": ("""import std.io;
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn put(a: &str!, b: &str!) void { *a = *b; }
fn cpy(a: &str!, b: &str) void { *a = *b; }
fn sw(a: &str!, b: &str!) void { const x = *a; *a = *b; *b = x; }
struct H { r: &str!, t: str } fn keep(h: &H!, r: &str!) void { h.r = r; }
struct J { t: str } fn setj(j: &J!, t: &str) void { j.t = *t; }
fn main() void { var o = String.from("own"); var s = "a"; var t = "b"; var i = 0; for i < 3 { put(&s!, &t!); t = o.as_str(); i += 1; } t = "z"; grow(&o!); io.println(s); }
""", 'cannot exclusively borrow `o` while it is already borrowed', 'S10'),
    "text_put_returned": ("""import std.io;
fn grow(s: &String!) void { s.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"); }
fn put(a: &str!, b: &str!) void { *a = *b; }
fn cpy(a: &str!, b: &str) void { *a = *b; }
fn sw(a: &str!, b: &str!) void { const x = *a; *a = *b; *b = x; }
struct H { r: &str!, t: str } fn keep(h: &H!, r: &str!) void { h.r = r; }
struct J { t: str } fn setj(j: &J!, t: &str) void { j.t = *t; }
fn f() str { var s = "a"; const o = String.from("own"); var q = o.as_str(); put(&s!, &q!); ret s; } fn main() void { io.println(f()); }
""", 'cannot return a borrowed value (string view, reference or closure capturing one): it borrows `o`, which does not outlive this function', 'S10'),
    "local_view_through_reference": ("""import std.io;
struct H { a: Array[str], n: i64 } struct V { t: str }
fn f(a: &Array[str]!) void { const s = String.from("loc"); a.push(s.as_str()); } fn main() void { var a: Array[str] = Array.new(); f(&a!); io.println(a[0]); }
""", 'it would outlive this call', 'S10'),
    "local_view_through_held_reference": ("""import std.io;
struct H { a: Array[str], n: i64 } struct V { t: str }
struct R { r: &Array[str]! } fn f(a: R) void { const s = String.from("loc"); var b = a; b.r.push(s.as_str()); } fn main() void { var a: Array[str] = Array.new(); f(R { r: &a! }); io.println(a[0]); }
""", 'it would outlive this call', 'S10'),
    "parameter_copy_with_local_view_returned": ("""import std.io;
struct H { a: Array[str], n: i64 } struct V { t: str }
fn f(a: Array[str]) Array[str] { const s = String.from("loc"); var b = a; b.push(s.as_str()); ret b; } fn main() void { io.println(f(Array.new())[0]); }
""", 'it borrows `s`', 'S10'),
})

# Batch 17: a view stored through one reference into another variable (plan C20jh).
REJECTED.update({
    "declared_text_stored_beside_owner": ("""import std.io;
fn f[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn main() void { var s: &str = "1"; var o = String.from("dead"); var t: &str = o.as_str(); f(&s!, &t!); o.push_str("mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm"); io.println("{s}"); }
""", 'cannot mutate `o` while it is shared-borrowed', 'S10'),
    "text_stored_through_older_variable": ("""import std.io;
fn f[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn main() void { var s = "1"; var o = String.from("dead"); var t = "2"; t = o.as_str(); f(&s!, &t!); o.push_str("mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm"); io.println("{s}"); }
""", 'cannot mutate `o` while it is shared-borrowed', 'S10'),
    "text_stored_through_capability": ("""import std.io;
fn f[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn main() void { var s = "1"; var o = "dead{1}"; var t = "2"; t = o.as_str(); const p = &s!; f(p, &t!); o.push_str("mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm"); io.println("{s}"); }
""", 'cannot mutate `o` while it is shared-borrowed', 'S10'),
    "text_stored_beside_a_number": ("""import std.io;
fn f[T: Copy](a: &T!, b: &T!, n: i64) void { *a = *b; }
fn main() void { var s = "1"; var o = "dead{1}"; var t = "2"; t = o.as_str(); f(&s!, &t!, 1); o.push_str("mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm"); io.println("{s}"); }
""", 'cannot mutate `o` while it is shared-borrowed', 'S10'),
    "text_stored_by_a_method": ("""import std.io;
struct Q { n: i64 } impl Q { fn f[T: Copy](self: &Q, a: &T!, b: &T!) void { *a = *b; } }
fn main() void { const q = Q { n: 1 }; var s = "1"; var t = "2"; var o = "dead{1}"; t = o.as_str(); q.f(&s!, &t!); o.push_str("mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm"); io.println("{s}"); }
""", 'cannot mutate `o` while it is shared-borrowed', 'S10'),
    "text_stored_in_a_branch": ("""import std.io;
fn f[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn main() void { var s = "1"; var t = "2"; var o = "dead{1}"; t = o.as_str(); if true { f(&s!, &t!); } o.push_str("mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm"); io.println("{s}"); }
""", 'cannot mutate `o` while it is shared-borrowed', 'S10'),
    "reference_stored_through_older_variable": ("""import std.io;
type V = &i64;
fn cp[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn cr[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn cv[T: Copy](a: &T!, b: T) void { *a = b; }
fn nn[T: Copy](a: &T!, b: &T!, n: i64) void { *a = *b; }
fn vp(a: &V!, b: &V!) void { *a = *b; }
struct Q { n: i64 } impl Q { fn m[T: Copy](self: &Q, a: &T!, b: &T!) void { *a = *b; } }
struct H { v: V }
fn hp(a: &H!, b: &H!) void { a.v = b.v; }
fn main() void {
  const base: i64 = 19;
  var o1: i64 = 11;
  var v1: &i64 = &base;
  var v2: &i64 = &base;
  var o0: i64 = 10;
  var v0: &i64 = &base;
  const q = Q { n: 1 }; var k = 0;
  v0 = &o0;
  q.m(&v1!, &v0!);
  o0 = 33;
  io.println("{*v1}");
}
""", 'cannot mutate `o0` while it is shared-borrowed', 'S10'),
    "reference_stored_along_a_chain": ("""import std.io;
type V = &i64;
fn cp[T: Copy](a: &T!, b: &T!) void { *a = *b; }
fn cr[T: Copy](a: &T!, b: &T) void { *a = *b; }
fn cv[T: Copy](a: &T!, b: T) void { *a = b; }
fn nn[T: Copy](a: &T!, b: &T!, n: i64) void { *a = *b; }
fn vp(a: &V!, b: &V!) void { *a = *b; }
struct Q { n: i64 } impl Q { fn m[T: Copy](self: &Q, a: &T!, b: &T!) void { *a = *b; } }
struct H { v: V }
fn hp(a: &H!, b: &H!) void { a.v = b.v; }
fn main() void {
  const base: i64 = 19;
  var v1: &i64 = &base;
  var o0: i64 = 10;
  var v0: &i64 = &base;
  var v2: &i64 = &base;
  var v3: &i64 = &base;
  const q = Q { n: 1 }; var k = 0;
  v2 = &o0;
  cp(&v1!, &v2!);
  for k < 2 { cr(&v0!, &v1); k += 1; } k = 0;
  q.m(&v3!, &v0!);
  o0 = 92;
  io.println("{*v1}");
}
""", 'cannot mutate `o0` while it is shared-borrowed', 'S10'),
})

# A panic is caught by a qoroutine, whose runtime keeps its pool to the end of
# the process: valgrind counts that pool as leaked. Invalid accesses and double
# frees are still checked.
RUNTIME_POOL = {
    "converted_store_with_panicking_hook",
    "replaced_owner_with_panicking_hook",
    "store_through_reference_with_panicking_hook",
    "early_return_with_panicking_hook",
    "converted_early_return_with_panicking_hook",
}

# Batch 18 (plan C20jd, C20je, C20jf, C20ji).
REJECTED.update({
    "cast_target_of_const": ("""import std.io;
struct A { n: i64 }
fn main() void {
  const x = A { n: 1 };
  const c: fn() void = || (x as A).n = 3; c();
  var y = A { n: 1 };
  const e: fn() void = || (y as A).n = 3; y.n = 5; e(); io.println("{y.n}");
}
""", 'cannot assign to a field of const', 'S07'),
    "bounded_methods_behind_shared_references": ("""import std.io;
trait Val { fn v(self: &Self) i64; fn set(self: &Self!, n: i64) void; fn eat(self: Self) i64; }
fn a[T: Val](x: &T!) void { const r = &x; r.set(3); }
fn b[T: Val](x: &T) i64 { const r = &x; ret r.eat(); }
fn c[T: Val](x: &T) void { const r = &x; r.nope(); }
fn main() void { }
""", 'takes an exclusive receiver', 'S07'),
    "aliases_of_references_misused": ("""import std.io;
struct K { s: String }
type KR = &K; type E = &K!; type S = &String; type V = &i64;
fn a(k: KR) K { ret *k; }
fn b(k: KR) void { (*k).s = "x{1}"; }
fn c(k: E) K { ret *k; }
fn d() V { const n: i64 = 1; ret &n; }
fn e(v: V) void { *v = 2; }
fn g(s: S) String { const t = *s; ret t; }
type N = i64; fn h(n: N) i64 { ret *n; }
type P = *i64; fn p(n: P) i64 { ret *n; }
fn main() void { var n: i64 = 1; const v: V = &n; n = 2; io.println("{*v}"); }
""", 'cannot assign through a shared reference', 'S07'),
    "text_reference_swap_keeps_view": ("""import std.io;
fn f[T: Copy](a: &T!, b: &T!) void { const x = *a; *a = *b; *b = x; }
fn main() void { var s: &str = "1"; var o = String.from("dead"); var t: &str = o.as_str(); f(&s!, &t!); o.push_str("mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm"); io.println("{s}"); }
""", 'cannot mutate `o` while it is shared-borrowed', 'S10'),
    "text_reference_store_keeps_view": ("""import std.io;
type V = &str;
fn f(a: &V!, o: &String!) void { *a = o.as_str(); }
fn main() void { var o = String.from("own"); var t: &str = "q"; f(&t!, &o!); o.push_str("mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm"); io.println("{t}"); }
""", 'cannot mutate `o` while it is shared-borrowed', 'S10'),
    "text_reference_pushed": ("""import std.io;
type V = &str;
fn f(a: &V!, o: &Array[&str]!) void { const x: &str = *a; o.push(x); }
fn main() void { var o: Array[&str] = Array.new(); if true { const s = String.from("dead"); var t: &str = s.as_str(); f(&t!, &o!); } io.println("{o.len()} {o[0]}"); }
""", 'refers to an unavailable owner `s`', 'S10'),
    "text_reference_captured": ("""import std.io;
type V = &str;
fn f(a: &V!) fn() &str { const x: &str = *a; ret || x; }
fn main() void { var c: fn() &str = || "n"; if true { const s = String.from("dead"); var t: &str = s.as_str(); c = f(&t!); } io.println(c()); }
""", 'would outlive its owner `s`', 'S10'),
    "text_reference_store_of_dying_view": ("""import std.io;
type V = &str;
fn f(a: &V!, b: &V) void { *a = *b; }
fn main() void { var r: &str = "y"; if true { const s = String.from("dead"); const t: &str = s.as_str(); f(&r!, &t); } io.println("{r}"); }
""", 'which would outlive it', 'S10'),
    "text_reference_store_of_loop_local": ("""import std.io;
type V = &str;
fn f(a: &V!) void { var i = 0; for i < 2 { i += 1; const s = "loc{i}"; *a = s.as_str(); } io.println("{*a}"); }
fn main() void { var t: &str = "a"; f(&t!); }
""", 'it would outlive `s`', 'S10'),
    "text_reference_returned_from_branch": ("""import std.io;
type V = &str;
fn f(a: &V!, c: bool) &str { const x: &str = if c { *a } else { "lit" }; *a = "new"; ret x; }
fn main() void { var r: &str = "y"; if true { const s = String.from("dead"); var t: &str = s.as_str(); r = f(&t!, true); } io.println("{r}"); }
""", 'would outlive its owner `s`', 'S10'),
    "text_reference_returned_in_option": ("""import std.io;
type V = &str;
fn f(a: &V!) Option[&str] { const x: Option[&str] = Some(*a); ret x; }
fn main() void { var r: Option[&str] = None; if true { const s = String.from("dead"); var t: &str = s.as_str(); r = f(&t!); } match r { Some(v): io.println("{v}"), None: io.println("none") }; }
""", 'would outlive its owner `s`', 'S10'),
    "text_reference_returned": ("""import std.io;
type V = &str;
fn f(a: &V!) &str { const x: &str = *a; ret x; }
fn main() void { var r: &str = "y"; if true { const s = String.from("dead"); var t: &str = s.as_str(); r = f(&t!); } io.println("{r}"); }
""", 'would outlive its owner `s`', 'S10'),
    "text_reference_slot_borrowed": ("""import std.io;
type V = &str;
fn f(a: &V!) void { const r: &V = a; *a = "z"; io.println("{*r}"); }
fn main() void { var t: &str = "a"; f(&t!); }
""", 'while it is shared-borrowed', 'S10'),
    "text_reference_slot_pushed": ("""import std.io;
type V = &str;
fn f(a: &V, o: &Array[&V]!) void { o.push(a); }
fn main() void { var o: Array[&V] = Array.new(); if true { var t: &str = "a"; f(&t, &o!); } io.println("{*o[0]}"); }
""", 'refers to an unavailable owner `t`', 'S10'),
    "text_reference_slot_returned": ("""import std.io;
type V = &str;
struct R { r: &V } fn f(a: &V) R { ret R { r: a }; }
fn g() R { var t: &str = "a"; ret f(&t); }
fn main() void { const h = g(); io.println("{*h.r}"); }
""", 'cannot return a borrowed value', 'S10'),
    "text_reference_store_of_local": ("""import std.io;
type V = &str;
fn f(a: &V!) void { const s = String.from("dead"); *a = s.as_str(); }
fn main() void { var t: &str = "x"; f(&t!); io.println("{t}"); }
""", 'it would outlive `s`', 'S10'),
})

# Batch 18 (plan C20jk, C20jl, C20jm).
REJECTED.update({
    "call_result_of_element": ("""import std.io;
fn pi(x: &i64) &i64 { ret x; }
struct P { a: i64, b: i64 }
fn pp(x: &P) &i64 { ret &x.a; }
fn main() void { var q: [i64; 2] = [1, 2]; const r = pi(&q[0]); q[0] = 77; io.println("{*r}"); }
""", 'cannot mutate `q` while it is shared-borrowed', 'S10'),
    "call_result_of_struct_element": ("""import std.io;
fn pi(x: &i64) &i64 { ret x; }
struct P { a: i64, b: i64 }
fn pp(x: &P) &i64 { ret &x.a; }
fn main() void { var q: [P; 2] = [P { a: 1, b: 2 }, P { a: 3, b: 4 }]; const r = pp(&q[0]); q[0] = P { a: 5, b: 6 }; io.println("{*r}"); }
""", 'cannot mutate `q` while it is shared-borrowed', 'S10'),
    "call_result_of_nested_element": ("""import std.io;
fn pi(x: &i64) &i64 { ret x; }
struct P { a: i64, b: i64 }
fn pp(x: &P) &i64 { ret &x.a; }
fn main() void { var q: [[i64; 2]; 2] = [[1, 2], [3, 4]]; const r = pi(&q[0][1]); q[0][1] = 77; io.println("{*r}"); }
""", 'cannot mutate `q` while it is shared-borrowed', 'S10'),
    "call_result_of_field_element": ("""import std.io;
fn pi(x: &i64) &i64 { ret x; }
struct P { a: i64, b: i64 }
fn pp(x: &P) &i64 { ret &x.a; }
struct Q { v: [i64; 2] } fn main() void { var q = Q { v: [1, 2] }; const r = pi(&q.v[0]); q.v[0] = 77; io.println("{*r}"); }
""", 'cannot mutate `q` while it is shared-borrowed', 'S10'),
    "call_result_of_two_elements": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { var q: [i64; 2] = [1, 2]; const r = first(&q[0], &q[1]); q[0] = 9; io.println("{*r}"); }
""", 'cannot mutate `q` while it is shared-borrowed', 'S10'),
    "call_result_of_computed_element": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { var q: [i64; 2] = [1, 2]; const i = 1; const r = pi(&q[i]); q[i] = 9; io.println("{*r}"); }
""", 'cannot mutate `q` while it is shared-borrowed', 'S10'),
    "stored_field_of_call": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { const z: i64 = 1; var a: Array[&i64] = Array.new(); a.push(&z); if true { const w = W { n: 5, k: 1, p: P { a: 7, b: 8 } }; a.push(hold(&w.n).r); } io.println("{*a[a.len() - 1]}"); }
""", 'refers to an unavailable owner `w`', 'S10'),
    "stored_grouped_field_of_call": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { const z: i64 = 1; var a: Array[&i64] = Array.new(); a.push(&z); if true { const w = W { n: 5, k: 1, p: P { a: 7, b: 8 } }; a.push((hold((&w.n))).r); } io.println("{*a[a.len() - 1]}"); }
""", 'refers to an unavailable owner `w`', 'S10'),
    "stored_grouped_reference": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { const z: i64 = 1; var a: Array[&i64] = Array.new(); a.push(&z); if true { const w = W { n: 5, k: 1, p: P { a: 7, b: 8 } }; keep(&a!, ((&w.n))); } io.println("{*a[a.len() - 1]}"); }
""", 'refers to an unavailable owner `w`', 'S10'),
    "stored_grouped_reference_of_if": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { const z: i64 = 1; var a: Array[&i64] = Array.new(); a.push(&z); if true { const w = W { n: 5, k: 1, p: P { a: 7, b: 8 } }; a.push(if w.n > 1 { (&w.n) } else { &z }); } io.println("{*a[a.len() - 1]}"); }
""", 'refers to an unavailable owner `w`', 'S10'),
    "stored_grouped_reference_of_match": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { const z: i64 = 1; var a: Array[&i64] = Array.new(); a.push(&z); if true { const w = W { n: 5, k: 1, p: P { a: 7, b: 8 } }; a.push(match w.n { 5: (&w.p.a), _: &z }); } io.println("{*a[a.len() - 1]}"); }
""", 'refers to an unavailable owner `w`', 'S10'),
    "stored_element_of_literal": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { const z: i64 = 1; var a: Array[&i64] = Array.new(); a.push(&z); if true { const w = W { n: 5, k: 1, p: P { a: 7, b: 8 } }; a.push([[&w.n]][0][0]); } io.println("{*a[a.len() - 1]}"); }
""", 'refers to an unavailable owner `w`', 'S10'),
    "stored_grouped_element_reference": ("""import std.io;
struct W { n: i64, k: i64, p: P }
struct P { a: i64, b: i64 }
struct B { r: &i64 }
struct S { t: str }
fn pi(x: &i64) &i64 { ret x; }
fn hold(x: &i64) B { ret B { r: x }; }
fn setb(b: &B!, r: &i64) void { b.r = r; }
fn keep(a: &Array[&i64]!, r: &i64) void { a.push(r); }
fn first(a: &i64, b: &i64) &i64 { ret a; }
fn main() void { const z: i64 = 1; var a: Array[&i64] = Array.new(); a.push(&z); if true { const w = W { n: 5, k: 1, p: P { a: 7, b: 8 } }; const q: [i64; 2] = [1, 2]; a.push((&q[1])); } io.println("{*a[a.len() - 1]}"); }
""", 'refers to an unavailable owner `q`', 'S10'),
    "stored_grouped_exclusive_reference": ("""import std.io;
struct X { r: &i64! }
struct V { r: &i64!, n: i64 }
struct O { s: String }
fn steal(w: &X!, v: &V!) void { v.r = w.r; }
fn give(r: &i64!, v: &V!) void { v.r = r; }
fn mkx(r: &i64!) X { ret X { r: r }; }
fn unused() void {}
fn pusht(a: &Array[str]!, o: &O) void { a.push(o.s.as_str()); }
fn putr(a: &Array[&O]!, o: &O) void { a.push(o); }
fn main() void { var i: i64 = 1; var j: i64 = 2; var v = V { r: &j!, n: 0 }; give((&i!), &v!); i = 5; io.println("{*v.r}"); }
""", 'cannot mutate `i` while it is exclusively borrowed', 'S10'),
    "stolen_grouped_exclusive_reference": ("""import std.io;
struct X { r: &i64! }
struct V { r: &i64!, n: i64 }
struct O { s: String }
fn steal(w: &X!, v: &V!) void { v.r = w.r; }
fn give(r: &i64!, v: &V!) void { v.r = r; }
fn mkx(r: &i64!) X { ret X { r: r }; }
fn unused() void {}
fn pusht(a: &Array[str]!, o: &O) void { a.push(o.s.as_str()); }
fn putr(a: &Array[&O]!, o: &O) void { a.push(o); }
fn main() void { var i: i64 = 1; var j: i64 = 2; var v = V { r: &j!, n: 0 }; var w = X { r: &i! }; steal((&w!), (&v!)); *w.r = 6; io.println("{*v.r}"); }
""", 'cannot mutate `w` while it is exclusively borrowed', 'S10'),
    "stored_exclusive_field_of_literal": ("""import std.io;
struct X { r: &i64! }
struct V { r: &i64!, n: i64 }
struct O { s: String }
fn steal(w: &X!, v: &V!) void { v.r = w.r; }
fn give(r: &i64!, v: &V!) void { v.r = r; }
fn mkx(r: &i64!) X { ret X { r: r }; }
fn unused() void {}
fn pusht(a: &Array[str]!, o: &O) void { a.push(o.s.as_str()); }
fn putr(a: &Array[&O]!, o: &O) void { a.push(o); }
fn main() void { var i: i64 = 1; var j: i64 = 2; var v = V { r: &j!, n: 0 }; if true { var k: i64 = 3; give(X { r: &k! }.r, &v!); } io.println("{*v.r}"); }
""", 'refers to an unavailable owner `k`', 'S10'),
    "stored_grouped_owner_reference": ("""import std.io;
struct X { r: &i64! }
struct V { r: &i64!, n: i64 }
struct O { s: String }
fn steal(w: &X!, v: &V!) void { v.r = w.r; }
fn give(r: &i64!, v: &V!) void { v.r = r; }
fn mkx(r: &i64!) X { ret X { r: r }; }
fn unused() void {}
fn pusht(a: &Array[str]!, o: &O) void { a.push(o.s.as_str()); }
fn putr(a: &Array[&O]!, o: &O) void { a.push(o); }
fn main() void { var a: Array[&O] = Array.new(); if true { const o = O { s: "own{1}" }; putr(&a!, (&o)); } io.println(a[0].s.as_str()); }
""", 'refers to an unavailable owner `o`', 'S10'),
    "stored_view_of_grouped_element": ("""import std.io;
struct X { r: &i64! }
struct V { r: &i64!, n: i64 }
struct O { s: String }
fn steal(w: &X!, v: &V!) void { v.r = w.r; }
fn give(r: &i64!, v: &V!) void { v.r = r; }
fn mkx(r: &i64!) X { ret X { r: r }; }
fn unused() void {}
fn pusht(a: &Array[str]!, o: &O) void { a.push(o.s.as_str()); }
fn putr(a: &Array[&O]!, o: &O) void { a.push(o); }
fn main() void { var a: Array[str] = Array.new(); if true { const o = [O { s: "own{1}" }]; pusht(&a!, (&o[0])); } io.println(a[0]); }
""", 'refers to an unavailable owner `o`', 'S10'),
    "stored_grouped_exclusive_element": ("""import std.io;
struct X { r: &i64! }
struct V { r: &i64!, n: i64 }
struct O { s: String }
fn steal(w: &X!, v: &V!) void { v.r = w.r; }
fn give(r: &i64!, v: &V!) void { v.r = r; }
fn mkx(r: &i64!) X { ret X { r: r }; }
fn unused() void {}
fn pusht(a: &Array[str]!, o: &O) void { a.push(o.s.as_str()); }
fn putr(a: &Array[&O]!, o: &O) void { a.push(o); }
fn main() void { var q: [i64; 2] = [1, 2]; var j: i64 = 2; var v = V { r: &j!, n: 0 }; give((&q[0]!), &v!); q[0] = 5; io.println("{*v.r}"); }
""", 'cannot mutate `q` while it is exclusively borrowed', 'S10'),
    "stored_exclusive_field_of_call": ("""import std.io;
struct X { r: &i64! }
struct V { r: &i64!, n: i64 }
struct O { s: String }
fn steal(w: &X!, v: &V!) void { v.r = w.r; }
fn give(r: &i64!, v: &V!) void { v.r = r; }
fn mkx(r: &i64!) X { ret X { r: r }; }
fn unused() void {}
fn pusht(a: &Array[str]!, o: &O) void { a.push(o.s.as_str()); }
fn putr(a: &Array[&O]!, o: &O) void { a.push(o); }
fn main() void { var i: i64 = 1; var j: i64 = 2; var v = V { r: &j!, n: 0 }; give(mkx(&i!).r, &v!); const c = &i; *v.r = 9; io.println("{*c}"); }
""", 'cannot shared-borrow `i` while it is exclusively borrowed', 'S10'),
    "bitwise_or_of_large_literal": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn mi(x: i32) i32 { ret x; }
fn ms(x: i8) i8 { ret x; }
fn mu(x: u64) u64 { ret x; }
fn main() void { const z = m(1) | 256; io.println("={z}"); }
""", 'integer literal 256 does not fit in `u8`', 'S06'),
    "large_literal_bitwise_or": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn mi(x: i32) i32 { ret x; }
fn ms(x: i8) i8 { ret x; }
fn mu(x: u64) u64 { ret x; }
fn main() void { const z = 256 | m(1); io.println("={z}"); }
""", 'integer literal 256 does not fit in `u8`', 'S06'),
    "bitwise_or_of_negative_literal": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn mi(x: i32) i32 { ret x; }
fn ms(x: i8) i8 { ret x; }
fn mu(x: u64) u64 { ret x; }
fn main() void { const z = m(1) | -1; io.println("={z}"); }
""", 'integer literal -1 does not fit in `u8`', 'S06'),
    "bitwise_or_of_signed_literal": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn mi(x: i32) i32 { ret x; }
fn ms(x: i8) i8 { ret x; }
fn mu(x: u64) u64 { ret x; }
fn main() void { const z = ms(1) | 128; io.println("={z}"); }
""", 'integer literal 128 does not fit in `i8`', 'S06'),
    "bitwise_or_of_wider_value": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w32(x: u32) u32 { ret x; }
fn w64(x: u64) u64 { ret x; }
fn i6(x: i64) i64 { ret x; }
fn i1(x: i8) i8 { ret x; }
fn main() void { const z: u8 = m(1) | w32(256); io.println("={z}"); }
""", 'expected `u8`, found `u32`', 'S01'),
    "generic_bitwise_or_of_large_literal": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w32(x: u32) u32 { ret x; }
fn o[T: Copy](x: T) T { ret x | 256; } fn main() void { io.println("={o(m(1))}"); }
""", 'integer literal 256 does not fit in `u8`', 'S06'),
    "constant_bitwise_or_of_wider_value": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w32(x: u32) u32 { ret x; }
const A: u8 = 1; const C: u32 = 256; const B: u8 = A | C; fn main() void { io.println("={B}"); }
""", 'expected `u8`, found `u32`', 'S01'),
    "generic_bitwise_or_of_wider_value": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w32(x: u32) u32 { ret x; }
fn o[T: Copy](x: T, y: u32) T { ret x | y; } fn main() void { io.println("={o(m(1), w32(256))}"); }
""", 'not valid for u8 and u32', 'S01'),
})

# Batch 18 review: parts of temporaries, bitwise literals, `&&dyn`.
REJECTED.update({
    "moved_beside_field_of_literal": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    const w = mt(5); two(B { r: &w, k: 1 }.r, eat(w));
}
""", 'cannot move `w` while it is shared-borrowed', 'S10'),
    "moved_beside_element_of_literal": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    const w = mt(5); two([&w][0], eat(w));
}
""", 'cannot move `w` while it is shared-borrowed', 'S10'),
    "moved_beside_field_of_call": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    const w = mt(5); two(hold(&w).r, eat(w));
}
""", 'cannot move `w` while it is shared-borrowed', 'S10'),
    "aliased_exclusive_field_of_literal": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var n = mt(1); both(M { r: &n! }.r, &n!);
}
""", 'holds the exclusive capability of `n`', 'S10'),
    "aliased_exclusive_field_after": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var n = mt(1); both(&n!, M { r: &n! }.r);
}
""", 'holds the exclusive capability of `n`', 'S10'),
    "shared_field_beside_exclusive": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var n = mt(1); mix(B { r: &n, k: 1 }.r, &n!);
}
""", 'cannot exclusively borrow `n` while it is already borrowed', 'S10'),
    "shared_and_exclusive_parts": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var n = mt(1); mix(hold(&n).r, holdm(&n!).r);
}
""", 'holds the exclusive capability of `n`', 'S10'),
    "viewed_owner_of_stored_exclusive": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var z = mt(1); var w = mt(5); var b = M { r: &z! }; b.r = M { r: &w! }.r; const t = w.s.as_str(); chg(&b!); io.println(t);
}
""", 'cannot use `w` while it is exclusively borrowed', 'S10'),
    "viewed_owner_of_exclusive_element": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var z = mt(1); var w = mt(5); var b = M { r: &z! }; setb(&b!, [&w!][0]); const t = w.s.as_str(); chg(&b!); io.println(t);
}
""", 'cannot use `w` while it is exclusively borrowed', 'S10'),
    "borrowed_owner_of_exclusive_field": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var z = mt(1); var w = mt(5); var b = M { r: &z! }; b.r = holdm(&w!).r; const t = &w; chg(&b!); io.println("{t.s}");
}
""", 'cannot use `w` while it is exclusively borrowed', 'S10'),
    "selected_field_of_dead_local": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var a: Array[&W] = Array.new(); if true { const y = mt(2); const x = mt(1); a.push(H2 { r: &x, q: &y }.q); } io.println("{a[0].s}");
}
""", 'refers to an unavailable owner `y`', 'S10'),
    "computed_element_of_dead_local": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var a: Array[&W] = Array.new(); const x = mt(1); if true { const y = mt(2); var i = 1; a.push([&x, &y][i]); } io.println("{a[0].s}");
}
""", 'refers to an unavailable owner `y`', 'S10'),
    "field_through_get_ref_of_dead_local": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var a: Array[&W] = Array.new(); if true { const y = mt(2); var d: Array[B] = Array.new(); d.push(hold(&y)); a.push(d.get_ref(0).r); } io.println("{a[0].s}");
}
""", 'refers to an unavailable owner `y`', 'S10'),
    "slice_element_of_dead_local": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var a: Array[&W] = Array.new(); if true { const y = mt(2); const h = [&y]; a.push(h.view(0, 1)[0]); } io.println("{a[0].s}");
}
""", 'refers to an unavailable owner `y`', 'S10'),
    "field_through_reference_of_dead_local": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var a: Array[&W] = Array.new(); if true { const y = mt(2); const h = hold(&y); a.push((&h).r); } io.println("{a[0].s}");
}
""", 'refers to an unavailable owner `y`', 'S10'),
    "replaced_owner_of_get_ref_field": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }

fn main() void {
    var w = mt(1); var d: Array[B] = Array.new(); d.push(hold(&w)); var o: Array[&W] = Array.new(); o.push(d.get_ref(0).r); w = mt(2); io.println("{o[0].s}");
}
""", 'cannot mutate `w` while it is shared-borrowed', 'S10'),
    "nested_field_through_method_reference": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }
struct E { b: B } struct P { p: &E } impl P { fn e(self: &P) &E { ret self.p; } }
fn main() void {
    var a: Array[&W] = Array.new(); if true { const y = mt(2); const e = E { b: hold(&y) }; const p = P { p: &e }; a.push(p.e().b.r); } io.println("{a[0].s}");
}
""", 'refers to an unavailable owner `y`', 'S10'),
    "closure_of_exclusive_field": ("""import std.io;
struct W { s: String, n: i64 }
struct B { r: &W, k: i64 }
struct H2 { r: &W, q: &W }
struct Hn { b: B, q: &W }
struct M { r: &W! }
fn mt(n: i64) W { ret W { s: "text{n}", n: n }; }
fn hold(w: &W) B { ret B { r: w, k: 1 }; }
fn holdm(w: &W!) M { ret M { r: w }; }
fn two(a: &W, b: i64) void { io.println("{a.s} {b}"); }
fn both(a: &W!, b: &W!) void { a.n = 1; b.n = 2; io.println("{a.n}"); }
fn mix(a: &W, b: &W!) void { b.s = "new{b.n}"; io.println("{a.s}"); }
fn eat(w: W) i64 { ret w.n; }
fn bump(w: &W!) void { w.n += 1; }
fn chg(b: &M!) void { b.r.s = "changed{b.r.n}"; }
fn setb(b: &M!, w: &W!) void { b.r = w; }
fn mk(w: &W!) fn() void { ret || w.s = "zz{w.n}"; }
fn main() void {
    var w = mt(5); const c = mk(M { r: &w! }.r); const t = w.s.as_str(); c(); io.println(t);
}
""", 'cannot use `w` while it is exclusively borrowed', 'S10'),
    "bitwise_or_of_large_power": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w(x: i64) i64 { ret x; }
fn s(x: i16) i16 { ret x; }
fn k[T](x: T) T { ret (2 ** 10) | x; }
fn k2[T](x: T) T { ret x & (2 ** 4 - 1); }
fn k3[T](x: T, c: bool) T { ret x | (if c { 1 } else { 300 }); }
fn main() void {
    const a: u8 = (2 ** 10) | m(1); io.println("{a}");
}
""", 'integer literal 1024 does not fit in `u8`', 'S06'),
    "bitwise_or_of_wrapped_shift": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w(x: i64) i64 { ret x; }
fn s(x: i16) i16 { ret x; }
fn k[T](x: T) T { ret (2 ** 10) | x; }
fn k2[T](x: T) T { ret x & (2 ** 4 - 1); }
fn k3[T](x: T, c: bool) T { ret x | (if c { 1 } else { 300 }); }
fn main() void {
    const a: u8 = (300 << 64) | m(1); io.println("{a}");
}
""", 'integer literal 300 does not fit in `u8`', 'S06'),
    "bitwise_or_of_negative_power": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w(x: i64) i64 { ret x; }
fn s(x: i16) i16 { ret x; }
fn k[T](x: T) T { ret (2 ** 10) | x; }
fn k2[T](x: T) T { ret x & (2 ** 4 - 1); }
fn k3[T](x: T, c: bool) T { ret x | (if c { 1 } else { 300 }); }
fn main() void {
    const a: u8 = m(1) | (-(2 ** 3)); io.println("{a}");
}
""", 'integer literal -8 does not fit in `u8`', 'S06'),
    "generic_bitwise_or_of_large_power": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w(x: i64) i64 { ret x; }
fn s(x: i16) i16 { ret x; }
fn k[T](x: T) T { ret (2 ** 10) | x; }
fn k2[T](x: T) T { ret x & (2 ** 4 - 1); }
fn k3[T](x: T, c: bool) T { ret x | (if c { 1 } else { 300 }); }
fn main() void {
    io.println("{k[u8](m(1))}");
}
""", 'integer literal 1024 does not fit in `u8`', 'S06'),
    "generic_bitwise_or_of_large_branch": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w(x: i64) i64 { ret x; }
fn s(x: i16) i16 { ret x; }
fn k[T](x: T) T { ret (2 ** 10) | x; }
fn k2[T](x: T) T { ret x & (2 ** 4 - 1); }
fn k3[T](x: T, c: bool) T { ret x | (if c { 1 } else { 300 }); }
fn main() void {
    io.println("{k3[u8](m(1), true)}");
}
""", 'integer literal 300 does not fit in `u8`', 'S06'),
    "bitwise_or_of_large_branch": ("""import std.io;
fn m(x: u8) u8 { ret x; }
fn w(x: i64) i64 { ret x; }
fn s(x: i16) i16 { ret x; }
fn k[T](x: T) T { ret (2 ** 10) | x; }
fn k2[T](x: T) T { ret x & (2 ** 4 - 1); }
fn k3[T](x: T, c: bool) T { ret x | (if c { 1 } else { 300 }); }
fn main() void {
    const a: u8 = m(1) | (if m(1) > 2 { 1 } else { 256 }); io.println("{a}");
}
""", 'integer literal 256 does not fit in `u8`', 'S06'),
    "nested_trait_object_call": ("""import std.io;
trait Val { fn v(self: &Self) i64; }
struct W { a: i64 }
impl Val for W { fn v(self: &W) i64 { ret self.a; } }
fn f(x: &&dyn Val) i64 { ret x.v(); }
fn main() void { const d: dyn Val = W { a: 3 }; const r = &d; io.println("{f(&r)}"); }
""", 'of a trait object is called through one reference', 'S07'),
})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 1, help="programs checked at a time")
    arguments = parser.parse_args()
    qz = str(arguments.qz.resolve())
    valgrind = shutil.which("valgrind")

    def check_rejected(root, name, entry):
        source, message = entry[0], entry[1]
        code = entry[2] if len(entry) > 2 else "S10"
        built, _ = build(qz, root, f"rejected_{name}", source)
        text = built.stdout + built.stderr
        if built.returncode == 0 or f"error[{code}]" not in text or message not in text:
            return [f"rejected {name}: expected {code} {message!r}, got {text[-300:]!r}"]
        return []

    def check_valid(root, name, entry):
        source, expected = entry
        built, binary = build(qz, root, name, source)
        if built.returncode != 0:
            return [f"{name}: build failed {(built.stdout + built.stderr)[-400:]!r}"]
        failures = []
        run = subprocess.run([str(binary)], text=True, capture_output=True, timeout=60)
        if run.returncode != 0 or run.stdout != expected:
            failures.append(f"{name}: expected {expected!r}, got {(run.stdout + run.stderr)[-300:]!r}")
        if valgrind:
            leaks = "no" if name in RUNTIME_POOL else "full"
            checked = subprocess.run([valgrind, "-q", f"--leak-check={leaks}", "--error-exitcode=9", str(binary)],
                                     text=True, capture_output=True, timeout=300)
            if checked.returncode != 0:
                failures.append(f"{name}: valgrind {checked.stderr[-300:]!r}")
        return failures

    with tempfile.TemporaryDirectory(prefix="quazi-borrow-audit-") as directory, ThreadPoolExecutor(arguments.jobs) as pool:
        root = Path(directory)
        checks = [pool.submit(check_rejected, root, *item) for item in REJECTED.items()]
        checks += [pool.submit(check_valid, root, *item) for item in VALID.items()]
        failures = [failure for check in checks for failure in check.result()]
    assert not failures, "\n".join(failures)
    print(f"PASS borrow audit: {len(REJECTED)} unsafe programs rejected, {len(VALID)} safe ones exact "
          f"(valgrind: {'yes' if valgrind else 'no'})")


if __name__ == "__main__":
    main()
