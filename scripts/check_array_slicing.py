#!/usr/bin/env python3
"""Check D-043 stage A (plan C15): `a[i:j]` of an `Array[T]` with `Copy`
elements is a new owned, bounds-checked `Array[T]` that does not borrow the
container: the container may change or move while the copy lives, and the
copy may be returned. Out-of-range bounds panic; owning elements and a step
are compile errors. Programs link libc and also run under valgrind (libc
allocator) when valgrind is available."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

PRELUDE = ("import std.io.println;\nfn tail(a: &Array[i64]) Array[i64] { ret a[1:]; }\n"
           "fn total(xs: [i32]) i32 { var t: i32 = 0; for x : xs { t = t + x; } ret t; }\n"
           "fn chars(xs: [String]) usize { var t: usize = 0; for i: 0..xs.len() { t = t + xs[i].len(); } ret t; }\n"
           "fn same(xs: [i32]) [i32] { ret xs; }\n")

VALID = {
    "middle": ('var a: Array[i32] = Array.from(1, 2, 3, 4); const s = a[1:3]; println("{s.len()} {s[0]} {s[1]}");',
               "2 2 3\n"),
    "open_ends": ('const a: Array[i32] = Array.from(5, 6, 7); const x = a[:2]; const y = a[1:]; const z = a[:]; '
                  'println("{x.len()} {y[0]} {z.len()}");', "2 6 3\n"),
    "empty": ('const a: Array[i32] = Array.new(); const s = a[:]; const t = a[0:0]; println("{s.len()} {t.len()}");',
              "0 0\n"),
    "independent_copy": ('var a: Array[i32] = Array.from(1, 2); const s = a[0:1]; a.push(3); a.set(0, 9); '
                         'const moved = a; println("{s[0]} {s.len()} {moved[0]}");', "1 1 9\n"),
    "returned": ('var a: Array[i64] = Array.from(1, 2, 3); const t = tail(&a); println("{t[0] + t[1]}");', "5\n"),
    "computed_bounds": ('const a: Array[u8] = Array.from(1, 2, 3, 4); const i: usize = 1; const j: i32 = 3; '
                        'const s = a[i:j]; println("{s[1]}");', "3\n"),
    # `&a` lends a fixed array as `[T]` (C15 stage B1).
    "fixed_as_slice": ('var a: [i32; 3] = [1, 2, 3]; a[2] = 40; println("{total(&a)}");', "43\n"),
    "nested_row_and_loop": ('var g: [[i32; 2]; 2] = [[1, 2], [3, 4]]; var t: i32 = total(&g[1]); '
                            'for row : &g { t = t + total(&row); } println("{t}");', "17\n"),
    "owning_fixed_as_slice": ('const a: [String; 2] = [String.from("ab"), String.from("cde")]; '
                              'println("{chars(&a)} {a[1]}");', "5 cde\n"),
}

PANICS = {
    "end_past_length": "const a: Array[i32] = Array.from(1, 2); const s = a[:5];",
    "start_after_end": "const a: Array[i32] = Array.from(1, 2, 3); const s = a[2:1];",
    "negative_start": "const a: Array[i32] = Array.from(1, 2, 3); const s = a[-1:];",
}

# A slice of a local fixed array cannot leave the function.
ESCAPE = ("fn same(xs: [i32]) [i32] { ret xs; }\n"
          "fn escape() [i32] { const a: [i32; 2] = [1, 2]; ret same(&a); }\nfn main() i32 { ret 0; }\n")


FIELD = ("fn total(xs: [i32]) i32 { ret xs[0]; }\nstruct S { arr: [i32; 3] }\n"
         "fn main() i32 { const s = S { arr: [1, 2, 3] }; ret total(&s.arr); }\n")
REFERENCE = ("fn total(xs: [i32]) i32 { ret xs[0]; }\nfn g(r: &[i32; 3]) i32 { ret total(r); }\n"
             "fn main() i32 { const a: [i32; 3] = [1, 2, 3]; ret g(&a); }\n")

REJECTED = {
    "owning_elements": ('var a: Array[String] = Array.new(); a.push(String.from("x")); const s = a[0:1];',
                        "S10", "is not `Copy`"),
    "fixed_by_value_to_slice": ("const a: [i32; 2] = [1, 2]; const n = total(a);", "S08", "pass `&` of the fixed-size array"),
    "slice_of_temporary": ("const s = same(&[1, 2]);", "S14", "bind a call result or temporary to a local first"),
    "array_written_while_lent": ("var a: [i32; 2] = [1, 2]; const s = same(&a); a[0] = 5; println(\"{s[0]}\");",
                                 "S10", "while it is shared-borrowed"),
    "slice_escapes": (ESCAPE, "S10", "does not outlive this function"),
    # Review 2026-12-13: arrays in fields, behind references or in `Array`
    # elements may be packed; only local arrays are lent as slices.
    "field_array_as_slice": (FIELD, "S08", "only a local fixed-size array"),
    "reference_as_slice": (REFERENCE, "S08", "only a local fixed-size array"),
    "array_element_as_slice": ("var v: Array[[i32; 2]] = Array.new(); v.push([1, 2]); const n = total(v.get_ref(0));",
                               "S08", "only a local fixed-size array"),
    "step": ("const a: Array[i32] = Array.from(1, 2, 3); const s = a[0:2:1];", "S04", "cannot be sliced with a step"),
}


def build(qz, root, name, body):
    # Linking libc gives programs libc's allocator, which valgrind tracks.
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n\n[build]\nentry="src/main.qz"\n'
                                     '\n[target.x86_64-linux.link]\nlibc = true\n')
    source = body if body.startswith("fn ") else f"{PRELUDE}fn main() i32 {{ {body} ret 0; }}\n"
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
    with tempfile.TemporaryDirectory(prefix="quazi-array-slicing-") as directory:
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
        for name, body in PANICS.items():
            built, binary = build(qz, root, f"panic_{name}", body)
            if built.returncode != 0:
                failures.append(f"panic {name}: build failed {(built.stdout + built.stderr)[-300:]!r}")
                continue
            run = subprocess.run([str(binary)], text=True, capture_output=True, timeout=60)
            if run.returncode == 0 or "slice index out of range" not in run.stderr + run.stdout:
                failures.append(f"panic {name}: got rc {run.returncode} {(run.stdout + run.stderr)[-300:]!r}")
        for name, (body, code, message) in REJECTED.items():
            built, _ = build(qz, root, f"rejected_{name}", body)
            text = built.stdout + built.stderr
            if built.returncode == 0 or f"error[{code}]" not in text or message not in text:
                failures.append(f"rejected {name}: expected {code} {message!r}, got {text[-300:]!r}")
    assert not failures, "\n".join(failures)
    print(f"PASS array slicing: {len(VALID)} Array[T] slices and fixed arrays lent as [T] (valgrind: {'yes' if valgrind else 'no'}), "
          f"{len(PANICS)} out-of-range bounds panic, {len(REJECTED)} rejected")


if __name__ == "__main__":
    main()
