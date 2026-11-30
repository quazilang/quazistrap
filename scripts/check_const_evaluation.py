#!/usr/bin/env python3
"""Check compile-time evaluation of `const` (D-032).

Each case computes the same call as a module constant (evaluated by the
compiler), as a local constant (folded) and from `var` arguments (run time);
all three must print the same text. Module constants that cannot be known
are rejected with the reason; local ones silently stay runtime bindings. A
QZI library's computed `pub const` is read by a QZI-only consumer."""

import argparse
import subprocess
import tempfile
from pathlib import Path

FUNCTIONS = """
fn fib(n: i32) i32 { if n < 2 { ret n; } ret fib(n - 1) + fib(n - 2); }
fn sum_to(n: i64) i64 { var total: i64 = 0; for i : 0..=n { total += i; } ret total; }
fn wrap8(x: i32) u8 { ret x as u8; }
fn mixed(a: i64, b: i64) i64 { ret (a / b) * 1000 + a % b; }
fn shifts(x: u64) u64 { ret (x << 60) >> 7 ^ (x & 255); }
fn signed_shift(x: i64) i64 { ret x >> 2; }
fn power(base: i64, e: i64) i64 { ret base ** e; }
fn skip_odd(n: i32) i32 { var c: i32 = 0; for i : 0..n { i = i + 1; c++; } ret c; }
fn add_small(x: u8) u8 { var y: u8 = x; y += 5; ret y; }
fn wide(x: i64) i64 { ret x + (1 << 40); }
fn scale64(x: f64) f64 { ret x / 3.0 - 0.25; }
fn label(n: i32) str { ret match n { 0 => "zero", 1 => "one", _ => "many" }; }
fn greet(name: str) str { if name == "bob" { ret "hi bob!"; } ret name; }
fn runes(text: str) usize { ret text.len() * 100 + text.bytes_len(); }
fn classify(x: i32) i32 {
    var steps: i32 = 0;
    var n: i32 = x;
    for (n != 1) {
        if n % 2 == 0 { n = n / 2; } else { n = 3 * n + 1; }
        steps++;
    }
    ret steps;
}
fn first_even(limit: i32) i32 {
    for i : 1..limit {
        if i % 7 == 0 { ret i; }
        if i > 100 { break; }
    }
    ret -1;
}
"""

# (result type, call with literal arguments, the same call's argument types)
CASES = [
    ("i32", "fib", ["20"], ["i32"]),
    ("i64", "sum_to", ["1000"], ["i64"]),
    ("u8", "wrap8", ["300"], ["i32"]),
    ("i64", "mixed", ["-17", "5"], ["i64", "i64"]),
    ("u64", "shifts", ["11"], ["u64"]),
    ("i64", "signed_shift", ["-9"], ["i64"]),
    ("i64", "power", ["-3", "13"], ["i64", "i64"]),
    ("i64", "power", ["-2", "63"], ["i64", "i64"]),
    ("i64", "power", ["1", "9223372036854775807"], ["i64", "i64"]),
    ("i32", "skip_odd", ["11"], ["i32"]),
    ("u8", "add_small", ["250"], ["u8"]),
    ("i64", "wide", ["5000000000"], ["i64"]),
    ("f64", "scale64", ["10.0"], ["f64"]),
    ("str", "label", ["1"], ["i32"]),
    ("str", "greet", ['"bob"'], ["str"]),
    ("usize", "runes", ['"héllo"'], ["str"]),
    ("i32", "classify", ["27"], ["i32"]),
    ("i32", "first_even", ["50"], ["i32"]),
]

