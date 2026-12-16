#!/usr/bin/env python3
"""Check D-030 `str` views without a terminating NUL: concatenation and
comparison use lengths (an embedded NUL is text), and a view that does not
end with a NUL reaches C and the OS as a NUL-terminated copy through an
intrinsic (`getenv`) and a system call (`access`) (`@api` functions with
`str` parameters exist only in std's Windows bindings). Views are built by hand (the slicing API is open, asks
В40). Native and source-removed QZI; with --valgrind also under memcheck."""

import argparse
import subprocess
import tempfile
from pathlib import Path

PROGRAM = """import std.io;
import std.core;
import std.os;
import std.fs;

// A view of the first `length` bytes of `text`: the byte after it is not NUL.
fn view(text: str, length: usize) str {
    var result: str = "";
    unsafe {
        var cell: *u8! = core.malloc(16);
        *(cell as **u8!) = core.str_as_ptr(text);
        *((cell + 8) as *usize!) = length;
        result = *(cell as *str);
        core.free(cell);
    }
    ret result;
}

fn main() i32 {
    var with_nul: str = "he\\0llo";
    const joined = with_nul + " world";
    var owner = String.from("x\\0y");
    owner.push_str("\\0z");
    var a: str = "a\\0b";
    var b: str = "a";
    io.println("{joined.bytes_len()} {owner.bytes_len()} {a == b} {a > b} {b < a}");
    const home = view("HOMEXYZ", 4);
    const passwd = view("/etc/passwdXYZ", 11);
    const prefix = view("abcdef", 3);
    const measured = prefix.bytes_len();
    const same = prefix == "abc";
    const extended = prefix + "!";
    io.println("{os.env_present(home)} {fs.exists(passwd)} {measured} {same} {extended}");
    const s1 = String.from("a\\0b");
    const s2 = String.from("a\\0c");
    const v1 = s1.as_str();
    io.println("{s1.len()} {v1.bytes_len()} {s1 == s2} {v1 == s2.as_str()}");
    // D-034: `[a:b]` is a view of the same bytes (no copy, no NUL after it).
    const outer: str = "xHOMEx";
    const inner = outer.view(1, 5);
    var shared = false;
    unsafe { shared = core.str_as_ptr(inner) == core.str_as_ptr(outer) + 1; }
    const inner_len = inner.bytes_len();
    io.println("{os.env_present(inner)} {shared} {inner_len} {inner}");
    ret 0;
}
"""
EXPECTED = "12 5 false true true\ntrue true 3 true abc!\n3 3 false false\ntrue true 4 HOME\n"

# `str + str` results are unowned today (asks В41), so the leak check runs on
# the views without concatenation; memory errors are checked on PROGRAM too.
NO_CONCAT = PROGRAM.replace('const joined = with_nul + " world";', 'const joined = with_nul;').replace(
    'const extended = prefix + "!";', 'const extended = prefix;')


def run(command, cwd):
    result = subprocess.run(command, cwd=cwd, text=True, capture_output=True, timeout=600)
    assert result.returncode == 0, f"{command!r}: {result.stdout}{result.stderr}"
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    parser.add_argument("--valgrind", type=Path, help="also run under memcheck")
    args = parser.parse_args()
    qz = str(args.qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-str-views-") as directory:
        root = Path(directory)
        def project(name, libc, source=PROGRAM):
            app = root / name
            (app / "src").mkdir(parents=True)
            manifest = f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n'
            if libc:
                manifest += '[target.x86_64-linux.link]\nlibc = true\n'
            (app / "quazi.toml").write_text(manifest)
            (app / "src/main.qz").write_text(source)
            return app
        app = project("app", False)
        assert run([qz, "run", "--silent", "--no-incremental"], app).stdout == EXPECTED
        artifact = root / "app.qzi"
        run([qz, "build", "-i", "--silent", "--no-incremental", "-o", str(artifact)], app)
        (app / "src/main.qz").unlink()
        portable = root / "portable"
        portable.mkdir()
        assert run([qz, "run", str(artifact), "--silent", "--no-incremental"], portable).stdout == EXPECTED
        if args.valgrind:
            checked = project("memcheck", True)
            run([qz, "build", "--silent", "--no-incremental", "-o", str(checked / "app")], checked)
            run([str(args.valgrind), "--leak-check=full", "--errors-for-leak-kinds=none",
                 "--error-exitcode=9", str(checked / "app")], checked)
            leaks = project("leaks", True, NO_CONCAT)
            run([qz, "build", "--silent", "--no-incremental", "-o", str(leaks / "app")], leaks)
            run([str(args.valgrind), "--leak-check=full", "--errors-for-leak-kinds=definite",
                 "--error-exitcode=9", str(leaks / "app")], leaks)
    memcheck = ", valgrind clean" if args.valgrind else ""
    print("PASS str views: length-based concatenation and comparison; unterminated views reach "
          f"getenv and access as NUL-terminated copies; native and QZI{memcheck}")


if __name__ == "__main__":
    main()
