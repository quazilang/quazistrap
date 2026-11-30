#!/usr/bin/env python3
"""Check D-037 stages 1 and 2a: `str` views and shared references (`&T`)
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
    "err_ref_exclusive_field": "struct W { r: &i32! }\nfn main() i32 { ret 0; }\n",
    "err_ref_free_hook_ref_ref": "import std.io;\nstruct D { r: &i32 }\nimpl D { fn free(self: D) void { io.println(\"{*self.r}\"); } }\nfn main() i32 { var x: i32 = 1; const d = D { r: &x }; ret 0; }\n",
    "err_ref_moved_holder": "struct R { r: &i32 }\nfn main() i32 { var x: i32 = 7; const v = R { r: &x }; const m = v; x = 1; ret *m.r; }\n",
    "err_ref_nested_ref_field": "struct W { r: Option[&i32] }\nfn main() i32 { ret 0; }\n",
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
