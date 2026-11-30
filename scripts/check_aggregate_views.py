#!/usr/bin/env python3
"""Check D-037 stage 1: `str` views (and aggregates holding them) inside
structs, enums, generic structs and arrays, with regions inferred from the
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
    "err_droparr": "import std.io;\nstruct D { first: str }\nimpl D { fn free(self: D) void { io.println(\"drop {self.first}\"); } }\nfn main() i32 { var all: Array[D] = Array.new(); const owner = String.from(\"abcabcabcabcabcabcabcabc\"); all.push(D { first: owner.as_str() }); ret 0; }\n"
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
