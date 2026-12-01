#!/usr/bin/env python3
"""Check D-037 stages 1-2b: `str` views, shared (`&T`) and exclusive (`&T!`)
references
(and aggregates holding them) inside structs, enums, generic structs and
arrays, with regions inferred from the
owners (no lifetime syntax). `ok_*` programs run, `err_*` programs are
rejected with S10: the owner is mutated, moved or dropped while an
aggregate holding its view lives, or the aggregate escapes (return, store
through a parameter, outer scope, closure capture), or a value whose type
runs a user `free` hook would hold a local's view (the hook runs after the
owner may have changed)."""

import argparse
import subprocess
import tempfile
from pathlib import Path

CASES = {
    "err_array_push": "import std.io;\nstruct Name { first: str }\nfn main() i32 { var owner = String.from(\"Ada\"); var all: Array[Name] = Array.new(); all.push(Name { first: owner.as_str() }); owner.push_str(\"!\"); io.println(\"{all.len()}\"); ret 0; }\n",
    "err_caller_mutates": "import std.io;\nstruct Name { first: str }\nfn first_word(text: str) Name { ret Name { first: text[0:3] }; }\nfn main() i32 { var owner = String.from(\"Ada Lovelace\"); const n = first_word(owner.as_str()); owner.push_str(\"!\"); io.println(\"{n.first}\"); ret 0; }\n",
    "err_closure": "import std.io;\nstruct Name { first: str }\nfn main() i32 { var owner = String.from(\"Ada\"); const n = Name { first: owner.as_str() }; const show: fn() i32 = || n.first.bytes_len() as i32; owner.push_str(\"!\"); ret show(); }\n",
    "err_drop_owner_move": "import std.io;\nstruct Name { first: str }\nfn consume(s: String) void {}\nfn main() i32 { const owner = String.from(\"Ada\"); const n = Name { first: owner.as_str() }; consume(owner); io.println(\"{n.first}\"); ret 0; }\n",
    "err_enum_payload_scope": "import std.io;\nfn main() i32 { var o: Option[str] = None; if true { const owner = String.from(\"Ada\"); o = Some(owner.as_str()); } io.println(\"{o.is_some()}\"); ret 0; }\n",
    "err_enum_return": "fn make() Option[str] { const owner = String.from(\"Ada\"); ret Some(owner.as_str()); }\nfn main() i32 { const o = make(); ret 0; }\n",
    "err_field_assign": "import std.io;\nstruct Name { first: str }\nfn main() i32 { var owner = String.from(\"Ada\"); var n = Name { first: \"x\" }; n.first = owner.as_str(); owner.push_str(\"!\"); io.println(\"{n.first}\"); ret 0; }\n",
    "err_field_assign_scope": "import std.io;\nstruct Name { first: str }\nfn main() i32 { var n = Name { first: \"x\" }; if true { const owner = String.from(\"Ada\"); n.first = owner.as_str(); } io.println(\"{n.first}\"); ret 0; }\n",
    "err_field_of_param_mut": "import std.io;\nstruct Name { first: str, last: str }\nfn last_of(n: Name) str { ret n.last; }\nfn main() i32 { var owner = String.from(\"Ada Lovelace\"); const l = last_of(Name { first: owner[0:3], last: owner[4:] }); owner.push_str(\"!\"); io.println(\"{l}\"); ret 0; }\n",
    "err_generic": "import std.io;\nstruct Wrap[T] { value: T }\nfn main() i32 { var owner = String.from(\"Ada\"); const w = Wrap { value: owner.as_str() }; owner.push_str(\"!\"); io.println(\"{w.value}\"); ret 0; }\n",
    "err_match_field": "import std.io;\nstruct Name { first: str }\nfn main() i32 { var owner = String.from(\"Ada\"); const n = Name { first: owner.as_str() }; const f = match n { Name { first } => first }; owner.push_str(\"!\"); io.println(\"{f}\"); ret 0; }\n",
    "err_moved_struct": "import std.io;\nstruct Name { first: str }\nfn main() i32 { var owner = String.from(\"Ada\"); const n = Name { first: owner.as_str() }; const m = n; owner.push_str(\"!\"); io.println(\"{m.first}\"); ret 0; }\n",
    "err_mutate_owner": "import std.io;\nstruct Name { first: str }\nfn main() i32 { var owner = String.from(\"Ada\"); const n = Name { first: owner.as_str() }; owner.push_str(\"!\"); io.println(\"{n.first}\"); ret 0; }\n",
    "err_nested": "import std.io;\nstruct Inner { s: str }\nstruct Outer { i: Inner, n: i32 }\nfn main() i32 { var owner = String.from(\"Ada\"); const o = Outer { i: Inner { s: owner.as_str() }, n: 1 }; owner.push_str(\"!\"); io.println(\"{o.i.s}\"); ret 0; }\n",
    "err_return_local": "struct Name { first: str }\nfn make() Name { const owner = String.from(\"Ada\"); ret Name { first: owner.as_str() }; }\nfn main() i32 { const n = make(); ret n.first.bytes_len() as i32; }\n",
    "err_scope": "import std.io;\nstruct Name { first: str }\nfn main() i32 { var n = Name { first: \"x\" }; if true { const owner = String.from(\"Ada\"); n = Name { first: owner.as_str() }; } io.println(\"{n.first}\"); ret 0; }\n",
    "err_store_param": "struct Name { first: str }\nfn fill(out: &Name!) void { const owner = String.from(\"Ada\"); *out = Name { first: owner.as_str() }; }\nfn main() i32 { var n = Name { first: \"x\" }; fill(&n!); ret n.first.bytes_len() as i32; }\n",
    "err_store_through_param": "struct Name { first: str }\nfn keep(out: &Array[Name]!, n: Name) void { out.push(n); }\nfn fill(out: &Array[Name]!) void { const owner = String.from(\"Ada\"); keep(out, Name { first: owner.as_str() }); }\nfn main() i32 { var all: Array[Name] = Array.new(); fill(&all!); ret all.len() as i32; }\n",
    "ok_after_last_use": "import std.io;\nstruct Name { first: str }\nfn main() i32 { var owner = String.from(\"Ada\"); const n = Name { first: owner.as_str() }; io.println(\"{n.first}\"); owner.push_str(\"!\"); io.println(\"{owner}\"); ret 0; }\n",
    "ok_enum_local": "import std.io;\nfn main() i32 { const owner = String.from(\"Ada\"); const o: Option[str] = Some(owner.as_str()); const v = o.unwrap(); io.println(\"{v}\"); ret 0; }\n",
    "ok_field_assign_local": "import std.io;\nstruct Name { first: str }\nfn main() i32 { const owner = String.from(\"Ada\"); var n = Name { first: \"x\" }; n.first = owner.as_str(); io.println(\"{n.first}\"); ret 0; }\n",
    "ok_field_of_param": "import std.io;\nstruct Name { first: str, last: str }\nfn last_of(n: Name) str { ret n.last; }\nfn main() i32 { const owner = String.from(\"Ada Lovelace\"); const l = last_of(Name { first: owner[0:3], last: owner[4:] }); io.println(\"{l}\"); ret 0; }\n",
    "ok_local_struct": "import std.io;\nstruct Name { first: str, last: str }\nfn main() i32 { const owner = String.from(\"Ada Lovelace\"); const n = Name { first: owner[0:3], last: owner[4:] }; io.println(\"{n.last}, {n.first}\"); ret 0; }\n",
    "ok_return_param": "import std.io;\nstruct Name { first: str }\nfn first_word(text: str) Name { ret Name { first: text[0:3] }; }\nfn main() i32 { const owner = String.from(\"Ada Lovelace\"); const n = first_word(owner.as_str()); io.println(\"{n.first}\"); ret 0; }\n",
    "err_dropmoveowner": "import std.io;\nstruct D { first: str }\nimpl D { fn free(self: D) void { io.println(\"drop {self.first}\"); } }\nfn consume(s: String) void {}\nfn main() i32 { const owner = String.from(\"abcabcabcabcabcabcabcabc\"); const n = D { first: owner.as_str() }; consume(owner); ret 0; }\n",
    "err_dropfield": "import std.io;\nstruct D { first: str }\nimpl D { fn free(self: D) void { io.println(\"drop {self.first}\"); } }\nfn main() i32 { var n = D { first: \"x\" }; const owner = String.from(\"abcabcabcabcabcabcabcabc\"); n.first = owner.as_str(); ret 0; }\n",
    "err_dropopt": "import std.io;\nstruct D { first: str }\nimpl D { fn free(self: D) void { io.println(\"drop {self.first}\"); } }\nfn main() i32 { var o: Option[D] = None; const owner = String.from(\"abcabcabcabcabcabcabcabc\"); o = Some(D { first: owner.as_str() }); ret 0; }\n",
    "err_droparr": "import std.io;\nstruct D { first: str }\nimpl D { fn free(self: D) void { io.println(\"drop {self.first}\"); } }\nfn main() i32 { var all: Array[D] = Array.new(); const owner = String.from(\"abcabcabcabcabcabcabcabc\"); all.push(D { first: owner.as_str() }); ret 0; }\n",
    "err_ref_callee_stores_local": "struct R { r: &i32 }\nfn fill(out: &R!) void { const x: i32 = 5; out.r = &x; }\nfn main() i32 { const y: i32 = 0; var w = R { r: &y }; fill(&w!); ret *w.r; }\n",
    "err_ref_callee_stores_shared": "struct R { r: &i32 }\nfn keep(out: &R!, p: &i32) void { out.r = p; }\nfn main() i32 { const y: i32 = 0; var w = R { r: &y }; var x: i32 = 7; keep(&w!, &x); x = 3; ret *w.r; }\n",
    "err_ref_free_hook_ref_ref": "import std.io;\nstruct D { r: &i32 }\nimpl D { fn free(self: D) void { io.println(\"{*self.r}\"); } }\nfn main() i32 { var x: i32 = 1; const d = D { r: &x }; ret 0; }\n",
    "err_ref_moved_holder": "struct R { r: &i32 }\nfn main() i32 { var x: i32 = 7; const v = R { r: &x }; const m = v; x = 1; ret *m.r; }\n",
    "err_ref_nested_ref_field": "struct W { r: Option[&Option[&i32]] }\nfn main() i32 { ret 0; }\n",
    "err_ref_return_local_ref": "struct R { r: &i32 }\nfn make() R { const x: i32 = 5; ret R { r: &x }; }\nfn main() i32 { const v = make(); ret *v.r; }\n",
    "err_ref_return_param_ref_mutate": "import std.io;\nstruct R { r: &i32 }\nfn wrap(p: &i32) R { ret R { r: p }; }\nfn main() i32 { var x: i32 = 7; const v = wrap(&x); x = 1; io.println(\"{*v.r}\"); ret 0; }\n",
    "err_ref_scope_field": "struct R { r: &i32 }\nfn main() i32 { const z: i32 = 0; var v = R { r: &z }; if true { const x: i32 = 5; v.r = &x; } ret *v.r; }\n",
    "err_ref_scope_ref": "struct R { r: &i32 }\nfn main() i32 { const z: i32 = 0; var v = R { r: &z }; if true { const x: i32 = 5; v = R { r: &x }; } ret *v.r; }\n",
    "err_ref_shared_ref_mutate": "import std.io;\nstruct R { r: &i32 }\nfn main() i32 { var x: i32 = 5; const v = R { r: &x }; x = 6; io.println(\"{*v.r}\"); ret 0; }\n",
    "ok_ref_enum_ref": "import std.io;\nenum Slot { Has(&i32), Empty }\nfn main() i32 { const x: i32 = 4; const s = Slot.Has(&x); const n = match s { Has(r) => *r, Empty => 0 }; io.println(\"{n}\"); ret 0; }\n",
    "ok_ref_nested_holder": "import std.io;\nstruct R { r: &i32 }\nstruct Outer { inner: R, tag: i32 }\nfn main() i32 { const x: i32 = 3; const o = Outer { inner: R { r: &x }, tag: 1 }; io.println(\"{*o.inner.r}\"); ret 0; }\n",
    "ok_ref_return_param_ref": "import std.io;\nstruct R { r: &i32 }\nfn wrap(p: &i32) R { ret R { r: p }; }\nfn main() i32 { const x: i32 = 7; const v = wrap(&x); io.println(\"{*v.r}\"); ret 0; }\n",
    "err_ref_reassign_new_owner": "struct R { r: &i32 }\nfn main() i32 { const a: i32 = 1; var b: i32 = 2; var v = R { r: &a }; v.r = &b; b = 3; ret *v.r; }\n",
    "ok_ref_reassign_field": "import std.io;\nstruct R { r: &i32 }\nfn main() i32 { const a: i32 = 1; const b: i32 = 2; var v = R { r: &a }; v.r = &b; io.println(\"{*v.r}\"); v = R { r: &a }; io.println(\"{*v.r}\"); ret 0; }\n",
    "ok_view_reassign_field": "import std.io;\nstruct S { s: str }\nfn main() i32 { const a = String.from(\"a\"); const b = String.from(\"bb\"); var v = S { s: a.as_str() }; v.s = b.as_str(); io.println(\"{v.s}\"); ret 0; }\n",
    "err_ref_field_read_literal_scope": "struct R { r: &i32 }\nfn main() i32 { const z: i32 = 0; var v = R { r: &z }; if true { const x: i32 = 41; const t = R { r: &x }; v = R { r: t.r }; } ret *v.r; }\n",
    "err_ref_field_read_param_store": "import std.io;\nstruct R { r: &i32 }\nfn bad(out: &R!) void { const x: i32 = 41; const t = R { r: &x }; out.r = t.r; }\nfn main() i32 { const z: i32 = 0; var v = R { r: &z }; bad(&v!); io.println(\"{*v.r}\"); ret 0; }\n",
    "err_ref_field_read_scope": "struct R { r: &i32 }\nfn main() i32 { const z: i32 = 0; var v = R { r: &z }; if true { const x: i32 = 41; const t = R { r: &x }; v.r = t.r; } ret *v.r; }\n",
    "err_ref_field_read_self_store": "struct R { r: &i32 }\nimpl R { fn bad(self: &R!) void { const x: i32 = 41; const u = R { r: &x }; self.r = u.r; } }\nfn main() i32 { const z: i32 = 0; var v = R { r: &z }; v.bad(); ret *v.r; }\n",
    "err_ref_local_ref_param_store": "struct R { r: &i32 }\nfn bad(out: &R!) void { const x: i32 = 41; const r: &i32 = &x; out.r = r; }\nfn main() i32 { const z: i32 = 0; var v = R { r: &z }; bad(&v!); ret *v.r; }\n",
    "err_ref_param_field_mutate": "struct P { a: i32 }\nstruct R { r: &i32 }\nfn point(out: &R!, p: &P) void { out.r = &p.a; }\nfn main() i32 { const z: i32 = 0; var p = P { a: 9 }; var v = R { r: &z }; point(&v!, &p); p.a = 1; ret *v.r; }\n",
    "err_ref_self_reference": "struct S { a: i32, r: &i32 }\nfn main() i32 { const z: i32 = 0; var s = S { a: 1, r: &z }; s.r = &s.a; s.a = 5; ret *s.r; }\n",
    "err_ref_self_reference_move": "import std.io;\nstruct T { s: String, r: &String }\nfn eat(s: String) void {}\nfn main() i32 { const z = String.from(\"z\"); var t = T { s: String.from(\"abc\"), r: &z }; t.r = &t.s; eat(t.s); io.println(\"{t.r.len()}\"); ret 0; }\n",
    "err_view_self_reference": "import std.io;\nstruct T { s: String, v: str }\nfn main() i32 { var t = T { s: String.from(\"abc\"), v: \"x\" }; t.v = t.s.as_str(); t.s = String.from(\"other\"); io.println(\"{t.v}\"); ret 0; }\n",
    "ok_ref_field_copy": "import std.io;\nstruct R { r: &i32 }\nfn main() i32 { const a: i32 = 1; const b: i32 = 2; var v = R { r: &a }; const t = R { r: &b }; v.r = t.r; io.println(\"{*v.r}\"); ret 0; }\n",
    "ok_ref_param_field": "import std.io;\nstruct P { a: i32 }\nstruct R { r: &i32 }\nfn point(out: &R!, p: &P) void { out.r = &p.a; }\nfn main() i32 { const z: i32 = 0; const p = P { a: 9 }; var v = R { r: &z }; point(&v!, &p); io.println(\"{*v.r}\"); ret 0; }\n",
    "ok_ref_relay_field": "import std.io;\nstruct R { r: &i32 }\nfn relay(out: &R!, src: &R) void { out.r = src.r; }\nfn main() i32 { const a: i32 = 1; const b: i32 = 2; var v = R { r: &a }; const t = R { r: &b }; relay(&v!, &t); io.println(\"{*v.r}\"); ret 0; }\n",
    "err_ref_self_reference_method": "struct S { a: i32, r: &i32 }\nimpl S { fn me(self: &S!) void { self.r = &self.a; } }\nfn main() i32 { const z: i32 = 0; var s = S { a: 1, r: &z }; s.me(); s.a = 5; ret *s.r; }\n",
    "err_ref_self_reference_nested_param": "struct I { a: i32, r: &i32 }\nstruct H { inner: I }\nfn set(h: &H!) void { h.inner.r = &h.inner.a; }\nfn main() i32 { const z: i32 = 0; var h = H { inner: I { a: 1, r: &z } }; set(&h!); ret *h.inner.r; }\n",
    "err_ref_self_reference_param": "struct S { a: i32, r: &i32 }\nfn set(s: &S!) void { s.r = &s.a; }\nfn main() i32 { const z: i32 = 0; var s = S { a: 1, r: &z }; set(&s!); s.a = 5; ret *s.r; }\n",
    "err_ref_self_reference_param_move": "import std.io;\nstruct T { s: String, r: &String }\nfn tie(t: &T!) void { t.r = &t.s; }\nfn eat(s: String) void {}\nfn main() i32 { const z = String.from(\"z\"); var t = T { s: String.from(\"abc\"), r: &z }; tie(&t!); eat(t.s); io.println(\"{t.r.len()}\"); ret 0; }\n",
    "err_ref_self_reference_two_step": "struct S { a: i32, r: &i32 }\nfn set(s: &S!) void { const p = &s.a; s.r = p; }\nfn main() i32 { const z: i32 = 0; var s = S { a: 1, r: &z }; set(&s!); ret *s.r; }\n",
    "err_view_self_reference_param": "struct H { name: String, v: str }\nfn set(h: &H!) void { h.v = h.name.as_str(); }\nfn main() i32 { var h = H { name: String.from(\"abc\"), v: \"x\" }; set(&h!); ret 0; }\n",
    "ok_ref_alias_param": "import std.io;\nstruct S { r: &i32, q: &i32 }\nfn alias(s: &S!) void { s.r = s.q; }\nfn main() i32 { const a: i32 = 1; const b: i32 = 2; var s = S { r: &a, q: &b }; alias(&s!); io.println(\"{*s.r}\"); ret 0; }\n",
    "ok_view_copy_param": "import std.io;\nstruct H { v: str, w: str }\nfn set(h: &H!) void { h.v = h.w; }\nfn main() i32 { var h = H { v: \"a\", w: \"b\" }; set(&h!); io.println(\"{h.v}\"); ret 0; }\n",
    "err_excl_alias_field": "struct W { r: &i32! }\nfn main() i32 { var x: i32 = 1; const w = W { r: &x! }; const a = w.r; const b = w.r; *a = 2; ret *b; }\n",
    "err_excl_closure": "struct W { r: &i32! }\nfn main() i32 { var x: i32 = 1; const w = W { r: &x! }; const f = || *w.r; ret f(); }\n",
    "err_excl_copy": "struct W { r: &i32! }\nfn main() i32 { var x: i32 = 1; const w = W { r: &x! }; const v = w; *w.r = 2; ret *v.r; }\n",
    "err_excl_cursor_bad": "import std.io;\nstruct Cursor { buf: &String!, n: i32 }\nimpl Cursor { fn put(self: &Cursor!, t: str) void { self.buf.push_str(t); } }\nfn main() i32 { var s = String.from(\"a\"); var c = Cursor { buf: &s!, n: 0 }; c.put(\"b\"); io.println(\"{s}\"); c.put(\"c\"); ret 0; }\n",
    "err_excl_drop_owner": "struct Cursor { buf: &String! }\nfn eat(s: String) void {}\nfn main() i32 { var s = String.from(\"a\"); const c = Cursor { buf: &s! }; eat(s); c.buf.push_str(\"x\"); ret 0; }\n",
    "err_excl_enum": "enum S { Has(&i32!), No }\nfn main() i32 { var x: i32 = 1; const s = S.Has(&x!); const y = x; ret match s { Has(r) => *r + y, No => 0 }; }\n",
    "err_excl_enum_param": "enum S { Has(&i32!), No }\nfn f(p: &i32!) i32 { const s = S.Has(p); *p = 4; ret match s { Has(r) => *r, No => 0 }; }\nfn main() i32 { var x: i32 = 1; ret f(&x!); }\n",
    "err_excl_field_dup": "struct W { r: &i32! }\nfn main() i32 { var x: i32 = 1; const w = W { r: &x! }; const v = W { r: w.r }; *w.r = 7; ret *v.r; }\n",
    "err_excl_field_store_dup": "struct W { r: &i32! }\nfn main() i32 { var x: i32 = 1; var y: i32 = 0; const w = W { r: &x! }; var v = W { r: &y! }; v.r = w.r; *w.r = 7; ret *v.r; }\n",
    "err_excl_loop": "struct W { r: &i32! }\nfn main() i32 { var x: i32 = 0; var y: i32 = 0; var w = W { r: &y! }; for i : 0..3 { w.r = &x!; x = x + 1; } ret *w.r; }\n",
    "err_excl_method_store": "struct W { r: &i32! }\nimpl W { fn set(self: &W!, p: &i32!) void { self.r = p; } }\nfn main() i32 { var y: i32 = 0; var w = W { r: &y! }; var x: i32 = 1; w.set(&x!); const z = x; *w.r = 3; ret z; }\n",
    "err_excl_outer_scope_freeze": "struct W { r: &i32! }\nfn main() i32 { var y: i32 = 0; var x: i32 = 1; var w = W { r: &y! }; if true { w.r = &x!; } const z = x; *w.r = 3; ret z; }\n",
    "err_excl_param_alias": "struct W { r: &i32! }\nfn f(p: &i32!) i32 { const w = W { r: p }; *p = 2; ret *w.r; }\nfn main() i32 { var x: i32 = 1; ret f(&x!); }\n",
    "err_excl_param_store": "struct W { r: &i32! }\nfn keep(out: &W!, p: &i32!) void { out.r = p; }\nfn main() i32 { var y: i32 = 0; var w = W { r: &y! }; var x: i32 = 1; keep(&w!, &x!); const z = x; *w.r = 3; ret z; }\n",
    "err_excl_read_owner": "struct W { r: &i32! }\nfn main() i32 { var x: i32 = 1; const w = W { r: &x! }; const y = x; *w.r = 5; ret y; }\n",
    "err_excl_ret_local": "struct W { r: &i32! }\nfn make() W { var x: i32 = 1; ret W { r: &x! }; }\nfn main() i32 { const w = make(); ret *w.r; }\n",
    "err_excl_scope": "struct W { r: &i32! }\nfn main() i32 { var y: i32 = 0; var w = W { r: &y! }; if true { var x: i32 = 1; w.r = &x!; } ret *w.r; }\n",
    "err_excl_self": "struct S { a: i32, r: &i32! }\nfn main() i32 { var z: i32 = 0; var s = S { a: 1, r: &z! }; s.r = &s.a!; ret *s.r; }\n",
    "err_excl_self_param": "struct S { a: i32, r: &i32! }\nfn set(s: &S!) void { s.r = &s.a!; }\nfn main() i32 { var z: i32 = 0; var s = S { a: 1, r: &z! }; set(&s!); ret *s.r; }\n",
    "err_excl_shared_owner": "struct W { r: &i32! }\nfn main() i32 { var x: i32 = 1; const w = W { r: &x! }; const p = &x; *w.r = 5; ret *p; }\n",
    "err_excl_two_holders": "struct W { r: &i32! }\nfn main() i32 { var x: i32 = 1; const w = W { r: &x! }; const v = W { r: &x! }; *w.r = 5; *v.r = 6; ret 0; }\n",
    "err_excl_wrap_call": "struct W { r: &i32! }\nfn wrap(p: &i32!) W { ret W { r: p }; }\nfn main() i32 { var x: i32 = 1; const w = wrap(&x!); const y = x; *w.r = 3; ret y; }\n",
    "ok_excl_after_use": "import std.io;\nstruct W { r: &i32! }\nfn main() i32 { var x: i32 = 1; const w = W { r: &x! }; *w.r = 5; x = x + 1; io.println(\"{x}\"); ret 0; }\n",
    "ok_excl_basic": "import std.io;\nstruct W { r: &i32! }\nfn main() i32 { var x: i32 = 1; const w = W { r: &x! }; *w.r = 5; io.println(\"{*w.r}\"); ret 0; }\n",
    "ok_excl_cursor": "import std.io;\nstruct Cursor { buf: &String!, n: i32 }\nimpl Cursor { fn put(self: &Cursor!, t: str) void { self.buf.push_str(t); self.n = self.n + 1; } }\nfn main() i32 { var s = String.from(\"a\"); var c = Cursor { buf: &s!, n: 0 }; c.put(\"b\"); c.put(\"c\"); const n = c.n; io.println(\"{s} {n}\"); ret 0; }\n",
    "ok_excl_enum_param": "import std.io;\nenum S { Has(&i32!), No }\nfn f(p: &i32!) i32 { const s = S.Has(p); ret match s { Has(r) => *r, No => 0 }; }\nfn main() i32 { var x: i32 = 4; io.println(\"{f(&x!)}\"); ret 0; }\n",
    "ok_excl_enum_write": "import std.io;\nenum S { Has(&i32!), No }\nfn put(r: &i32!) i32 { *r = 8; ret 0; }\nfn set(s: S) i32 { ret match s { Has(r) => put(r), No => 0 }; }\nfn main() i32 { var x: i32 = 4; set(S.Has(&x!)); io.println(\"{x}\"); ret 0; }\n",
    "ok_excl_loop": "import std.io;\nstruct W { r: &i32! }\nfn main() i32 { var x: i32 = 0; for i : 0..3 { const w = W { r: &x! }; *w.r = *w.r + 1; } io.println(\"{x}\"); ret 0; }\n",
    "ok_excl_method": "import std.io;\nstruct W { r: &i32! }\nimpl W { fn bump(self: &W!) void { *self.r = *self.r + 10; } }\nfn main() i32 { var x: i32 = 1; var w = W { r: &x! }; w.bump(); w.bump(); io.println(\"{x}\"); ret 0; }\n",
    "ok_excl_param": "import std.io;\nstruct W { r: &i32! }\nfn f(p: &i32!) void { const w = W { r: p }; *w.r = 9; }\nfn main() i32 { var x: i32 = 1; f(&x!); io.println(\"{x}\"); ret 0; }\n",
    "ok_excl_reborrow": "import std.io;\nstruct W { r: &i32! }\nfn bump(p: &i32!) void { *p = *p + 1; }\nfn main() i32 { var x: i32 = 1; const w = W { r: &x! }; bump(w.r); bump(w.r); io.println(\"{*w.r}\"); ret 0; }\n",
    "ok_excl_wrap_call": "import std.io;\nstruct W { r: &i32! }\nfn wrap(p: &i32!) W { ret W { r: p }; }\nfn main() i32 { var x: i32 = 1; const w = wrap(&x!); *w.r = 3; io.println(\"{x}\"); ret 0; }\n",
    "err_excl_args_field_and_holder": "struct W { r: &i32! }\nfn both(a: &i32!, w: &W) i32 { *a = 1; ret *w.r; }\nfn main() i32 { var x: i32 = 0; var w = W { r: &x! }; ret both(w.r, &w); }\n",
    "err_excl_args_twice": "struct W { r: &i32! }\nfn both(a: &i32!, b: &i32!) i32 { *a = 1; *b = 2; ret *a; }\nfn main() i32 { var x: i32 = 0; var w = W { r: &x! }; ret both(w.r, w.r); }\n",
    "err_excl_args_var_twice": "fn both(a: &i32!, b: &i32!) i32 { *a = 1; *b = 2; ret *a; }\nfn main() i32 { var x: i32 = 0; const p: &i32! = &x!; ret both(p, p); }\n",
    "err_excl_loop_carried": "struct W { r: &i32! }\nfn main() i32 { var x: i32 = 1; var z: i32 = 0; var w = W { r: &z! }; var i = 0; for i < 2 { const y = x; *w.r = y + 5; w = W { r: &x! }; i = i + 1; } ret x; }\n",
    "err_excl_method_dup": "struct W { r: &i32! }\nimpl W { fn dup(self: &W!) W { ret W { r: self.r }; } }\nfn main() i32 { var x: i32 = 1; var w = W { r: &x! }; const v = w.dup(); *v.r = 2; *w.r = 3; ret *v.r; }\n",
    "err_excl_method_give": "struct W { r: &i32! }\nfn put(dst: &W!, src: &i32!) void { dst.r = src; }\nimpl W { fn give(self: &W!, dst: &W!) void { put(dst, self.r); } }\nfn main() i32 { var x: i32 = 1; var z: i32 = 0; var w = W { r: &x! }; var v = W { r: &z! }; w.give(&v!); *v.r = 2; *w.r = 3; ret *v.r; }\n",
    "err_excl_method_steal": "struct W { r: &i32! }\nimpl W { fn steal(self: &W!, dst: &W!) void { dst.r = self.r; } }\nfn main() i32 { var x: i32 = 1; var z: i32 = 0; var w = W { r: &x! }; var v = W { r: &z! }; w.steal(&v!); *v.r = 2; *w.r = 3; ret *v.r; }\n",
    "err_nested_arr_mut": "fn main() i32 { var x: i32 = 4; var a: Array[&i32] = Array.new(); a.push(&x); x = 1; ret a.len() as i32; }\n",
    "err_nested_arr_param": "fn fill(a: &Array[&i32]!) void { const x: i32 = 4; a.push(&x); }\nfn main() i32 { var a: Array[&i32] = Array.new(); fill(&a!); ret a.len() as i32; }\n",
    "err_nested_arr_param2": "fn fill(a: &Array[&i32]!, p: &i32) void { a.push(p); }\nfn main() i32 { var a: Array[&i32] = Array.new(); var x: i32 = 4; fill(&a!, &x); x = 2; ret a.len() as i32; }\n",
    "err_nested_arr_scope": "fn main() i32 { var a: Array[&i32] = Array.new(); if true { const x: i32 = 4; a.push(&x); } ret a.len() as i32; }\n",
    "err_nested_field_opt": "struct S { r: Option[&i32] }\nfn main() i32 { var x: i32 = 4; const s = S { r: Some(&x) }; x = 2; ret match s.r { Some(r) => *r, None => 0 }; }\n",
    "err_nested_fixed": "fn main() i32 { var x: i32 = 5; const a = [&x]; x = 9; ret *a[0]; }\n",
    "err_nested_gen_fn": "struct Hold[T] { v: T }\nfn wrap[T](v: T) Hold[T] { ret Hold { v: v }; }\nfn main() i32 { var x: i32 = 5; const b = wrap(&x); x = 9; ret *b.v; }\n",
    "err_nested_gen_fn_local": "struct Hold[T] { v: T }\nfn wrap[T](v: T) Hold[T] { ret Hold { v: v }; }\nfn make() Hold[&i32] { const x: i32 = 5; ret wrap(&x); }\nfn main() i32 { const b = make(); ret *b.v; }\n",
    "err_nested_gen_mut": "struct Hold[T] { v: T }\nfn main() i32 { var x: i32 = 5; const b = Hold { v: &x }; x = 9; ret *b.v; }\n",
    "err_nested_map_closure": "fn main() i32 { var x: i32 = 4; const o: Option[&i32] = Some(&x); const f = || match o { Some(r) => *r, None => 0 }; x = 1; ret f(); }\n",
    "err_nested_opt_excl": "fn main() i32 { var x: i32 = 4; const o: Option[&i32!] = Some(&x!); const y = x; ret match o { Some(r) => *r + y, None => 0 }; }\n",
    "err_nested_opt_mut": "fn main() i32 { var x: i32 = 4; const o: Option[&i32] = Some(&x); x = 5; ret match o { Some(r) => *r, None => 0 }; }\n",
    "err_nested_opt_ret": "fn f() Option[&i32] { const x: i32 = 4; ret Some(&x); }\nfn main() i32 { ret match f() { Some(r) => *r, None => 0 }; }\n",
    "err_nested_opt_ret_param_mut": "fn pick(a: &i32, b: &i32, first: bool) Option[&i32] { if first { ret Some(a); } ret Some(b); }\nfn main() i32 { const x: i32 = 4; var y: i32 = 5; const o = pick(&x, &y, false); y = 9; ret match o { Some(r) => *r, None => 0 }; }\n",
    "err_nested_opt_scope": "fn main() i32 { const z: i32 = 0; var o: Option[&i32] = Some(&z); if true { const x: i32 = 4; o = Some(&x); } ret match o { Some(r) => *r, None => 0 }; }\n",
    "ok_nested_arr": "import std.io;\nfn main() i32 { const x: i32 = 4; const y: i32 = 6; var a: Array[&i32] = Array.new(); a.push(&x); a.push(&y); const r = a.get_ref(1); io.println(\"{a.len()}\"); ret 0; }\n",
    "ok_nested_gen": "import std.io;\nstruct Hold[T] { v: T }\nfn main() i32 { const x: i32 = 5; const b: Hold[&i32] = Hold { v: &x }; io.println(\"{*b.v}\"); ret 0; }\n",
    "ok_nested_opt": "import std.io;\nfn main() i32 { const x: i32 = 4; const o: Option[&i32] = Some(&x); io.println(\"{match o { Some(r) => *r, None => 0 }}\"); ret 0; }\n",
    "ok_nested_opt_ret_param": "import std.io;\nfn pick(a: &i32, b: &i32, first: bool) Option[&i32] { if first { ret Some(a); } ret Some(b); }\nfn main() i32 { const x: i32 = 4; const y: i32 = 5; const o = pick(&x, &y, false); io.println(\"{match o { Some(r) => *r, None => 0 }}\"); ret 0; }\n",
    "err_nested_push_get_ref_mutate": "fn main() i32 { var b: Array[i32] = Array.new(); b.push(11); var a: Array[&i32] = Array.new(); a.push(b.get_ref(0)); b[0] = 5; ret *a.get(0); }\n",
    "err_nested_push_get_ref_scope": "fn main() i32 { var a: Array[&i32] = Array.new(); if true { var b: Array[i32] = Array.new(); b.push(11); a.push(b.get_ref(0)); } ret *a.get(0); }\n",
    "err_nested_push_get_scope": "fn main() i32 { var a: Array[&i32] = Array.new(); var b: Array[&i32] = Array.new(); if true { var x: i32 = 11; b.push(&x); a.push(b.get(0)); } ret *a.get(0); }\n",
    "err_nested_push_ref_call_mutate": "fn pick(v: &i32) &i32 { ret v; }\nfn main() i32 { var x: i32 = 11; var a: Array[&i32] = Array.new(); a.push(pick(&x)); x = 5; ret *a.get(0); }\n",
    "err_nested_push_remove_scope": "fn main() i32 { var a: Array[&i32] = Array.new(); var b: Array[&i32] = Array.new(); if true { var x: i32 = 11; b.push(&x); a.push(b.remove(0)); } ret *a.get(0); }\n",
    "err_field_branch_join": "struct P { a: i32, b: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; var z: i32 = 0; const c = true; const r = if c { &p.a } else { &p.b }; p.b = 9; ret *r; }\n",
    "err_field_excl_read_same": "struct P { a: i32, b: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; const r = &p.a!; const y = p.a; *r = 3; ret y; }\n",
    "err_field_excl_two_same": "struct P { a: i32, b: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; const r = &p.a!; const s = &p.a!; *r = 3; *s = 4; ret 0; }\n",
    "err_field_excl_whole_read": "struct P { a: i32, b: i32 }\nfn use(p: &P) i32 { ret p.a; }\nfn main() i32 { var p = P { a: 1, b: 2 }; const r = &p.a!; const y = use(&p); *r = 3; ret y; }\n",
    "err_field_holder": "struct P { a: i32, b: i32 }\nstruct H { r: &i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; const h = H { r: &p.a }; p.a = 4; ret *h.r; }\n",
    "err_field_method_excl": "struct P { a: i32, b: i32 }\nimpl P { fn bump(self: &P!) void { self.a = self.a + 1; } }\nfn main() i32 { var p = P { a: 1, b: 2 }; const r = &p.b; p.bump(); ret *r; }\n",
    "err_field_move_while": "struct P { a: String, b: i32 }\nfn eat(p: P) void {}\nfn main() i32 { var p = P { a: String.from(\"x\"), b: 2 }; const r = &p.b; eat(p); ret *r; }\n",
    "err_field_nested_same": "struct I { x: i32, y: i32 }\nstruct P { a: I, b: i32 }\nfn main() i32 { var p = P { a: I { x: 1, y: 2 }, b: 3 }; const r = &p.a.x; p.a.y = 5; ret *r; }\n",
    "err_field_same_field": "struct P { a: i32, b: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; const r = &p.a; p.a = 5; ret *r; }\n",
    "err_field_whole_write": "struct P { a: i32, b: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; const r = &p.a; p = P { a: 3, b: 4 }; ret *r; }\n",
    "ok_field_disjoint_excl": "import std.io;\nstruct P { a: i32, b: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; const r = &p.a!; *r = 7; const y = p.b; *r = *r + y; io.println(\"{p.a}\"); ret 0; }\n",
    "ok_field_disjoint_write": "import std.io;\nstruct P { a: i32, b: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; const r = &p.a; p.b = 5; io.println(\"{*r} {p.b}\"); ret 0; }\n",
    "ok_field_nested_other": "import std.io;\nstruct I { x: i32, y: i32 }\nstruct P { a: I, b: i32 }\nfn main() i32 { var p = P { a: I { x: 1, y: 2 }, b: 3 }; const r = &p.a.x; p.b = 5; io.println(\"{*r} {p.b}\"); ret 0; }\n",
    "ok_field_two_excl_fields": "import std.io;\nstruct P { a: i32, b: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; const r = &p.a!; const s = &p.b!; *r = 3; *s = 4; io.println(\"{p.a} {p.b}\"); ret 0; }\n",
    "err_field_reborrow_borrowed_field": "import std.io;\nstruct P { a: i32, b: i32 }\nstruct S { a: String, b: String }\nstruct In { x: i32, y: i32 }\nstruct N { a: In, b: In }\nstruct A { items: Array[i32], n: i32 }\nimpl P { fn setb(self: &P!) void { self.a = 99; } fn geta(self: &P) &i32 { ret &self.a; } fn take(self: P) i32 { ret self.a; } }\nfn wr(x: &P!) void { x.a = 42; }\nfn byv(x: P) void {}\nfn ia(x: &i32!) void { *x = 77; }\nfn id(x: &i32) &i32 { ret x; }\nstruct H { r: &i32 }\nstruct O { o: Option[i32], n: i32 }\nfn pick(x: &i32, y: &i32) &i32 { ret y; }\nfn main() i32 { var p = P { a: 1, b: 2 }; const q = &p!; const r = &q.a; wr(q); ret *r; }\n",
    "err_field_reborrow_borrowed_ref": "import std.io;\nstruct P { a: i32, b: i32 }\nstruct S { a: String, b: String }\nstruct In { x: i32, y: i32 }\nstruct N { a: In, b: In }\nstruct A { items: Array[i32], n: i32 }\nimpl P { fn setb(self: &P!) void { self.a = 99; } fn geta(self: &P) &i32 { ret &self.a; } fn take(self: P) i32 { ret self.a; } }\nfn wr(x: &P!) void { x.a = 42; }\nfn byv(x: P) void {}\nfn ia(x: &i32!) void { *x = 77; }\nfn main() i32 { var p = P { a: 1, b: 2 }; const q = &p!; const r = &q; wr(q); ret r.a; }\n",
    "ok_field_excl_write_with_shared_other": "import std.io;\nstruct P { a: i32, b: i32 }\nstruct S { a: String, b: String }\nstruct In { x: i32, y: i32 }\nstruct N { a: In, b: In }\nstruct A { items: Array[i32], n: i32 }\nimpl P { fn setb(self: &P!) void { self.a = 99; } fn geta(self: &P) &i32 { ret &self.a; } fn take(self: P) i32 { ret self.a; } }\nfn wr(x: &P!) void { x.a = 42; }\nfn byv(x: P) void {}\nfn ia(x: &i32!) void { *x = 77; }\n\nfn main() i32 { var p = P { a: 1, b: 2 }; const r = &p.a!; const b = &p.b; *r = 3; ret *b - 2; }\n",
    "ok_field_holder_other": "import std.io;\nstruct P { a: i32, b: i32 }\nstruct H { r: &i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; const h = H { r: &p.a }; p.b = 4; io.println(\"{*h.r} {p.b}\"); ret 0; }\n",
    "ok_field_holder_excl_other": "import std.io;\nstruct P { a: i32, b: i32 }\nstruct H { r: &i32! }\nfn main() i32 { var p = P { a: 1, b: 2 }; const h = H { r: &p.a! }; const y = p.b; *h.r = y + 5; io.println(\"{p.b}\"); ret 0; }\n",
    "err_field_holder_excl_same": "struct P { a: i32, b: i32 }\nstruct H { r: &i32! }\nfn main() i32 { var p = P { a: 1, b: 2 }; const h = H { r: &p.a! }; const y = p.a; *h.r = y + 5; ret 0; }\n",
    "err_field_holder_excl_whole": "struct P { a: i32, b: i32 }\nstruct H { r: &i32! }\nfn use(p: &P) i32 { ret p.b; }\nfn main() i32 { var p = P { a: 1, b: 2 }; const h = H { r: &p.a! }; const y = use(&p); *h.r = y; ret 0; }\n",
    "err_field_arr_field": "struct P { a: i32, b: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; var v: Array[&i32] = Array.new(); v.push(&p.a); p.a = 9; ret *v[0]; }\n",
    "ok_field_arr_field": "import std.io;\nstruct P { a: i32, b: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; var v: Array[&i32] = Array.new(); v.push(&p.a); p.b = 9; io.println(\"{v.len()} {p.b}\"); ret 0; }\n",
    "err_field_holder_scope_field": "struct P { a: i32, b: i32 }\nstruct H { r: &i32 }\nfn main() i32 { const z: i32 = 0; var h = H { r: &z }; if true { var p = P { a: 1, b: 2 }; h.r = &p.a; } ret *h.r; }\n",
    "err_field_loop_widen": "import std.io;\nstruct P { a: i32, b: i32 }\nstruct S { a: String, b: String }\nstruct In { x: i32, y: i32 }\nstruct N { a: In, b: In }\nstruct A { items: Array[i32], n: i32 }\nimpl P { fn setb(self: &P!) void { self.a = 99; } fn geta(self: &P) &i32 { ret &self.a; } fn take(self: P) i32 { ret self.a; } }\nfn wr(x: &P!) void { x.a = 42; }\nfn byv(x: P) void {}\nfn ia(x: &i32!) void { *x = 77; }\nstruct H { r: &i32 }\nstruct HM { r: &i32! }\nstruct H2 { r: &i32, s: &i32 }\nenum E { Has(&i32), No }\nfn wrap(x: &i32) H { ret H { r: x }; }\nfn keep(h: &H!, x: &i32) void { h.r = x; }\nstruct T { a: i32, b: i32, c: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; var h = H { r: &p.b }; var i = 0; var seen = 0; for (i < 2) { seen = *h.r; p.a = 50; h.r = &p.a; i += 1; } ret seen; }\n",
    "err_field_loop_widen_call": "import std.io;\nstruct P { a: i32, b: i32 }\nstruct S { a: String, b: String }\nstruct In { x: i32, y: i32 }\nstruct N { a: In, b: In }\nstruct A { items: Array[i32], n: i32 }\nimpl P { fn setb(self: &P!) void { self.a = 99; } fn geta(self: &P) &i32 { ret &self.a; } fn take(self: P) i32 { ret self.a; } }\nfn wr(x: &P!) void { x.a = 42; }\nfn byv(x: P) void {}\nfn ia(x: &i32!) void { *x = 77; }\nstruct H { r: &i32 }\nstruct HM { r: &i32! }\nstruct H2 { r: &i32, s: &i32 }\nenum E { Has(&i32), No }\nfn wrap(x: &i32) H { ret H { r: x }; }\nfn keep(h: &H!, x: &i32) void { h.r = x; }\nstruct T { a: i32, b: i32, c: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; var h = H { r: &p.b }; var i = 0; var seen = 0; for (i < 2) { seen = *h.r; p.a = 50; keep(&h!, &p.a); i += 1; } ret seen; }\n",
    "err_field_loop_widen_literal": "import std.io;\nstruct P { a: i32, b: i32 }\nstruct S { a: String, b: String }\nstruct In { x: i32, y: i32 }\nstruct N { a: In, b: In }\nstruct A { items: Array[i32], n: i32 }\nimpl P { fn setb(self: &P!) void { self.a = 99; } fn geta(self: &P) &i32 { ret &self.a; } fn take(self: P) i32 { ret self.a; } }\nfn wr(x: &P!) void { x.a = 42; }\nfn byv(x: P) void {}\nfn ia(x: &i32!) void { *x = 77; }\nstruct H { r: &i32 }\nstruct HM { r: &i32! }\nstruct H2 { r: &i32, s: &i32 }\nenum E { Has(&i32), No }\nfn wrap(x: &i32) H { ret H { r: x }; }\nfn keep(h: &H!, x: &i32) void { h.r = x; }\nstruct T { a: i32, b: i32, c: i32 }\nfn main() i32 { var p = P { a: 1, b: 2 }; var h = H { r: &p.b }; var i = 0; var seen = 0; for (i < 2) { seen = *h.r; p.a = 50; h = H { r: &p.a }; i += 1; } ret seen; }\n",
    "err_field_view_assign": "import std.io;\nstruct P { name: String, n: i32 }\nfn main() i32 { var p = P { name: String.from(\"ada\"), n: 1 }; const v = p.name.as_str(); p.name = String.from(\"b\"); io.println(\"{v}\"); ret 0; }\n",
    "err_field_view_holder_same": "import std.io;\nstruct P { name: String, n: i32 }\nstruct H { s: str }\nfn main() i32 { var p = P { name: String.from(\"ada\"), n: 1 }; const h = H { s: p.name.as_str() }; p.name.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzz\"); io.println(\"{h.s}\"); ret 0; }\n",
    "err_field_view_method": "import std.io;\nstruct P { name: String, n: i32 }\nimpl P { fn reset(self: &P!) void { self.name = String.from(\"x\"); } }\nfn main() i32 { var p = P { name: String.from(\"ada\"), n: 1 }; const v = p.name.as_str(); p.reset(); io.println(\"{v}\"); ret 0; }\n",
    "err_field_view_move": "import std.io;\nstruct P { name: String, n: i32 }\nfn eat(p: P) void {}\nfn main() i32 { var p = P { name: String.from(\"ada\"), n: 1 }; const v = p.name.as_str(); eat(p); io.println(\"{v}\"); ret 0; }\n",
    "err_field_view_same": "import std.io;\nstruct P { name: String, n: i32 }\nfn main() i32 { var p = P { name: String.from(\"ada\"), n: 1 }; const v = p.name.as_str(); p.name.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); io.println(\"{v}\"); ret 0; }\n",
    "err_field_view_slice": "import std.io;\nstruct P { name: String, n: i32 }\nfn main() i32 { var p = P { name: String.from(\"ada lovelace\"), n: 1 }; const v = p.name[0:3]; p.name.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); io.println(\"{v}\"); ret 0; }\n",
    "err_field_view_whole": "import std.io;\nstruct P { name: String, n: i32 }\nfn main() i32 { var p = P { name: String.from(\"ada\"), n: 1 }; const v = p.name.as_str(); p = P { name: String.from(\"b\"), n: 0 }; io.println(\"{v}\"); ret 0; }\n",
    "ok_field_view_holder_other": "import std.io;\nstruct P { name: String, n: i32 }\nstruct H { s: str }\nfn main() i32 { var p = P { name: String.from(\"ada\"), n: 1 }; const h = H { s: p.name.as_str() }; p.n = 5; io.println(\"{h.s} {p.n}\"); ret 0; }\n",
    "ok_field_view_other": "import std.io;\nstruct P { name: String, n: i32 }\nfn main() i32 { var p = P { name: String.from(\"ada\"), n: 1 }; const v = p.name.as_str(); p.n = 2; io.println(\"{v} {p.n}\"); ret 0; }\n",
    "err_excl_holder_variable_store": "import std.io;\nstruct R { r: &i32 }\nstruct W { r: &R! }\nfn make(p: &i32) R { ret R { r: p }; }\nfn get(w: &R) i32 { ret *w.r; }\nfn wrap(r: &R!) W { ret W { r: r }; }\nfn keep(w: W, p: &i32) void { w.r.r = p; }\nfn main() i32 { const z: i32 = 0; var rr = make(&z); var x: i32 = 7; const w = wrap(&rr!); keep(w, &x); x = 3; io.println(\"{get(&rr)}\"); ret 0; }\n",
    "err_fields_two_excl_read_a": "struct T { a: i32, b: i32, c: i32 }\nfn main() i32 { var t = T { a: 1, b: 2, c: 3 }; const x = &t.a!; const y = &t.b!; const z = t.a; *x = 5; *y = z; ret 0; }\n",
    "err_fields_two_fields_write_a": "struct T { a: i32, b: i32, c: i32 }\nfn main() i32 { var t = T { a: 1, b: 2, c: 3 }; const x = &t.a; const y = &t.b; t.a = 9; ret *x + *y; }\n",
    "err_fields_two_fields_write_b": "struct T { a: i32, b: i32, c: i32 }\nfn main() i32 { var t = T { a: 1, b: 2, c: 3 }; const x = &t.a; const y = &t.b; t.b = 9; ret *x + *y; }\n",
    "ok_fields_two_excl_then_read_c": "import std.io;\nstruct T { a: i32, b: i32, c: i32 }\nfn main() i32 { var t = T { a: 1, b: 2, c: 3 }; const x = &t.a!; const y = &t.b!; *x = 5; *y = 6; const z = t.c; *x = *x + z; io.println(\"{t.a} {t.b}\"); ret 0; }\n",
    "ok_fields_two_fields_third": "import std.io;\nstruct T { a: i32, b: i32, c: i32 }\nfn main() i32 { var t = T { a: 1, b: 2, c: 3 }; const x = &t.a; const y = &t.b; t.c = 9; io.println(\"{*x} {*y} {t.c}\"); ret 0; }\n",
    "ok_fields_views_two_fields": "import std.io;\nstruct P { first: String, last: String, n: i32 }\nfn main() i32 { var p = P { first: String.from(\"a\"), last: String.from(\"b\"), n: 0 }; const f = p.first.as_str(); const l = p.last.as_str(); p.n = 3; io.println(\"{f}{l}{p.n}\"); ret 0; }\n",
    "err_holder_overwrite_branch": "struct H { r: &i32 }\nfn main() i32 { var a: i32 = 1; const b: i32 = 2; var c: i32 = 4; var h = H { r: &a }; if true { h.r = &c; } h.r = &b; c = 5; a = 3; ret *h.r; }\n",
    "err_holder_overwrite_copy_out": "struct H { r: &i32 }\nfn main() i32 { var a: i32 = 1; const b: i32 = 2; var h = H { r: &a }; const p = h.r; h.r = &b; a = 3; ret *p; }\n",
    "err_holder_overwrite_moved_holder": "struct H { r: &i32 }\nfn main() i32 { var a: i32 = 1; const b: i32 = 2; var h = H { r: &a }; const g = h; var k = H { r: &b }; k.r = &b; a = 3; ret *g.r; }\n",
    "err_holder_overwrite_new_owner": "struct H { r: &i32 }\nfn main() i32 { const a: i32 = 1; var b: i32 = 2; var h = H { r: &a }; h.r = &b; b = 3; ret *h.r; }\n",
    "err_holder_overwrite_other_field": "struct H { r: &i32, s: &i32 }\nfn main() i32 { var a: i32 = 1; const b: i32 = 2; var h = H { r: &a, s: &a }; h.r = &b; a = 3; ret *h.s; }\n",
    "ok_holder_overwrite_releases": "import std.io;\nstruct H { r: &i32 }\nfn main() i32 { var a: i32 = 1; const b: i32 = 2; var h = H { r: &a }; h.r = &b; a = 3; io.println(\"{*h.r} {a}\"); ret 0; }\n",
    "ok_holder_overwrite_views": "import std.io;\nstruct H { v: str }\nfn main() i32 { var a = String.from(\"a\"); const b = String.from(\"b\"); var h = H { v: a.as_str() }; h.v = b.as_str(); a.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzzzzzz\"); io.println(\"{h.v}\"); ret 0; }\n",
    "err_return_bind_field_mutate": "struct R { r: &i32 }\nfn main() i32 { var x: i32 = 4; const h = R { r: &x }; const p: &i32 = h.r; x = 5; ret *p; }\n",
    "err_return_enum_payload_local": "enum E { Has(&i32), No }\nfn bad(d: &i32) &i32 { const x: i32 = 4; const e = E.Has(&x); ret match e { Has(r) => r, No => d }; }\nfn main() i32 { const z: i32 = 0; ret *bad(&z); }\n",
    "err_return_enum_payload_local_mutate": "enum E { Has(&i32), No }\nfn main() i32 { var x: i32 = 4; const z: i32 = 0; const e = E.Has(&x); const p = match e { Has(r) => r, No => &z }; x = 6; ret *p; }\n",
    "err_return_enum_payload_mutate": "enum E { Has(&i32), No }\nfn get(e: &E, d: &i32) &i32 { ret match e { Has(r) => r, No => d }; }\nfn main() i32 { var x: i32 = 4; const z: i32 = 0; const e = E.Has(&x); const p = get(&e, &z); x = 5; ret *p; }\n",
    "err_return_ret_byvalue_field": "struct R { r: &i32 }\nfn take(w: R) &i32 { ret w.r; }\nfn main() i32 { var x: i32 = 4; const p = take(R { r: &x }); x = 5; ret *p; }\n",
    "err_return_ret_local_holder_field": "struct R { r: &i32 }\nfn bad() &i32 { const x: i32 = 4; const h = R { r: &x }; ret h.r; }\nfn main() i32 { ret *bad(); }\n",
    "err_return_ret_param_field_mutate": "struct R { r: &i32 }\nfn get(w: &R) &i32 { ret w.r; }\nfn main() i32 { var x: i32 = 4; const h = R { r: &x }; const p = get(&h); x = 5; ret *p; }\n",
    "err_return_ret_self_r_mutate": "struct R { r: &i32 }\nimpl R { fn get(self: &R) &i32 { ret self.r; } }\nfn main() i32 { var x: i32 = 4; const h = R { r: &x }; const p = h.get(); x = 5; ret *p; }\n",
    "err_return_ret_view_field_mutate": "import std.io;\nstruct H { v: str }\nimpl H { fn view(self: &H) str { ret self.v; } }\nfn main() i32 { var o = String.from(\"abc\"); const h = H { v: o.as_str() }; const v = h.view(); o.push_str(\"zzzzzzzzzzzzzzzzzzzzzzzzz\"); io.println(\"{v}\"); ret 0; }\n",
    "ok_return_bind_field": "import std.io;\nstruct R { r: &i32 }\nfn main() i32 { const x: i32 = 4; const h = R { r: &x }; const p: &i32 = h.r; io.println(\"{*p}\"); ret 0; }\n",
    "ok_return_enum_payload_local_use": "import std.io;\nenum E { Has(&i32), No }\nfn main() i32 { const x: i32 = 4; const z: i32 = 0; const e = E.Has(&x); const p = match e { Has(r) => r, No => &z }; io.println(\"{*p}\"); ret 0; }\n",
    "ok_return_enum_payload_ret": "import std.io;\nenum E { Has(&i32), No }\nfn get(e: &E, d: &i32) &i32 { ret match e { Has(r) => r, No => d }; }\nfn main() i32 { const x: i32 = 4; const z: i32 = 0; const e = E.Has(&x); io.println(\"{*get(&e, &z)}\"); ret 0; }\n",
    "ok_return_ret_param_field": "import std.io;\nstruct R { r: &i32 }\nfn get(w: &R) &i32 { ret w.r; }\nfn main() i32 { const x: i32 = 4; const h = R { r: &x }; io.println(\"{*get(&h)}\"); ret 0; }\n",
    "ok_return_ret_self_r": "import std.io;\nstruct R { r: &i32 }\nimpl R { fn get(self: &R) &i32 { ret self.r; } }\nfn main() i32 { const x: i32 = 4; const h = R { r: &x }; const p = h.get(); io.println(\"{*p}\"); ret 0; }\n",
    "ok_ref_shared_ref": "import std.io;\nstruct R { r: &i32 }\nfn main() i32 { const x: i32 = 5; const v = R { r: &x }; io.println(\"{*v.r}\"); ret 0; }\n"
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    failures = []
    with tempfile.TemporaryDirectory(prefix="quazi-aggregate-views-") as directory:
        for name, source in CASES.items():
            app = Path(directory) / name
            (app / "src").mkdir(parents=True)
            (app / "quazi.toml").write_text(f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n')
            (app / "src/main.qz").write_text(source)
            result = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=app,
                                    capture_output=True, text=True, timeout=600)
            text = result.stdout + result.stderr
            rejected = "error[" in text
            if name.startswith("err_") and not ("error[S10]" in text):
                failures.append(f"{name}: expected S10, got {text[-400:]}")
            if name.startswith("ok_") and (rejected or result.returncode != 0):
                failures.append(f"{name}: expected success, got {text[-400:]}")
    assert not failures, "\n".join(failures)
    accepted = sum(name.startswith("ok_") for name in CASES)
    print(f"PASS aggregate views: {accepted} programs accepted, {len(CASES) - accepted} rejected with S10")


if __name__ == "__main__":
    main()
