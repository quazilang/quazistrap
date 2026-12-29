#!/usr/bin/env python3
"""Check D-042 (plan C14): an inherent method declared without `pub` is
private to its file, like a free function. Calls from another file (through
a value, `Type.method()`, a generic struct, or a QZI library) are S04; the
same file, `pub fn` methods and trait impl methods stay callable. The
compiler still runs a private `free` hook when it destroys a value in
another file; an explicit call of that hook from another file is S04."""

import argparse
import subprocess
import tempfile
from pathlib import Path

SHAPES = """import std.io.println;
pub struct Sq { n: i32 }
pub struct Bx[T] { v: T }
pub trait Area { fn area(self: &Self) i32; }
impl Area for Sq { fn area(self: &Sq) i32 { ret self.n * self.n; } }
impl Sq {
    pub fn new(n: i32) Sq { ret Sq { n: n }; }
    fn secret(self: &Sq) i32 { ret self.n * 2; }
    pub fn open(self: &Sq) i32 { ret self.secret() + 1; }
    fn make() Sq { ret Sq { n: 9 }; }
    pub fn made() Sq { ret Sq.make(); }
    fn hidden[T](self: &Sq, value: &T) i32 { ret self.n * 3; }
    pub fn shown[T](self: &Sq, value: &T) i32 { ret self.hidden(value) + 1; }
}
impl Bx[T] {
    pub fn wrap(v: T) Bx[T] { ret Bx { v: v }; }
    fn peek(self: &Bx[T]) bool { ret true; }
}
pub struct Res { id: i32 }
impl Res {
    pub fn open_res(id: i32) Res { ret Res { id: id }; }
    fn free(self: Res) void { println("free {self.id}"); }
}
"""

MAIN = "import std.io.println;\nimport shapes.{{Sq, Bx, Area, Res}};\nfn main() i32 {{ {body} ret 0; }}\n"

# name: (main body, expected output)
VALID = {
    "public_methods": ('const s = Sq.new(3); println("{s.open()} {Sq.made().open()}");', "7 19\n"),
    "generic_method": ('const s = Sq.new(3); const f = true; println("{s.shown(&f)}");', "10\n"),
    "trait_methods": ('const s = Sq.new(4); println("{s.area()}");', "16\n"),
    "generic_public": ('const b = Bx.wrap(5); println("{b.v}");', "5\n"),
    "free_hook_runs": ('const r = Res.open_res(7); println("made");', "made\nfree 7\n"),
}

# name: (main body, method named in the error)
REJECTED = {
    "instance_call": ("const s = Sq.new(3); const x = s.secret();", "Sq.secret"),
    "static_call": ("const s = Sq.make();", "Sq.make"),
    "generic_call": ("const b = Bx.wrap(5); const p = b.peek();", "Bx.peek"),
    "generic_method_call": ("const s = Sq.new(3); const f = true; const x = s.hidden(&f);", "Sq.hidden"),
    "explicit_free": ("const r = Res.open_res(1); r.free();", "Res.free"),
}


def project(root, name, body):
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n\n[build]\nentry="src/main.qz"\n')
    (path / "src/shapes.qz").write_text(SHAPES)
    (path / "src/main.qz").write_text(MAIN.format(body=body))
    return path


def run(qz, path):
    return subprocess.run([qz, "run", "--silent", "--no-incremental", "--no-color"], cwd=path, text=True,
                          capture_output=True, timeout=600)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    failures = []
    with tempfile.TemporaryDirectory(prefix="quazi-method-visibility-") as directory:
        root = Path(directory)
        for name, (body, expected) in VALID.items():
            result = run(qz, project(root, name, body))
            if result.returncode != 0 or result.stdout != expected:
                failures.append(f"{name}: expected {expected!r}, got {(result.stdout + result.stderr)[-400:]!r}")
        for name, (body, method) in REJECTED.items():
            result = run(qz, project(root, f"rejected_{name}", body))
            text = result.stdout + result.stderr
            message = f"method `{method}` is private to its file"
            if result.returncode == 0 or "error[S04]" not in text or message not in text:
                failures.append(f"{name}: expected S04 {message!r}, got {text[-400:]!r}")
    assert not failures, "\n".join(failures)
    print(f"PASS method visibility: {len(VALID)} programs call public, trait and hook methods across files, "
          f"{len(REJECTED)} private method calls rejected with S04")


if __name__ == "__main__":
    main()
