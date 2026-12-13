#!/usr/bin/env python3
"""Check D-044 (plan C16): a closure that assigns or exclusively borrows a
captured `var` takes `&v!` where it is created; the change is visible to the
enclosing function after the closure's last use. While the closure is live
the variable is exclusively borrowed, and such a closure cannot outlive the
variable or reach another thread. `const`s and parameters stay immutable.
Programs link libc and also run under valgrind (libc allocator) when
valgrind is available."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

PRELUDE = ("import std.io.println;\nimport std.thread;\n"
           "struct W { v: i32 }\n@derive(Copy)\nstruct P { a: i64, b: i64 }\n"
           "impl W { fn bump(self: &W!) void { self.v = self.v + 1; } }\n"
           "fn add_ten(w: &W!) void { w.v = w.v + 10; }\n"
           "fn twice(f: fn() void) void { f(); f(); }\n"
           "fn pass(f: fn() void) fn() void { ret f; }\n")

VALID = {
    "counter": ('var n: i32 = 0; if true { const inc: fn() void = || n += 1; inc(); inc(); } println("{n}");', "2\n"),
    "assign_and_read": ('var n: i32 = 1; twice(|| n = n * 3); println("{n}");', "9\n"),
    "increment": ('var n: i32 = 0; twice(|| ++n); println("{n}");', "2\n"),
    "loop_variable_read": ('var n: i32 = 0; for i: 0..4 { twice(|| n += i); } println("{n}");', "12\n"),
    "field": ('var w = W { v: 0 }; twice(|| w.v += 2); println("{w.v}");', "4\n"),
    "exclusive_argument": ('var w = W { v: 0 }; twice(|| add_ten(&w!)); println("{w.v}");', "20\n"),
    "exclusive_receiver": ('var w = W { v: 0 }; twice(|| (&w!).bump()); println("{w.v}");', "2\n"),
    "fixed_array_element": ('var a: [i32; 2] = [1, 2]; twice(|| a[1] += 3); println("{a[1]}");', "8\n"),
    "owned_assignment": ('var s = String.from("a"); twice(|| s = String.from("bc")); println("{s}");', "bc\n"),
    "owned_push": ('var v: Array[String] = Array.empty(); twice(|| (&v!).push(String.from("q"))); '
                   'println("{v.len()}");', "2\n"),
    "nested_closure": ('var n: i32 = 0; twice(|| twice(|| n += 1)); println("{n}");', "4\n"),
    "returned_through_call": ('var n: i32 = 1; const g = pass(|| n += 4); g(); g(); println("{n}");', "9\n"),
    "read_only_copies": ('var n: i32 = 0; const r: fn() i32 = || n; n = 4; println("{r() + n}");', "4\n"),
    # Review 2026-12-14: a read-only capture of a `Copy` struct shared the
    # outer storage shell; the closure freed it when it died first.
    "copy_struct_capture": ('var p = P { a: 1, b: 2 }; if true { const f: fn() i64 = || p.a; f(); } '
                            'const g: fn() i64 = || p.a; p.a = 10; println("{g()} {p.a} {p.b}");', "1 10 2\n"),
    "shadowing_parameter": ('var n: i32 = 0; const f: fn(i32) void = |n| println("{n}"); f(3); n = 1; println("{n}");',
                            "3\n1\n"),
}

ESCAPES = ("fn twice(f: fn() void) void { f(); f(); }\n"
           "fn make() fn() void { var n: i32 = 0; ret || n += 1; }\nfn main() i32 { ret 0; }\n")
CONST_CAPTURE = "fn main() i32 { const n: i32 = 0; const f: fn() void = || n += 1; ret 0; }\n"
PARAMETER_CAPTURE = "fn f(n: i32) void { const g: fn() void = || n += 1; }\nfn main() i32 { ret 0; }\n"
BARE_RECEIVER = ("struct W { v: i32 }\nimpl W { fn bump(self: &W!) void { self.v = self.v + 1; } }\n"
                 "fn main() i32 { var w = W { v: 0 }; const f: fn() void = || w.bump(); ret 0; }\n")

# Review 2026-12-14: inside a match arm `n` is the arm's binding, not the
# outer `var`.
ARM_BINDING = ("enum E { A(i32), B }\nfn main() i32 { var n: i32 = 0; const e = E.A(5); "
               "match e { E.A(n): (|| n += 1)(), _: 0, }; ret n; }\n")

REJECTED = {
    "arm_binding_shadows_var": (ARM_BINDING, "S07", "cannot assign to const 'n'"),
    "hidden_name_not_shown": ('var n: i32 = 0; const f: fn() void = || n += 1; println("{n}"); f();',
                              "S10", "cannot use `n` while"),
    "read_while_live": ('var n: i32 = 0; const inc: fn() void = || n += 1; println("{n}"); inc();',
                        "S10", "while it is exclusively borrowed"),
    "write_while_live": ('var n: i32 = 0; const inc: fn() void = || n += 1; n = 3; inc();',
                         "S10", "exclusively borrowed"),
    "two_live_closures": ('var n: i32 = 0; const a: fn() void = || n += 1; const b: fn() void = || n += 2; a(); b();',
                          "S10", "already borrowed"),
    "outlives_variable": (ESCAPES, "S10", "does not outlive this function"),
    "crosses_thread": ('var n: i32 = 0; const h = thread.spawn(|| n += 1);', "S10", "cannot cross a thread boundary"),
    "uninitialized": ("var n: i32; const f: fn() void = || n = 1; f();", "S02", "before initialization"),
    "const_capture": (CONST_CAPTURE, "S07", "only a `var` can be mutated by a closure"),
    "parameter_capture": (PARAMETER_CAPTURE, "S07", "only a `var` can be mutated by a closure"),
    "bare_exclusive_receiver": (BARE_RECEIVER, "S07", "write `(&w!).method(...)`"),
}


def build(qz, root, name, body):
    # Linking libc gives programs libc's allocator, which valgrind tracks.
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n\n[build]\nentry="src/main.qz"\n'
                                     '\n[target.x86_64-linux.link]\nlibc = true\n')
    whole = body.startswith(("fn ", "struct ", "enum "))
    source = body if whole else f"{PRELUDE}fn main() i32 {{ {body} ret 0; }}\n"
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
    with tempfile.TemporaryDirectory(prefix="quazi-mutable-captures-") as directory:
        root = Path(directory)
        for name, (body, expected) in VALID.items():
            built, binary = build(qz, root, name, body)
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
        for name, (body, code, message) in REJECTED.items():
            built, _ = build(qz, root, f"rejected_{name}", body)
            text = built.stdout + built.stderr
            if built.returncode == 0 or f"error[{code}]" not in text or message not in text:
                failures.append(f"rejected {name}: expected {code} {message!r}, got {text[-300:]!r}")
    assert not failures, "\n".join(failures)
    print(f"PASS mutable captures: {len(VALID)} closures change captured vars "
          f"(valgrind: {'yes' if valgrind else 'no'}), {len(REJECTED)} rejected")


if __name__ == "__main__":
    main()
