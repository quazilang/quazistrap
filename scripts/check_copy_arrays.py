#!/usr/bin/env python3
"""Check D-045 stage 1 (plan C17): a fixed array of plain `Copy` words
(numbers, `bool`, `str`, shared references, raw pointers, nested such
arrays) is `Copy`: assignment, arguments, captures and `Copy` generics
duplicate it, and the copies are independent. Arrays of owning elements
stay move types. Programs link libc and also run under valgrind (libc
allocator) when valgrind is available."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

PRELUDE = ("import std.io.println;\n"
           "@derive(Copy)\nstruct G { a: [i32; 2], k: i64 }\n"
           "fn dup[T: Copy](x: T) T { ret x; }\n"
           "fn total(a: [i32; 3]) i32 { ret a[0] + a[1] + a[2]; }\n"
           "fn make() [i64; 3] { const a: [i64; 3] = [7, 8, 9]; const b = a; ret b; }\n")

VALID = {
    "assign_copies": ('var a: [i32; 3] = [1, 2, 3]; var b = a; b[0] = 9; println("{a[0]} {b[0]}");', "1 9\n"),
    "argument_copies": ('const a: [i32; 3] = [1, 2, 3]; const s = total(a); println("{s} {a[2]}");', "6 3\n"),
    "nested_row_copies": ('var g: [[i32; 2]; 2] = [[1, 2], [3, 4]]; var r = g[1]; r[0] = 30; const c = g; '
                          'println("{g[1][0]} {r[0]} {c[1][1]}");', "3 30 4\n"),
    "copy_generic": ('const a: [i32; 2] = [4, 5]; const b = dup(a); println("{b[1]} {a[0]}");', "5 4\n"),
    "capture_copies": ('var a: [i32; 2] = [4, 5]; const f: fn() i32 = || a[0]; a[0] = 9; println("{f()} {a[0]}");',
                       "4 9\n"),
    "returned_copy": ('const a = make(); const b = make(); println("{a[2] + b[0]}");', "16\n"),
    "str_elements": ('const a: [str; 2] = ["x", "yz"]; const b = a; println("{a[1]}{b[0]}");', "yzx\n"),
    "derive_copy_field": ('var g = G { a: [1, 2], k: 3 }; const h = g; g.a[0] = 50; println("{h.a[0]} {g.a[0]} {h.k}");',
                          "1 50 3\n"),
    "array_elements_copy": ('const a: [i32; 2] = [1, 2]; var v: Array[[i32; 2]] = Array.empty(); v.push(a); v.push(a); '
                            'const e = v[1]; println("{e[1] + a[0]}");', "3\n"),
    # Review 2026-12-14: iterating a `Copy` array by value walks a snapshot,
    # so the body may change the array without affecting the loop.
    "loop_snapshot": ('var a: [i32; 3] = [1, 2, 3]; var t = 0; for v : a { a[2] = 100; t = t + v; } '
                      'var m: [[i32; 2]; 2] = [[1, 2], [3, 4]]; for r : m { m[1][0] = 300; t = t + r[0]; } '
                      'println("{t} {a[2]} {m[1][0]}");', "10 100 300\n"),
    "nested_slice": ('const g: [[i32; 2]; 2] = [[1, 2], [3, 4]]; const s = g[0:2]; println("{s[1][0]}");', "3\n"),
}

REJECTED = {
    "owning_elements_move": ('const a: [String; 1] = [String.from("q")]; const b = a; println("{a[0]}");',
                             "S10", "use of moved value 'a'"),
    "exclusive_reference_elements": ('var x: i32 = 1; const a: [&i32!; 1] = [&x!]; const b = a; const c = a;',
                                     "S10", "moved value"),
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
    with tempfile.TemporaryDirectory(prefix="quazi-copy-arrays-") as directory:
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
    print(f"PASS copy arrays: {len(VALID)} plain fixed arrays copy independently "
          f"(valgrind: {'yes' if valgrind else 'no'}), {len(REJECTED)} owning arrays still move")


if __name__ == "__main__":
    main()
