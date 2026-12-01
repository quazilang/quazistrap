#!/usr/bin/env python3
"""Check that destructors of owning types nested only as type arguments are
generated: `Option[Array[String]]`, `Result[Array[String], String]`,
`Array[Option[Array[String]]]` and `Channel[Option[Array[String]]]` need
`Array.free<String>` although no `Array[String]` method is called directly
(the built-in `Option`/`Result` payloads are their type arguments, and a
generic owner's `free` destroys values of its type arguments)."""

import argparse
import subprocess
import tempfile
from pathlib import Path

CASES = {
    "option": ("fn main() i32 { var o: Option[Array[String]] = None; ret 0; }\n", ""),
    "result": ('fn main() i32 { var r: Result[Array[String], String] = Err(String.from("e")); ret 0; }\n', ""),
    "array": ("fn main() i32 { var a: Array[Option[Array[String]]] = Array.new(); ret 0; }\n", ""),
    "channel_unused": ("fn main() i32 { const ch: Channel[Option[Array[String]]] = Channel.new(1); ret 0; }\n", ""),
    "channel": ("""import std.io;
fn main() i32 {
    const ch: Channel[Option[Array[String]]] = Channel.new(2);
    var inner: Array[String] = Array.new();
    inner.push(String.from("x"));
    ch.send(Some(inner));
    ch.send(None);
    const first = ch.receive();
    io.println("{first.is_some()}");
    ret 0;
}
""", "true\n"),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    failures = []
    with tempfile.TemporaryDirectory(prefix="quazi-nested-destructors-") as directory:
        for name, (source, expected) in CASES.items():
            path = Path(directory) / f"{name}.qz"
            path.write_text(source)
            result = subprocess.run([qz, "run", "--silent", "--no-incremental", str(path)], cwd=directory,
                                    capture_output=True, text=True, timeout=600)
            if result.returncode != 0 or result.stdout != expected:
                failures.append(f"{name}: exit {result.returncode}, {result.stdout!r} {result.stderr[-300:]}")
    assert not failures, "\n".join(failures)
    print(f"PASS nested destructors: {len(CASES)} programs build and run")


if __name__ == "__main__":
    main()
