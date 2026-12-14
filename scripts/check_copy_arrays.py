#!/usr/bin/env python3
"""Check D-045 (plan C17): a fixed array of `Copy` elements is `Copy`:
plain words (numbers, `bool`, `str`, shared references, raw pointers,
nested such arrays; stage 1) and `@derive(Copy)` structs and enums (every
element gets its own storage; stage 2). Assignment, arguments, captures and
`Copy` generics duplicate it, and the copies are independent. Arrays of owning elements
stay move types. Programs link libc and also run under valgrind (libc
allocator) when valgrind is available."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

PRELUDE = ("import std.io.println;\n"
           "@derive(Copy)\nstruct G { a: [i32; 2], k: i64 }\n"
           "@derive(Copy)\nstruct P { a: i64, b: i64 }\n"
           "@derive(Copy)\nstruct H { ps: [P; 2], k: i64 }\n"
           "@derive(Copy)\nenum E { A([P; 3]), B }\n"
           "fn spread(...ps: P) fn() i64 { var c: fn() i64 = || 0; for x : ps { c = || x.a; } ret c; }\n"
           "unsafe fn peek[U: Copy](p: *u8) U { const q: *U = p as *U; ret *q; }\n"
           "enum F { A(i64, [String; 2]), B }\n"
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
    # Stage 2: arrays of `@derive(Copy)` aggregates.
    "aggregate_assign": ('var a: [P; 2] = [P { a: 1, b: 2 }, P { a: 3, b: 4 }]; var b = a; b[0].a = 50; '
                         'println("{a[0].a} {b[0].a}");', "1 50\n"),
    "aggregate_generic": ('const a: [P; 2] = [P { a: 1, b: 2 }, P { a: 3, b: 4 }]; const b = dup(a); '
                          'println("{b[1].b} {a[0].a}");', "4 1\n"),
    "aggregate_field": ('var h = H { ps: [P { a: 1, b: 2 }, P { a: 3, b: 4 }], k: 5 }; const g = h; h.ps[1].b = 40; '
                        'println("{g.ps[1].b} {h.ps[1].b} {g.k}");', "4 40 5\n"),
    "aggregate_nested_row": ('var g: [[P; 1]; 2] = [[P { a: 1, b: 2 }], [P { a: 3, b: 4 }]]; const r = g[1]; const c = g; '
                             'g[1][0].a = 9; println("{r[0].a} {c[1][0].a} {g[1][0].a}");', "3 3 9\n"),
    "aggregate_capture": ('var a: [P; 2] = [P { a: 1, b: 2 }, P { a: 3, b: 4 }]; if true { const f: fn() i64 = || a[0].a; f(); } '
                          'a[0].a = 6; println("{a[0].a}");', "6\n"),
    "aggregate_option": ('const a: [Option[i32]; 2] = [Some(1), None]; const b = a; const c = a; '
                         'println("{match b[0] { Some(x): x, None: 0 }} {match c[1] { Some(x): x, None: 7 }}");', "1 7\n"),
    "aggregate_container_and_slice": ('const a: [P; 3] = [P { a: 1, b: 2 }, P { a: 3, b: 4 }, P { a: 5, b: 6 }]; '
                                      'var v: Array[[P; 3]] = Array.empty(); v.push(a); v.push(a); const e = v[1]; '
                                      'const s = a[1:3]; const r = &a; const d = *r; '
                                      'println("{e[2].a} {s[1].b} {d[0].b}");', "5 6 2\n"),
    # Review 2026-12-14: dropping an enum freed only element 0 of an inline
    # fixed-array payload.
    "enum_array_payload": ('const e = E.A([P { a: 1, b: 2 }, P { a: 3, b: 4 }, P { a: 5, b: 6 }]); const f = e; '
                           'const g = e; const o = Some(f); const h = F.A(3, [String.from("x"), String.from("yz")]); '
                           'println("{match g { E.A(ps): ps[2].a, E.B: 0 }}");', "5\n"),
    # Plan C31: by-value and borrowed loops over arrays of Copy aggregates;
    # the by-value loop walks a copy, so body writes do not reach it.
    "aggregate_loops": ('var a: [P; 2] = [P { a: 1, b: 2 }, P { a: 3, b: 4 }]; var v: Array[P] = Array.empty(); '
                        'for x : a { a[1].a = 30; v.push(x); println("{x.a} {x.b}"); } '
                        'for i, x : &a { println("{i} {x.a}"); } '
                        'const o: [Option[i32]; 2] = [Some(4), None]; for e : o { println("{match e { Some(n): n, None: 0 }}"); } '
                        'println("{v[1].a} {a[1].a}");',
                        "1 2\n3 4\n0 1\n1 30\n4\n0\n3 30\n"),
    # Review 2026-12-14: a closure capturing the loop variable shared the
    # element of the loop's copy (freed after the loop).
    "loop_variable_capture": ('const a: [P; 2] = [P { a: 1, b: 2 }, P { a: 3, b: 4 }]; var c: fn() i64 = || 0; '
                              'for x : a { c = || x.a; } var d: fn() i64 = || 0; for x : &a { d = || x.b; } '
                              'println("{c()} {d()} {spread(P { a: 5, b: 6 }, P { a: 7, b: 8 })()}");', "3 4 7\n"),
    # Plan C33 (safety.md): a raw read through a `*U` variable copies a
    # `Copy` value, so it may be read twice.
    "raw_copy_read": ('const x = P { a: 1, b: 2 }; const r: *P = &x; unsafe { const y: P = peek[P](r as *u8); '
                      'const z: P = peek[P](r as *u8); println("{y.a} {z.b} {x.b}"); }', "1 2 2\n"),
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
    print(f"PASS copy arrays: {len(VALID)} fixed arrays of Copy words and aggregates copy independently "
          f"(valgrind: {'yes' if valgrind else 'no'}), {len(REJECTED)} owning arrays still move")


if __name__ == "__main__":
    main()
