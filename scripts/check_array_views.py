#!/usr/bin/env python3
"""Zero-copy views of fixed arrays and slices (D-046, plan C26 stage B).

`a.view(i, j)` of a local fixed array (or a row) or a `[T]` slice is a `[T]`
of the same elements: bounds are checked at run time, a view of an array
borrows it like `&a`, and a slice copies like a `str`. Slices are read-only:
writes through `[T]` are S07. Valid programs print exactly and are
valgrind-clean when valgrind is available."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

VALID = {
    "views_and_subviews": (f"""import std.io;
fn sum(xs: [i32]) i32 {{ var t: i32 = 0; for x : xs {{ t = t + x; }} ret t; }}
fn inner(xs: [i32]) i32 {{ ret sum(xs.view(1, xs.len())); }}
fn main() i32 {{
    const a: [i32; 5] = [1, 2, 3, 4, 5];
    const w = a.view(1, 4);
    io.println("{{w.len()}} {{w[0]}} {{w[2]}} {{sum(w)}} {{inner(w)}} {{sum(a.view(0, 0))}}");
    ret 0;
}}
""", "3 2 4 9 7 0\n"),
    "rows_and_view_elements": (f"""import std.io;
fn sum(xs: [i32]) i32 {{ var t: i32 = 0; for x : xs {{ t = t + x; }} ret t; }}
fn main() i32 {{
    const g: [[i32; 3]; 2] = [[1, 2, 3], [4, 5, 6]];
    const strs: [str; 3] = ["a", "bb", "ccc"];
    const w = strs.view(1, 3);
    io.println("{{sum(g[1].view(1, 3))}} {{w[1]}} {{w.len()}}");
    ret 0;
}}
""", "11 ccc 2\n"),
    "view_of_slice_parameter": (f"""import std.io;
fn keep(xs: [i32]) [i32] {{ const y = xs; ret y.view(0, 1); }}
fn main() i32 {{
    const a: [i32; 3] = [4, 5, 6];
    const k = keep(&a);
    io.println("{{k[0]}} {{k.len()}}");
    ret 0;
}}
""", "4 1\n"),
    "owning_elements_read": (f"""import std.io;
fn main() i32 {{
    const a: [String; 2] = [String.from("x"), String.from("y")];
    const w = a.view(0, 2);
    io.println("{{w[1]}}");
    ret 0;
}}
""", "y\n"),
    # Review of stage B: slices own nothing (no destructor, no owner).
    "array_of_views": (f"""import std.io;
fn main() i32 {{
    const a: [i32; 2] = [1, 2];
    var ws: Array[[i32]] = Array.new();
    ws.push(a.view(0, 2));
    io.println("{{ws[0][1]}}");
    ret 0;
}}
""", "2\n"),
    "option_of_view_matched_twice": (f"""import std.io;
fn id(xs: [String]) [String] {{ ret xs; }}
fn main() i32 {{
    const a: [String; 2] = [String.from("aaaaaaaaaaaaaaaaaaaaaaaaaa"), String.from("bbbbbbbbbbbbbbbbbbbbbbbbbbbb")];
    const o: Option[[String]] = Option.Some(id(&a));
    const n = match o {{ Some(s): s.len(), None: 0, }};
    const m = match o {{ Some(s): s.len(), None: 0, }};
    io.println("{{n}} {{m}}");
    ret 0;
}}
""", "2 2\n"),
    "struct_with_slice_field": (f"""import std.io;
struct H {{ s: [i32] }}
fn main() i32 {{
    const a: [i32; 1] = [1];
    const h = H {{ s: a.view(0, 1) }};
    io.println("{{h.s.len()}}");
    ret 0;
}}
""", "1\n"),
}

REJECTED = {
    "array_changed_while_viewed": (f"""import std.io;
fn main() i32 {{
    var a: [i32; 3] = [1, 2, 3];
    const w = a.view(0, 2);
    a[0] = 9;
    io.println("{{w[0]}}");
    ret 0;
}}
""", "S10", "while it is shared-borrowed"),
    "view_of_local_returned": (f"""fn f() [i32] {{
    const a: [i32; 3] = [1, 2, 3];
    ret a.view(0, 2);
}}
fn main() i32 {{ ret 0; }}
""", "S10", "cannot return a borrowed value"),
    "view_outlives_array": (f"""import std.io;
fn main() i32 {{
    var keep: [i32] = [];
    if true {{
        const a: [i32; 3] = [1, 2, 3];
        keep = a.view(0, 2);
    }}
    io.println("{{keep.len()}}");
    ret 0;
}}
""", "S10", "would outlive its owner"),
    "view_of_field_array": (f"""import std.io;
struct P {{ r: [i32; 2] }}
fn main() i32 {{
    const p = P {{ r: [1, 2] }};
    const w = p.r.view(0, 1);
    ret 0;
}}
""", "S04", "only a local fixed-size array has a view"),
    "write_through_slice_parameter": (f"""import std.io;
fn set(xs: [i32]) void {{ xs[0] = 5; }}
fn main() i32 {{
    const a: [i32; 3] = [1, 2, 3];
    set(&a);
    io.println("{{a[0]}}");
    ret 0;
}}
""", "S07", "cannot assign through a shared reference"),
    "write_through_view": (f"""import std.io;
fn main() i32 {{
    var a: [i32; 3] = [1, 2, 3];
    const w = a.view(0, 2);
    w[0] = 7;
    io.println("{{a[0]}}");
    ret 0;
}}
""", "S07", "cannot assign through a shared reference"),
    "compound_write_through_slice": (f"""import std.io;

fn bump(xs: [i32]) void {{ xs[0] += 1; }}
fn main() i32 {{ ret 0; }}
""", "S07", "cannot assign through a shared reference"),
    "no_view_on_array_type": (f"""import std.io;
fn main() i32 {{
    const a: Array[i32] = Array.new();
    const w = a.view(0, 0);
    ret 0;
}}
""", "S04", "no method `view` on type `Array[i32]`"),
}


def build(qz, root, name, source):
    project = root / name
    (project / "src").mkdir(parents=True)
    (project / "quazi.toml").write_text(
        '[package]\nname = "p"\n[build]\nentry = "src/main.qz"\n[target.x86_64-linux.link]\nlibc = true\n'
    )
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
    with tempfile.TemporaryDirectory(prefix="quazi-array-views-") as directory:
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
    print(f"PASS array views: {len(VALID)} programs exact, {len(REJECTED)} rejected "
          f"(valgrind: {'yes' if args.valgrind else 'no'})")


if __name__ == "__main__":
    main()
