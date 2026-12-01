#!/usr/bin/env python3
"""Check D-036: what crosses a thread boundary. `Transfer` is inferred from a
type's contents (never implemented by hand): owned values whose contents are
transferable move into `thread.spawn`, out through `join()` and through
`Channel[T]`; references, `str` views, trait objects, user types holding raw
pointers and `@thread_local` types (and anything holding them) are rejected
with S10, as are `qo` arguments of such types and any closure capturing them
(a closure value may reach another thread however it is passed on).
`ok_*` programs run; `err_*` programs are rejected."""

import argparse
import subprocess
import tempfile
from pathlib import Path

CASES = {
    "err_closure_forwarded": "import std.thread;\nfn run(f: fn() i32) i32 { ret thread.spawn(f).unwrap().join().unwrap(); }\n@thread_local\nstruct H { id: i32 }\nfn main() i32 { const h = H { id: 2 }; ret run(|| h.id); }\n",
    "err_closure_reassigned": "import std.thread;\n@thread_local\nstruct H { id: i32 }\nfn five() i32 { ret 5; }\nfn main() i32 { const h = H { id: 2 }; var f: fn() i32 = five; f = || h.id; const t = thread.spawn(f).unwrap(); ret t.join().unwrap(); }\n",
    "err_closure_returned": "import std.thread;\n@thread_local\nstruct H { id: i32 }\nfn mk() fn() i32 { const h = H { id: 2 }; ret || h.id; }\nfn main() i32 { const t = thread.spawn(mk()).unwrap(); ret t.join().unwrap(); }\n",
    "err_closure_through_function": "import std.thread;\n@thread_local\nstruct H { id: i32 }\nfn id(f: fn() i32) fn() i32 { ret f; }\nfn main() i32 { const h = H { id: 2 }; const g = id(|| h.id); const t = thread.spawn(g).unwrap(); ret t.join().unwrap(); }\n",
    "err_capture_thread_local": "import std.thread;\n@thread_local\nstruct Handle { id: i32 }\nfn main() i32 { const h = Handle { id: 2 }; const t = thread.spawn(|| h.id).unwrap(); ret t.join().unwrap(); }\n",
    "err_capture_var": "import std.thread;\n@thread_local\nstruct Handle { id: i32 }\nfn main() i32 { const h = Handle { id: 2 }; const f = || h.id; const t = thread.spawn(f).unwrap(); ret t.join().unwrap(); }\n",
    "err_channel_ref": "fn main() i32 { const x: i32 = 1; const ch: Channel[&i32] = Channel.new(2); ch.send(&x); ret 0; }\n",
    "err_channel_str": "fn main() i32 { const ch: Channel[str] = Channel.new(2); ch.send(\"a\"); ret 0; }\n",
    "err_dyn": "trait Show { fn show(self: &Self) i32; }\nfn main() i32 { const ch: Channel[dyn Show] = Channel.new(1); ret 0; }\n",
    "err_impl_transfer": "struct S { n: i32 }\nimpl Transfer for S {}\nfn main() i32 { ret 0; }\n",
    "err_qo_dyn": "trait Show { fn show(self: &Self) i32; }\nstruct A { n: i32 }\nimpl Show for A { fn show(self: &A) i32 { ret self.n; } }\nfn use(d: dyn Show) i32 { ret d.show(); }\nfn main() i32 { const d: dyn Show = A { n: 1 }; const q = qo use(d); ret q.join().unwrap(); }\n",
    "err_qo_raw_struct": "struct Raw { p: *u8 }\nfn use(r: Raw) i32 { ret 0; }\nfn main() i32 { const r = Raw { p: 0 }; const q = qo use(r); ret q.join().unwrap(); }\n",
    "err_raw_ptr": "import std.thread;\nstruct Raw { p: *u8 }\nfn main() i32 { const ch: Channel[Raw] = Channel.new(1); ret 0; }\n",
    "err_spawn_str": "import std.thread;\nfn name() str { ret \"x\"; }\nfn main() i32 { const h = thread.spawn(name).unwrap(); ret 0; }\n",
    "err_thread_local": "import std.thread;\n@thread_local\nstruct Handle { id: i32 }\nfn make() Handle { ret Handle { id: 1 }; }\nfn main() i32 { const h = thread.spawn(make).unwrap(); ret 0; }\n",
    "err_thread_local_nested": "import std.thread;\n@thread_local\nstruct Handle { id: i32 }\nstruct Outer { h: Handle, n: i32 }\nfn main() i32 { const ch: Channel[Outer] = Channel.new(1); ret 0; }\n",
    "ok_channel_string": "import std.io;\nimport std.thread;\nfn produce(out: &Channel[String]) i32 { out.send(String.from(\"x\")); ret 1; }\nfn main() i32 { const ch: Channel[String] = Channel.new(4); const a = ch.clone(); const t = thread.spawn(|| produce(&a)).unwrap(); const n = t.join().unwrap(); const got = ch.receive(); io.println(\"{n} {got.is_some()}\"); ret 0; }\n",
    "ok_generic_bound": "import std.io;\nimport std.thread;\nfn run[T: Transfer](f: fn() T) T { ret thread.spawn(f).unwrap().join().unwrap(); }\nfn seven() i32 { ret 7; }\nfn main() i32 { io.println(\"{run(seven)}\"); ret 0; }\n",
    "ok_spawn_string": "import std.io;\nimport std.thread;\nfn make() String { ret String.from(\"hi\"); }\nfn main() i32 { const h = thread.spawn(make).unwrap(); const s = h.join().unwrap(); io.println(\"{s}\"); ret 0; }\n",
    "ok_spawn_struct": "import std.io;\nimport std.thread;\nstruct Pair { name: String, items: Array[i32] }\nfn make() Pair { var a: Array[i32] = Array.new(); a.push(3); ret Pair { name: String.from(\"p\"), items: a }; }\nfn main() i32 { const p = thread.spawn(make).unwrap().join().unwrap(); io.println(\"{p.name} {p.items.len()}\"); ret 0; }\n",
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    failures = []
    with tempfile.TemporaryDirectory(prefix="quazi-thread-transfer-") as directory:
        for name, source in CASES.items():
            path = Path(directory) / f"{name}.qz"
            path.write_text(source)
            result = subprocess.run([qz, "run", "--silent", "--no-incremental", str(path)], cwd=directory,
                                    capture_output=True, text=True, timeout=600)
            text = result.stdout + result.stderr
            if name.startswith("err_") and "error[" not in text:
                failures.append(f"{name}: expected an error, got {text[-300:]}")
            if name.startswith("ok_") and ("error[" in text or result.returncode != 0):
                failures.append(f"{name}: expected success, got {text[-300:]}")
    assert not failures, "\n".join(failures)
    accepted = sum(name.startswith("ok_") for name in CASES)
    print(f"PASS thread transfer: {accepted} programs move values across threads, "
          f"{len(CASES) - accepted} non-transferable uses rejected")


if __name__ == "__main__":
    main()
