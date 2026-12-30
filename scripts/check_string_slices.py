#!/usr/bin/env python3
"""String range slices copy, views are explicit (D-043, D-046; plan C26).

`text[a:b]` on `str` and `String` is a new owned `String` that does not
borrow `text`: the text may change or be dropped afterwards and the slice may
be returned. `text.view(a, b)` is the zero-copy `str` of the same runes
(rune indices, clamped like the slice); it borrows a `String` like
`as_str()`. Valid programs print exactly and are valgrind-clean when valgrind
is available; misuse of a view is S10, and a slice is not a `str`."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

VALID = {
    "slice_is_owned": ("""import std.io;
fn tail(text: str) String { ret text[6:]; }
fn main() i32 {
    var t = String.from("hello world");
    var s = t[0:5];
    s.push_str("!");
    t.push_str(" and more text to grow the buffer past its first size");
    const h = String.from("héllo");
    const e = h[1:2].as_str() == "é";
    io.println("{s} {tail(t.as_str()).len()} {e} {h[-3:]} {h[::-1]}");
    ret 0;
}
""", "hello! 58 true llo olléh\n"),
    "slice_outlives_text": ("""import std.io;
fn main() i32 {
    var keep = String.new();
    if true {
        const t = String.from("a long string that is definitely more than 32 bytes long");
        keep = t[2:6];
    }
    io.println(keep.as_str());
    ret 0;
}
""", "long\n"),
    "views": ("""import std.io;
fn count(text: str, c: str) usize {
    var n: usize = 0;
    var i: usize = 0;
    for (i < text.len()) { if (text.view(i, i + 1) == c) { n = n + 1; } i++; }
    ret n;
}
fn main() i32 {
    const t = String.from("usr/löcal/share/");
    const w = t.view(4, 9);
    const n = count(t.as_str(), "/");
    const b = "abc".view(1, 2);
    io.println("{n} {w} {t.view(0, 100).len()} {t.view(5, 2).len()} {b}");
    ret 0;
}
""", "3 löcal 16 0 b\n"),
    "namespaced_calls_in_slice_and_range_bounds": ({
        "text.qz": """fn rune_offset(input: str, byte_offset: usize) isize {
    var count: isize = 0;
    var i: usize = 0;
    const n: usize = input.bytes_len();
    var until: usize = byte_offset;
    if (until > n) { until = n; }
    for (i < until) {
        count++;
        i++;
    }
    ret count;
}
fn step_of[T](v: T) T { ret v; }
pub fn byte_slice(input: str, from: usize, until: usize) String {
    ret input[rune_offset(input, from):rune_offset(input, until)];
}
pub fn stepped_slice(input: str, from: usize, until: usize) String {
    ret input[rune_offset(input, from):rune_offset(input, until):step_of(2 as isize)];
}
pub fn range_sum(input: str, from: usize, until: usize) i64 {
    const r = rune_offset(input, from)..rune_offset(input, until);
    ret r.start + r.end;
}
""",
        "main.qz": """import std.io;
import text;
fn main() i32 {
    const s = "abcdef";
    const a = text.byte_slice(s, 1, 5);
    const b = text.stepped_slice(s, 0, 6);
    const c = text.range_sum(s, 1, 5);
    io.println("{a} {b} {c}");
    ret 0;
}
""",
    }, "bcde ace 6\n"),
}

REJECTED = {
    "slice_is_not_str": ("""fn main() i32 {
    const t = String.from("abc");
    const s: str = t[0:1];
    ret 0;
}
""", "S01", "declared str, got String"),
    "view_borrows_string": ("""import std.io;
fn main() i32 {
    var t = String.from("abc");
    const w = t.view(0, 2);
    t.push_str("a long string that is definitely more than 32 bytes long");
    io.println(w);
    ret 0;
}
""", "S10", "borrow"),
    "view_of_local_not_returned": ("""fn first(n: i32) str {
    const t = String.from("abc");
    ret t.view(0, 1);
}
fn main() i32 { ret 0; }
""", "S10", "cannot return"),
}


def build(qz, root, name, source):
    project = root / name
    (project / "src").mkdir(parents=True)
    (project / "quazi.toml").write_text(
        '[package]\nname = "p"\n[build]\nentry = "src/main.qz"\n[target.x86_64-linux.link]\nlibc = true\n'
    )
    if isinstance(source, dict):
        for rel_path, content in source.items():
            target = project / "src" / rel_path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(content)
    else:
        (project / "src" / "main.qz").write_text(source)
    binary = root / f"{name}.bin"
    result = subprocess.run(
        [qz, "build", "--silent", "--no-incremental", "--no-color", "-o", str(binary)],
        cwd=project, capture_output=True, text=True, timeout=600,
    )
    return result, binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    parser.add_argument("--valgrind", default=shutil.which("valgrind"))
    args = parser.parse_args()
    qz = str(args.qz.resolve())
    failures = []
    with tempfile.TemporaryDirectory(prefix="quazi-string-slices-") as directory:
        root = Path(directory)
        for name, (source, expected) in VALID.items():
            built, binary = build(qz, root, name, source)
            if built.returncode != 0:
                failures.append(f"{name}: build failed: {(built.stdout + built.stderr)[-400:]!r}")
                continue
            run = subprocess.run([str(binary)], capture_output=True, text=True, timeout=120)
            if run.returncode != 0 or run.stdout != expected:
                failures.append(f"{name}: exit {run.returncode}, expected {expected!r}, got {run.stdout!r}")
                continue
            if args.valgrind:
                checked = subprocess.run(
                    [args.valgrind, "-q", "--leak-check=full", "--error-exitcode=9", str(binary)],
                    capture_output=True, text=True, timeout=600,
                )
                if checked.returncode != 0:
                    failures.append(f"{name}: valgrind {checked.stderr[-400:]!r}")
        for name, (source, code, message) in REJECTED.items():
            built, _ = build(qz, root, f"rejected_{name}", source)
            text = built.stdout + built.stderr
            if built.returncode == 0 or f"error[{code}]" not in text or message not in text:
                failures.append(f"rejected {name}: expected {code} {message!r}, got {text[-300:]!r}")
    assert not failures, "\n".join(failures)
    print(f"PASS string slices: {len(VALID)} programs exact, {len(REJECTED)} rejected "
          f"(valgrind: {'yes' if args.valgrind else 'no'})")


if __name__ == "__main__":
    main()