INVALID = {
    "io": ('import std.io;\nfn noisy() i32 { io.println("x"); ret 1; }\nconst N: i32 = noisy();',
           "formatting and I/O run only at run time"),
    "overflow": ("fn big(x: i32) i32 { ret x * 1000000; }\nconst N: i32 = big(5000);",
                 "attempt to multiply with overflow"),
    "zero": ("fn zero() i32 { ret 0; }\nfn div(x: i32) i32 { ret x / zero(); }\nconst N: i32 = div(1);",
             "attempt to divide by zero"),
    "steps": ("fn spin() i32 { var i: i32 = 0; for (true) { i = i + 0; } ret i; }\nconst N: i32 = spin();",
              "exceeded its step limit"),
    "depth": ("fn deep(n: i32) i32 { ret deep(n + 1); }\nconst N: i32 = deep(0);",
              "exceeded its call depth limit"),
    "cycle": ("fn id(x: i32) i32 { ret x; }\nconst A: i32 = id(B);\nconst N: i32 = id(A);\nconst B: i32 = N;",
              "constants that depend on each other"),
    "f32": ("fn add(a: f32, b: f32) f32 { ret a + b; }\nconst N: f32 = add(16777216.0, 1.0);",
            "`f32` arithmetic is not evaluated at compile time"),
    "unsafe": ("fn raw() i32 { var n: i32 = 0; unsafe { n = 1; } ret n; }\nconst N: i32 = raw();",
               "`unsafe` blocks are not evaluated at compile time"),
}


def run(command, cwd, ok=True):
    result = subprocess.run(command, cwd=cwd, text=True, capture_output=True, timeout=600)
    if ok:
        assert result.returncode == 0, f"{command!r}: {result.stdout}{result.stderr}"
    return result


def project(root, name, source, extra=""):
    directory = root / name
    (directory / "src").mkdir(parents=True)
    (directory / "quazi.toml").write_text(
        f'[package]\nname="{name}"\n{extra}\n[build]\nentry="src/main.qz"\n')
    (directory / "src/main.qz").write_text(source)
    return directory


def equivalence(qz, root):
    lines = ["import std.io;", FUNCTIONS]
    body = []
    for index, (result, function, args, arg_types) in enumerate(CASES):
        call = f"{function}({', '.join(args)})"
        lines.append(f"const M{index}: {result} = {call};")
        body.append(f"    const l{index}: {result} = {call};")
        names = []
        for position, (arg, ty) in enumerate(zip(args, arg_types)):
            names.append(f"v{index}_{position}")
            body.append(f"    var v{index}_{position}: {ty} = {arg};")
        body.append(f"    const r{index}: {result} = {function}({', '.join(names)});")
        body.append(f'    io.println("{{M{index}}}|{{l{index}}}|{{r{index}}}");')
    source = "\n".join(lines) + "\nfn main() i32 {\n" + "\n".join(body) + "\n    ret 0;\n}\n"
    app = project(root, "equivalence", source)
    output = run([qz, "run", "--silent", "--no-incremental"], app).stdout.splitlines()
    assert len(output) == len(CASES), output
    for (result, function, args, _), line in zip(CASES, output):
        module, local, runtime = line.split("|")
        assert module == local == runtime, f"{function}({', '.join(args)}): {line}"
    warnings = run([qz, "check"], app).stdout
    assert "dead function" not in warnings, warnings
    print(f"PASS const evaluation: {len(CASES)} calls agree as module const, local const and run time")


def rejected(qz, root):
    for name, (source, message) in INVALID.items():
        app = project(root, f"invalid_{name}", source + "\nfn main() i32 { ret N; }\n")
        result = run([qz, "check"], app, ok=False)
        text = result.stdout + result.stderr
        assert result.returncode != 0 and "must be known at compile time" in text and message in text, (
            name, text)
    print(f"PASS const evaluation: {len(INVALID)} module constants rejected with their reason")


def fallback(qz, root):
    source = """import std.io;
fn noisy(x: i32) i32 { io.println("noisy {x}"); ret x; }
fn twice(x: i32) i32 { ret x * 2; }
fn big(x: i32) i32 { ret x * 1000000; }
fn main() i32 {
    const a = noisy(3);
    const b = twice(a);
    io.println("{a} {b}");
    const c = big(5000);
    io.println("unreachable {c}");
    ret 0;
}
"""
    app = project(root, "fallback", source)
    result = run([qz, "run", "--silent", "--no-incremental"], app, ok=False)
    assert result.stdout.startswith("noisy 3\n3 6\n"), result.stdout + result.stderr
    assert result.returncode == 101 and "attempt to multiply with overflow" in result.stdout + result.stderr, (
        result.returncode, result.stdout + result.stderr)
    print("PASS const evaluation: local constants with effects or panics run at run time")


