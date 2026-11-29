#!/usr/bin/env python3
"""Check the executable entry point: a program without `main` is reported
before linking with a clear message; a library or `-c` object needs none."""

import argparse
import subprocess
import tempfile
from pathlib import Path


def run(command, cwd):
    return subprocess.run(command, cwd=cwd, text=True, capture_output=True, timeout=600)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-entry-") as directory:
        root = Path(directory)
        app = root / "app"
        (app / "src").mkdir(parents=True)
        (app / "quazi.toml").write_text('[package]\nname="app"\n[build]\nentry="src/main.qz"\n')
        (app / "src/main.qz").write_text("pub fn helper() i32 { ret 1; }\n")
        built = run([qz, "build", "--no-progress", "--no-incremental"], app)
        assert built.returncode != 0, built.stdout + built.stderr
        text = built.stdout + built.stderr
        assert "the program has no `main` function" in text and "cannot resolve external symbol" not in text, text
        obj = run([qz, "build", "-c", "--no-progress", "--no-incremental", "-o", str(root / "app.o")], app)
        assert obj.returncode == 0, obj.stdout + obj.stderr
        lib = root / "lib"
        (lib / "src").mkdir(parents=True)
        (lib / "quazi.toml").write_text('[package]\nname="lib"\n\n[lib]\npath="src/lib.qz"\n')
        (lib / "src/lib.qz").write_text("pub fn helper() i32 { ret 1; }\n")
        library = run([qz, "build", "--no-progress", "--no-incremental", "-o", str(root / "lib.qzi")], lib)
        assert library.returncode == 0, library.stdout + library.stderr
    print("PASS entry point: missing `main` reported before linking; `-c` objects and libraries need none")


if __name__ == "__main__":
    main()
