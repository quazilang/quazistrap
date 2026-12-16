#!/usr/bin/env python3
"""Element moves out of local fixed arrays by an integer literal index
(D-048, plan C9): the moved element has a bit in the array's cleanup mask,
so cleanup (also on paths that did not move, and in panic pads) destroys only
the live elements; assigning the element makes it owned again. Reading the
moved element, the whole array, or any element by a runtime index is S10, as
are moves of a borrowed element, inside loops without reinitialization and
through references. Valid programs print exactly and are valgrind-clean
when valgrind is available."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

LONG = '"a long string that is definitely more than 32 bytes long"'

VALID = {
    "move_and_reassign": (f"""import std.io;
fn main() i32 {{
    var arr: [String; 2] = [String.from({LONG}), String.from("b")];
    const a = arr[0];
    io.println("{{a.len()}} {{arr[1]}}");
    arr[0] = String.from("c");
    io.println("{{arr[0]}} {{arr[1]}}");
    ret 0;
}}
""", "56 b\nc b\n"),
    "move_into_call": (f"""import std.io;
struct T {{ id: i32 }}
impl T {{ fn free(self: T) void {{ io.println("free {{self.id}}"); }} }}
fn take(t: T) void {{ io.println("took {{t.id}}"); }}
fn main() i32 {{
    const arr: [T; 3] = [T {{ id: 1 }}, T {{ id: 2 }}, T {{ id: 3 }}];
    take(arr[1]);
    io.println("end");
    ret 0;
}}
""", "took 2\nfree 2\nend\nfree 1\nfree 3\n"),
    "conditional_moves": (f"""import std.io;
struct T {{ id: i32 }}
impl T {{ fn free(self: T) void {{ io.println("free {{self.id}}"); }} }}
fn take(t: T) void {{ io.println("took {{t.id}}"); }}
fn pick(c: bool) void {{
    var arr: [T; 2] = [T {{ id: 1 }}, T {{ id: 2 }}];
    if c {{ take(arr[0]); arr[0] = T {{ id: 5 }}; }}
    if c {{ take(arr[1]); }}
    io.println("end {{c}}");
}}
fn main() i32 {{ pick(true); pick(false); ret 0; }}
""", "took 1\nfree 1\ntook 2\nfree 2\nend true\nfree 5\nend false\nfree 1\nfree 2\n"),
    "reinit_in_loop": (f"""import std.io;
fn main() i32 {{
    var arr: [String; 2] = [String.from({LONG}), String.from("b")];
    var i = 0;
    for (i < 2) {{ const a = arr[0]; arr[0] = String.from("n"); i++; }}
    io.println(arr[0].as_str());
    ret 0;
}}
""", "n\n"),
    "whole_reassignment": (f"""import std.io;
fn main() i32 {{
    var arr: [String; 2] = [String.from({LONG}), String.from("b")];
    const a = arr[0];
    arr = [String.from("x"), String.from("y")];
    io.println("{{arr[0]}} {{a.len()}}");
    ret 0;
}}
""", "x 56\n"),
    "by_value_parameter": (f"""import std.io;
fn first(arr: [String; 2]) String {{ const a = arr[1]; ret a; }}
fn main() i32 {{
    const s = first([String.from({LONG}), String.from("b")]);
    io.println(s.as_str());
    ret 0;
}}
""", "b\n"),
    "match_arm": (f"""import std.io;
struct T {{ id: i32 }}
impl T {{ fn free(self: T) void {{ io.println("free {{self.id}}"); }} }}
fn take(t: T) i32 {{ ret t.id; }}
fn boom(n: i32) i32 {{ if n > 0 {{ panic("boom"); }} ret n; }}
fn body() i32 {{
    const arr: [T; 3] = [T {{ id: 1 }}, T {{ id: 2 }}, T {{ id: 3 }}];
    const a = take(arr[1]);
    ret a + boom(1);
}}
fn arm(c: bool) i32 {{
    const arr: [T; 2] = [T {{ id: 7 }}, T {{ id: 8 }}];
    const t = match c {{ true: arr[0], false: T {{ id: 9 }} }};
    ret t.id;
}}
fn main() i32 {{

    io.println("arm {{arm(true)}}");
    io.println("arm {{arm(false)}}");
    ret 0;
}}
""", "free 7\nfree 8\narm 7\nfree 9\nfree 7\nfree 8\narm 9\n"),
    "match_on_element": (f"""import std.io;
struct T {{ id: i32 }}
impl T {{ fn free(self: T) void {{ io.println("free {{self.id}}"); }} }}
fn take(t: T) void {{ io.println("took {{t.id}}"); }}
fn main() i32 {{
    var a: [Option[T]; 2] = [Some(T {{ id: 1 }}), Some(T {{ id: 2 }})];
    match a[0] {{ Some(t): take(t), None: io.println("none"), }};
    io.println("end");
    a[0] = Some(T {{ id: 5 }});
    ret 0;
}}
""", "took 1\nfree 1\nend\nfree 5\nfree 2\n"),
    "match_binds_string_element": (f"""import std.io;