def library(qz, root):
    lib = root / "constlib"
    (lib / "src").mkdir(parents=True)
    (lib / "quazi.toml").write_text('[package]\nname="constlib"\n\n[lib]\npath="src/lib.qz"\n')
    (lib / "src/lib.qz").write_text(
        "fn mix(a: i32, b: i32) i32 { ret a * 31 + b; }\n"
        'pub const KEY: i32 = mix(mix(1, 2), 3);\npub const NAME: str = tag("lib");\n'
        'pub const ODD: str = tag("a\\x01{{b}}\\"q\\"\\\\");\npub const NEG: i64 = 0 - mix(5, 5) * 1000000;\n'
        'fn tag(text: str) String { ret "<" + text + ">"; }\n')
    artifact = root / "constlib.qzi"
    run([qz, "build", "--silent", "--no-incremental", "-o", str(artifact)], lib)
    consumer = project(
        root, "consumer",
        "import std.io.println;\nimport constlib;\n"
        'fn main() i32 { const odd: str = constlib.ODD; println("{} {} {} {}", constlib.KEY, constlib.NAME, odd.bytes_len(), constlib.NEG); ret 0; }\n',
        f'\n[dependencies]\nconstlib = {{ path = "{artifact}", type = "qzi" }}\n')
    output = run([qz, "run", "--silent", "--no-incremental"], consumer).stdout
    assert output == "1026 <lib> 11 -160000000\n", output
    print("PASS const evaluation: a QZI library's computed pub consts read by a QZI-only consumer")


ARRAY_LENGTHS = """import std.io;
const SIZE: usize = 4;
const BLOCK: usize = round_up(SIZE * 2 + 1);
fn round_up(n: usize) usize { var p: usize = 1; for (p < n) { p = p * 2; } ret p; }
struct Buffer { data: [u8; BLOCK], used: usize }
fn sum(values: [i64; SIZE]) i64 { var t: i64 = 0; for i : 0..SIZE { t += values[i]; } ret t; }
fn main() i32 {
    var a: [i64; SIZE] = [1, 2, 3, 4];
    var b = Buffer { data: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7], used: 0 };
    var c: [i32; SIZE + 1] = [5, 6, 7, 8, 9];
    io.println("{} {} {} {} {}", sum(a), b.data.len(), b.data[15], c.len(), c[4]);
    ret 0;
}
"""

ARRAY_LENGTH_ERRORS = {
    "effect": ('import std.io;\nfn noisy() usize { io.println("x"); ret 2; }\nfn main() i32 { var a: [i32; noisy()] = [1, 2]; ret 0; }\n',
               "the array length must be known at compile time"),
    "local": ("fn main() i32 { const n: usize = 2; var a: [i32; n] = [1, 2]; ret 0; }\n",
              "not local ones"),
    "negative": ("fn main() i32 { var a: [i32; 0 - 1] = []; ret 0; }\n", "does not fit in `usize`"),
    # A length at or above 2^63 keeps its value (it used to become 1).
    "huge": ("const H: usize = 9223372036854775808;\nfn main() i32 { var a: [u8; H] = [7]; ret 0; }\n",
             "declared [u8; 9223372036854775808]"),
    # The reason a constant the length reads failed is reported.
    "failed": ("const N: usize = d(10);\nfn d(n: usize) usize { if n == 0 { ret 1 / n; } ret d(n - 1); }\n"
               "fn main() i32 { var b: [i32; N] = []; ret 0; }\n", "attempt to divide by zero"),
}


CONST_PATTERNS = """import std.io;
import limits;
import limits.MIN;
const LIMIT: i32 = 10;
const NEG: i32 = 0 - 5;
const NAME: str = "bob";
const BIG: u64 = squared(LIMIT);
fn squared(x: i32) u64 { ret (x * x) as u64; }
fn classify(x: i32) i32 { ret match x { LIMIT => 1, NEG => 2, limits.MAX => 3, MIN => 4, _ => 0 }; }
fn greet(n: str) i32 { ret match n { NAME => 7, _ => 0 }; }
fn big(v: u64) bool { ret match v { BIG => true, _ => false }; }
fn main() i32 {
    const folded = classify(-5);
    var values: [i32; 5] = [10, -5, 9, 1, 3];
    for i : 0..5 { io.print("{classify(values[i])} "); }
    var who: str = "bob";
    var hundred: u64 = 100;
    io.println("{folded} {greet(who)} {big(hundred)}");
    ret 0;
}
"""


