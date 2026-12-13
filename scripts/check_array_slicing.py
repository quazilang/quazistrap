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

PRELUDE = "import std.io.println;\nfn tail(a: &Array[i64]) Array[i64] { ret a[1:]; }\n"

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
}

PANICS = {
    "end_past_length": "const a: Array[i32] = Array.from(1, 2); const s = a[:5];",
    "start_after_end": "const a: Array[i32] = Array.from(1, 2, 3); const s = a[2:1];",
    "negative_start": "const a: Array[i32] = Array.from(1, 2, 3); const s = a[-1:];",
}

REJECTED = {
    "owning_elements": ('var a: Array[String] = Array.new(); a.push(String.from("x")); const s = a[0:1];',
                        "S10", "is not `Copy`"),
    "step": ("const a: Array[i32] = Array.from(1, 2, 3); const s = a[0:2:1];", "S04", "cannot be sliced with a step"),
}


def build(qz, root, name, body):
    # Linking libc gives programs libc's allocator, which valgrind tracks.
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n\n[build]\nentry="src/main.qz"\n'
                                     '\n[target.x86_64-linux.link]\nlibc = true\n')
    (path / "src/main.qz").write_text(f"{PRELUDE}fn main() i32 {{ {body} ret 0; }}\n")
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
    print(f"PASS array slicing: {len(VALID)} Array[T] slices copy (valgrind: {'yes' if valgrind else 'no'}), "
          f"{len(PANICS)} out-of-range bounds panic, {len(REJECTED)} rejected")


if __name__ == "__main__":
    main()
