#!/usr/bin/env python3
"""Check that ownership analysis scales with program size (D-038 item 11):
a program of many functions and one long function are checked in time
roughly linear in their size, and a program larger than one function's
control-flow limit is not rejected for its size (the limits apply per
function since 2026-12-07; before, a 10,000-line program failed with S14
and annotation lookups were quadratic)."""

import argparse
import subprocess
import tempfile
import time
from pathlib import Path


def program(functions, statements):
    out = ["struct P { v: i32 }", "fn take(p: &P!) i32 { p.v += 1; ret p.v; }"]
    for f in range(functions):
        body = ["    var x = P { v: 1 };", "    const p = &x!;", "    var t: i32 = 0;"]
        for k in range(statements):
            body.append(f"    if true {{ const r{k}: &P! = p; t += take(r{k}) + {k}; }}")
        body.append("    var i: i32 = 0;")
        body.append("    for i < 10 { const q: &P! = p; t += take(q); if t > 100 { break; } i += 1; }")
        body.append("    ret t;")
        out.append(f"fn fun{f}() i32 {{\n" + "\n".join(body) + "\n}")
    out.append("fn main() i32 { ret fun0(); }")
    return "\n".join(out) + "\n"


def check(qz, root, name, source, command=("check", "--no-color")):
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n')
    (path / "src/main.qz").write_text(source)
    start = time.monotonic()
    result = subprocess.run([qz, *command], cwd=path, text=True, capture_output=True, timeout=900)
    elapsed = time.monotonic() - start
    assert result.returncode == 0 and "error" not in result.stdout + result.stderr, (name, result.stdout[-600:])
    return elapsed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-analysis-scaling-") as directory:
        root = Path(directory)
        many_small = check(qz, root, "many_small", program(400, 5))
        many_large = check(qz, root, "many_large", program(800, 5))
        long_small = check(qz, root, "long_small", program(10, 160))
        long_large = check(qz, root, "long_large", program(10, 320))
        # 250 functions of 43 lines exceed one function's 1,000,000-node
        # control-flow limit together.
        check(qz, root, "beyond_one_limit", program(250, 40))
        # Code generation looked annotations up by linear scans too.
        build = ("build", "--silent", "--no-incremental")
        build_small = check(qz, root, "build_small", program(400, 5), build)
        build_large = check(qz, root, "build_large", program(800, 5), build)
    assert build_large / build_small < 3.0, (build_small, build_large)
    # Linear growth doubles the time; quadratic quadrupled it. Allow noise.
    assert many_large / many_small < 3.0, (many_small, many_large)
    assert long_large / long_small < 3.0, (long_small, long_large)
    print(f"PASS analysis scaling: 400->800 functions {many_small:.2f}->{many_large:.2f} s, "
          f"160->320 statements {long_small:.2f}->{long_large:.2f} s, build {build_small:.2f}->{build_large:.2f} s; "
          f"10,000+ line program accepted")


if __name__ == "__main__":
    main()