def const_patterns(qz, root):
    """Named module constants (also `module.CONST` and imported) as match patterns."""
    app = project(root, "const_patterns", CONST_PATTERNS)
    (app / "src/limits.qz").write_text("pub const MAX: i32 = 9;\npub const MIN: i32 = 1;\n")
    output = run([qz, "run", "--silent", "--no-incremental"], app).stdout
    assert output == "1 2 3 4 0 2 7 true\n", output
    bad = project(root, "const_pattern_type", 'const NAME: str = "x";\nfn f(x: i32) i32 { ret match x { NAME => 1, _ => 0 }; }\nfn main() i32 { ret f(1); }\n')
    result = run([qz, "check"], bad, ok=False)
    assert result.returncode != 0 and "incompatible with the scrutinee type" in result.stdout + result.stderr, result.stdout
    # An integer constant must be a value of the scrutinee's type.
    narrow = project(root, "const_pattern_range", "const BIG: i64 = 5000000000;\nconst P: u8 = 200;\n"
                     "fn f(x: i32) i32 { ret match x { BIG => 1, _ => 0 }; }\n"
                     "fn g(x: i8) i32 { ret match x { P => 1, _ => 0 }; }\nfn main() i32 { ret f(1) + g(1); }\n")
    result = run([qz, "check"], narrow, ok=False)
    text = result.stdout + result.stderr
    assert "`BIG` = 5000000000 is out of range for `i32`" in text and "`P` = 200 is out of range for `i8`" in text, text
    # A private constant of another module cannot be named by a pattern.
    private = project(root, "const_pattern_private", "import limits;\n"
                      "fn f(x: usize) i32 { ret match x { limits.HIDDEN => 1, _ => 0 }; }\nfn main() i32 { ret f(3); }\n")
    (private / "src/limits.qz").write_text("const HIDDEN: usize = 3;\n")
    result = run([qz, "check"], private, ok=False)
    assert "const `HIDDEN` is private to its module" in result.stdout + result.stderr, result.stdout
    # A local binding shadows a constant also with an upper-case name.
    shadow = project(root, "const_pattern_shadow", "import std.io;\nconst A: i32 = 1;\n"
                     "fn f(x: i32, A: i32) i32 { ret match x { A => A * 100, _ => 0 }; }\n"
                     "fn g(x: i32) i32 { ret match x { A => 7, _ => 0 }; }\n"
                     'fn main() i32 { io.println("{f(5, 9)} {g(1)} {g(2)}"); ret 0; }\n')
    output = run([qz, "run", "--silent", "--no-incremental"], shadow).stdout
    assert output == "500 7 0\n", output
    print("PASS const evaluation: named constants as match patterns (local, qualified, imported, computed, negative, str)")


def array_lengths(qz, root):
    """D-033: constant expressions, including computed constants, as lengths."""
    app = project(root, "array_lengths", ARRAY_LENGTHS)
    output = run([qz, "run", "--silent", "--no-incremental"], app).stdout
    assert output == "10 16 7 5 9\n", output
    for name, (source, message) in ARRAY_LENGTH_ERRORS.items():
        bad = project(root, f"array_length_{name}", source)
        result = run([qz, "check"], bad, ok=False)
        text = result.stdout + result.stderr
        assert result.returncode != 0 and message in text, (name, text)
    print(f"PASS const evaluation: array lengths from constants and calls; {len(ARRAY_LENGTH_ERRORS)} invalid lengths rejected")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/release/qz"))
    qz = str(parser.parse_args().qz.resolve())
    with tempfile.TemporaryDirectory(prefix="quazi-const-eval-") as directory:
        root = Path(directory)
        equivalence(qz, root)
        rejected(qz, root)
        fallback(qz, root)
        library(qz, root)
        array_lengths(qz, root)
        const_patterns(qz, root)


if __name__ == "__main__":
    main()
