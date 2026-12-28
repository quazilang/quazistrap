#!/usr/bin/env python3
"""Check module-qualified spellings of imported types: `lib.Type.function()`
calls infer generic impl parameters (also from the declared type), enum
variants work after a symbol import (`import lib.Shape;` then
`Shape.Circle`), and `lib.Shape.Circle` is rejected
with a diagnostic naming that remedy instead of a misleading export error.
A private function cannot be called through a module path from another file.
Functions re-exported with `pub import ./file.name;` by a directory gateway
(`utils/mod.qz`) or a plain module file can be imported and called through
that module in every import form."""

import argparse
import subprocess
import tempfile
from pathlib import Path

LIB = """pub enum Shape { Empty, Circle(i32), }
pub fn area(shape: Shape) i32 { ret match shape { Empty: 0, Circle(r): r * 3 }; }
pub struct Cell[T] { value: T, }
impl Cell[T] {
    pub fn new(value: T) Cell[T] { ret Cell.with(value); }
    pub fn with(value: T) Cell[T] { ret Cell { value: value }; }
    pub fn get(self: &Cell[T]) &T { ret &self.value; }
}
fn hidden() i32 { ret 7; }
pub fn shown() i32 { ret lib.hidden() - 7; }
"""

VALID = """import lib;
import lib.Shape;
fn main() i32 {
    const empty: lib.Shape = Shape.Empty;
    const circle: Shape = Shape.Circle(4);
    const cell = lib.Cell.new(30);
    const seen: i32 = match &empty { Shape.Empty: 1, Shape.Circle(_): 0 };
    ret lib.area(circle) + lib.area(empty) + *cell.get() + seen + lib.shown();
}
"""

# Type arguments are inferred through aliases and from the declared type of a
# module-qualified call, as for `Bag.conv(..)` (plan C20fu).
INFERENCE_LIB = """pub struct Bag[T] { v: T }
pub fn get[T: Copy](b: &Bag[T]) T { ret b.v; }
pub fn mk[T](v: T) Bag[T] { ret Bag { v: v }; }
impl Bag[T] {
    pub fn empty() Array[T] { ret Array.new(); }
    pub fn conv[U](u: U, v: T) Bag[T] { ret Bag { v: v }; }
}
"""
INFERENCE = """import lib;
type Floats = lib.Bag[f64];
fn first[T: Copy](b: lib.Bag[T]) T { ret lib.get(&b); }
fn main() i32 {
    const floats: Floats = lib.mk(2.5);
    const half: f64 = lib.get(&floats);
    const empty: Array[i64] = lib.Bag.empty();
    const wide: lib.Bag[i64] = lib.Bag.conv("q", 3000000000);
    ret (half * 2.0) as i32 + first(lib.mk(7)) + empty.len() as i32 + (wide.v / 100000000) as i32;
}
"""

INVALID = [
    ("import lib;\nfn main() i32 { const s: lib.Shape = lib.Shape.Empty; ret lib.area(s); }\n",
     "enum variants cannot be reached through a module path yet: add `import lib.Shape;` and write `Shape.Empty`"),
    ("import lib;\nfn main() i32 { ret lib.area(lib.Shape.Circle(2)); }\n",
     "add `import lib.Shape;` and write `Shape.Circle`"),
    ("import lib;\nfn main() i32 { ret lib.missing(); }\n",
     "'missing' is not exported by 'lib'"),
    # A private function stays private through a module path.
    ("import lib;\nfn main() i32 { ret lib.hidden(); }\n",
     "function `hidden` is private to its module"),
]


def project(root: Path, name: str, source: str, library: str = LIB) -> Path:
    path = root / name
    (path / "src").mkdir(parents=True)
    (path / "quazi.toml").write_text(f'[package]\nname="{name}"\n[build]\nentry="src/main.qz"\n')
    (path / "src/main.qz").write_text(source)
    (path / "src/lib.qz").write_text(library)
    return path


# `pub import` re-exports of functions (and a type) through a directory
# gateway and through a plain module file; each main must exit with 42.
REEXPORT_FILES = {
    "src/utils/helpers.qz": "pub fn format_name(x: i32) i32 { ret x + 1; }\npub struct Thing { v: i32 }\n",
    "src/utils/mod.qz": "pub import ./helpers.format_name;\npub import ./helpers.Thing;\n",
    "src/sub.qz": "pub fn f() i32 { ret 41; }\n",
    "src/math.qz": "pub import ./sub.f;\n",
}
REEXPORT_MAINS = [
    "import utils.format_name;\nfn main() i32 { ret format_name(41); }\n",
    "import utils;\nfn main() i32 { ret utils.format_name(41); }\n",
    "import utils.{format_name, Thing};\nfn main() i32 { const t = Thing { v: 1 }; ret format_name(40) + t.v; }\n",
    "import utils.format_name as named;\nfn main() i32 { ret named(41); }\n",
    "import math.f;\nfn main() i32 { ret f() + 1; }\n",
    "import math;\nfn main() i32 { ret math.f() + 1; }\n",
]


def check_reexports(qz, root):
    for index, main in enumerate(REEXPORT_MAINS):
        path = root / f"reexport{index}"
        for name, text in {**REEXPORT_FILES, "src/main.qz": main}.items():
            (path / name).parent.mkdir(parents=True, exist_ok=True)
            (path / name).write_text(text)
        (path / "quazi.toml").write_text('[package]\nname="r"\n[build]\nentry="src/main.qz"\n')
        result = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=path,
                                text=True, capture_output=True, timeout=600)
        assert result.returncode == 42, (main, result.returncode, result.stdout + result.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/debug/qz"))
    qz = str(parser.parse_args().qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-module-paths-") as directory:
        root = Path(directory)
        valid = project(root, "valid", VALID)
        result = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=valid,
                                text=True, capture_output=True, timeout=600)
        assert result.returncode == 43, (result.returncode, result.stdout + result.stderr)
        inferred = project(root, "inferred", INFERENCE, INFERENCE_LIB)
        result = subprocess.run([qz, "run", "--silent", "--no-incremental"], cwd=inferred,
                                text=True, capture_output=True, timeout=600)
        assert result.returncode == 42, (result.returncode, result.stdout + result.stderr)
        for index, (source, message) in enumerate(INVALID):
            invalid = project(root, f"invalid{index}", source)
            result = subprocess.run([qz, "check"], cwd=invalid,
                                    text=True, capture_output=True, timeout=600)
            output = result.stdout + result.stderr
            assert result.returncode != 0 and message in output, (source, output)
        check_reexports(qz, root)
    print(f"PASS module paths: qualified calls and imported variants run; {len(INVALID)} invalid uses "
          f"diagnosed; {len(REEXPORT_MAINS)} function re-export forms run")


if __name__ == "__main__":
    main()
