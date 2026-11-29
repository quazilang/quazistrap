#!/usr/bin/env python3
"""Check `qz fmt`: canonical layout of a messy file, `--check` exit codes,
lexical errors left untouched, and idempotent formatting of the prelude and
every example that keeps each example's `qz check` result."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

MESSY = """import std.io;
// greeting


fn  main()i32{
var name:str=\"Quazi\";
  if name.bytes_len()>3{io.println(\"long {name}\");}
    for i : 0..3{
io.println(\"{i}\");
    }

ret 0;
}
"""

CANONICAL = """import std.io;

// greeting

fn main() i32 {
    var name: str = \"Quazi\";
    if name.bytes_len() > 3 {
        io.println(\"long {name}\");
    }
    for i : 0..3 {
        io.println(\"{i}\");
    }

    ret 0;
}
"""


def run(command, cwd, env=None):
    return subprocess.run(command, cwd=cwd, text=True, capture_output=True, timeout=600, env=env)


def project(root, name, source):
    directory = root / name
    (directory / "src").mkdir(parents=True)
    (directory / "quazi.toml").write_text(f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n')
    (directory / "src/main.qz").write_text(source)
    return directory


ONE_LINE = 'import std.io; fn main() { io.println("Hello, World!"); }\n'
ONE_LINE_CANONICAL = 'import std.io;\n\nfn main() {\n    io.println("Hello, World!");\n}\n'


def layout(qz, root):
    app = project(root, "messy", MESSY)
    check = run([qz, "fmt", "--check"], app)
    assert check.returncode == 1 and "would reformat" in check.stdout, check.stdout + check.stderr
    assert (app / "src/main.qz").read_text() == MESSY, "--check must not write"
    formatted = run([qz, "fmt"], app)
    assert formatted.returncode == 0 and "formatted 1 file" in formatted.stdout, formatted.stdout
    assert (app / "src/main.qz").read_text() == CANONICAL, (app / "src/main.qz").read_text()
    again = run([qz, "fmt", "--check"], app)
    assert again.returncode == 0 and "all files are formatted" in again.stdout, again.stdout
    output = run([qz, "run", "--silent", "--no-incremental"], app)
    assert output.returncode == 0 and output.stdout == "long Quazi\n0\n1\n2\n", output.stdout + output.stderr

    one_line = root / "one_line.qz"
    one_line.write_text(ONE_LINE)
    assert run([qz, "fmt", str(one_line)], root).returncode == 0
    assert one_line.read_text() == ONE_LINE_CANONICAL, one_line.read_text()

    broken = root / "broken.qz"
    broken.write_text('fn main() i32 { const s = "unterminated; ret 0; }\n')
    result = run([qz, "fmt", str(broken)], root)
    assert result.returncode != 0 and "unterminated" in result.stderr, result.stdout + result.stderr
    assert broken.read_text() == 'fn main() i32 { const s = "unterminated; ret 0; }\n'
    print("PASS formatter: canonical layout (one statement per line), --check exit codes, lexical errors left unchanged")


def corpus(qz, root):
    copy = root / "corpus"
    shutil.copytree(ROOT / "prelude", copy / "prelude")
    shutil.copytree(ROOT / "examples", copy / "examples", ignore=shutil.ignore_patterns("build", "target"))
    files = sorted(str(path) for path in copy.rglob("*.qz"))
    first = run([qz, "fmt", *files], copy)
    assert first.returncode == 0, first.stdout + first.stderr
    second = run([qz, "fmt", "--check", *files], copy)
    assert second.returncode == 0, "not idempotent:\n" + second.stdout
    env = dict(__import__("os").environ, QUAZI_PRELUDE_ROOT=str(copy / "prelude"))
    checked = 0
    for example in sorted((copy / "examples").iterdir()):
        if not (example / "quazi.toml").exists():
            continue
        original = run([qz, "check"], ROOT / "examples" / example.name)
        formatted = run([qz, "check"], example, env)
        assert original.returncode == formatted.returncode, (example.name, formatted.stdout + formatted.stderr)
        checked += 1
    print(f"PASS formatter: {len(files)} prelude/example files idempotent; {checked} examples check the same")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-fmt-") as directory:
        root = Path(directory)
        layout(qz, root)
        corpus(qz, root)


if __name__ == "__main__":
    main()