fn take(s: String) void {{ io.println("took {{s.len()}}"); }}
fn main() i32 {{
    var a: [String; 2] = [String.from({LONG}), String.from("b")];
    match a[0] {{ s: take(s), }};
    io.println("{{a[1]}}");
    ret 0;
}}
""", "took 56\nb\n"),
    "try_on_element": (f"""import std.io;
fn f(first: bool) Option[usize] {{
    var a: [Option[String]; 2] = [Some(String.from({LONG})), None];
    const t = if first {{ a[0]? }} else {{ a[1]? }};
    ret Some(t.len());
}}
fn main() i32 {{
    io.println("{{f(true).unwrap_or(0)}} {{f(false).is_none()}}");
    ret 0;
}}
""", "56 true\n"),
    "try_in_branches": (f"""import std.io;
struct T {{ id: i32 }}
impl T {{ fn free(self: T) void {{ io.println("free {{self.id}}"); }} }}
fn f(first: bool) Option[i32] {{
    var a: [Option[T]; 2] = [Some(T {{ id: 1 }}), Some(T {{ id: 2 }})];
    const t = if first {{ a[0]? }} else {{ a[1]? }};
    io.println("got {{t.id}}");
    ret Some(t.id);
}}
fn main() i32 {{ const x = f(true); io.println("--"); const y = f(false); ret 0; }}
""", "got 1\nfree 1\nfree 2\n--\ngot 2\nfree 2\nfree 1\n"),
    # Not specific to elements: the untaken branch's field leaked.
    "try_in_branches_fields": (f"""import std.io;
struct T {{ id: i32 }}
impl T {{ fn free(self: T) void {{ io.println("free {{self.id}}"); }} }}
struct S {{ a: Option[T], b: Option[T] }}
fn f(first: bool) Option[i32] {{
    const s = S {{ a: Some(T {{ id: 1 }}), b: Some(T {{ id: 2 }}) }};
    const t = if first {{ s.a? }} else {{ s.b? }};
    io.println("got {{t.id}}");
    ret Some(t.id);
}}
fn main() i32 {{ const x = f(true); io.println("--"); const y = f(false); ret 0; }}
""", "got 1\nfree 1\nfree 2\n--\ngot 2\nfree 2\nfree 1\n"),
}

REJECTED = {
    "moved_element_read": (f"""import std.io;
fn main() i32 {{
    const arr: [String; 2] = [String.from({LONG}), String.from("b")];
    const a = arr[0];
    io.println(arr[0].as_str());
    ret 0;
}}
""", 'use of moved element `arr[0]`'),
    "whole_array_after_move": (f"""import std.io;
fn f(a: [String; 2]) usize {{ ret a[0].len(); }}
fn main() i32 {{
    const arr: [String; 2] = [String.from({LONG}), String.from("b")];
    const a = arr[0];
    ret f(arr) as i32;
}}
""", "use of partially moved value 'arr' (element `arr[0]`"),
    "runtime_index_after_move": (f"""import std.io;
fn main() i32 {{
    const arr: [String; 2] = [String.from({LONG}), String.from("b")];
    const i: usize = 1;
    const a = arr[0];
    io.println(arr[i].as_str());
    ret 0;
}}
""", 'use of partially moved array `arr`'),
    "borrowed_element": (f"""import std.io;
fn main() i32 {{
    var arr: [String; 2] = [String.from({LONG}), String.from("b")];
    const r = &arr[0];
    const a = arr[0];
    io.println(r.as_str());
    ret 0;
}}
""", 'cannot move this element out of a fixed array'),
    "loop_without_reinit": (f"""import std.io;
fn main() i32 {{
    var arr: [String; 2] = [String.from({LONG}), String.from("b")];
    var i = 0;
    for (i < 2) {{ const a = arr[0]; i++; }}
    ret 0;
}}
""", "cannot move 'arr[0]' inside a loop"),
    "twice": (f"""import std.io;
fn main() i32 {{
    const arr: [String; 2] = [String.from({LONG}), String.from("b")];
    const a = arr[0];
    const b = arr[0];
    ret 0;
}}
""", 'use of moved element `arr[0]`'),
    "through_reference": (f"""fn byref(arr: &[String; 2]) usize {{ const a = arr[0]; ret a.len(); }}
fn main() i32 {{ ret 0; }}
""", 'cannot move'),
}

def build(qz, root, name, source):
    # Linking libc gives programs libc's allocator, which valgrind tracks.
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n\n[build]\nentry="src/main.qz"\n'
                                     '\n[target.x86_64-linux.link]\nlibc = true\n')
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
    with tempfile.TemporaryDirectory(prefix="quazi-element-moves-") as directory:
        root = Path(directory)
        for name, (source, message) in REJECTED.items():
            built, _ = build(qz, root, f"rejected_{name}", source)
            text = built.stdout + built.stderr
            if built.returncode == 0 or "error[S10]" not in text or message not in text:
                failures.append(f"rejected {name}: expected S10 {message!r}, got {text[-300:]!r}")
        for name, (source, expected) in VALID.items():
            built, binary = build(qz, root, name, source)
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
    assert not failures, "\n".join(failures)
    print(f"PASS element moves: {len(VALID)} programs exact, {len(REJECTED)} rejected "
          f"(valgrind: {'yes' if valgrind else 'no'})")


if __name__ == "__main__":
    main()
