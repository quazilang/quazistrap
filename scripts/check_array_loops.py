#!/usr/bin/env python3
"""Check `for` over prelude Array[T]: `for value : array` and
`for index, value : array` (index first), copyable elements read in place,
owning elements (String) moved out one by one with `continue`, `break` and
moves into another array, borrowed arrays through a reference parameter (also two-slot `str`
elements),
`for index, value` over a has_next/next iterator, a generic iterator only
a loop calls, and inclusive `a..=b`
ranges (including one ending at the type's maximum). Peak memory must not
grow with the iteration count (no leak, no double free). Native and QZI."""

import argparse
import resource
import subprocess
import tempfile
from pathlib import Path

PROGRAM = """import std.io.println;
struct Countdown { left: i32 }
impl Countdown {
    fn has_next(self: &Countdown) bool { ret self.left > 0; }
    fn next(self: &Countdown!) Option[i32] { self.left = self.left - 1; Some(self.left) }
}
// A generic iterator only a `for` loop calls (plan C20bm), also from a
// generic function.
struct Step[T] { items: Array[T], at: usize }
impl Step[T] {
    fn has_next(self: &Step[T]!) bool { ret self.at < self.items.len(); }
    fn next(self: &Step[T]!) Option[T] { if self.at >= self.items.len() { ret None; } const v = self.items[self.at]; self.at += 1; ret Some(v); }
}
fn count_steps[T](steps: Step[T]) usize { var it = steps; var n: usize = 0; for x : it { n += 1; } ret n; }
// An iterator through a reference parameter (plan C20cr: ran no iterations).
fn drain(c: &Countdown!) i32 { var total: i32 = 0; for v : c { total = total + v + 1; } total }
// An iterator replaced in place through a field reference (`&h.it!`).
struct SwapIter { tag: String, n: i32 }
impl SwapIter {
    fn has_next(self: &SwapIter!) bool { ret self.n < 2; }
    fn next(self: &SwapIter!) Option[i32] {
        const k = self.n + 1;
        *self = SwapIter { tag: String.from("replaced-iterator-storage-32-bytes"), n: k };
        ret Some(k);
    }
}
struct SwapHolder { it: SwapIter }
fn sum(values: &Array[i32]) i32 {
    var total: i32 = 0;
    for value : values { total = total + value; }
    total
}
// Two-slot `str` elements through a reference (element block copy).
fn letters(words: &Array[str]) i32 {
    var total: i32 = 0;
    for word : words { total = total + word.len() as i32; }
    for index, word : words { total = total + index as i32; }
    total
}
fn round(n: usize) usize {
    var names: Array[String] = Array.new();
    var i: usize = 0;
    for (i < 8) { names.push(String.from("abcdefghijklmnopqrstuvwxyz0123456789")); i++; }
    var kept: Array[String] = Array.new();
    var total: usize = 0;
    for index, name : names {
        if (index == 1) { continue; }
        if (index == 6 && n % 2 == 0) { break; }
        if (index % 3 == 0) { kept.push(name); continue; }
        total = total + name.len();
    }
    ret total + kept.len();
}
fn main() i32 {
    var values: Array[i32] = Array.new();
    values.push(10);
    values.push(20);
    println("{}", sum(&values));
    var words: Array[str] = Array.new();
    words.push("ab");
    words.push("cde");
    var local: i32 = 0;
    for word : &words { local = local + word.len() as i32; }
    println("{} {}", letters(&words), local);
    for index, value : values { println("{} {}", index, value); }
    const fixed = [7, 8];
    for index, value : fixed { println("{} {}", index, value); }
    for index, value : Countdown { left: 2 } { println("{} {}", index, value); }
    // Inclusive ranges stop at their last value, even at the type's maximum.
    var through: i32 = 0;
    for i : 1..=5 { through = through + i; }
    var top: i32 = 0;
    for b : (125 as i8)..=(127 as i8) { top = top + 1; }
    var odd: i32 = 0;
    for k : 0..=10 { if k % 2 == 0 { continue; } if k > 7 { break; } odd = odd + k; }
    for e : 5..=4 { odd = odd + 100; }
    println("{} {} {}", through, top, odd);
    var raw: Array[i32] = Array.new();
    raw.push(4);
    raw.push(5);
    var stepped: i32 = 0;
    for v : Step { items: raw, at: 0 } { stepped = stepped + v; }
    var more: Array[u8] = Array.new();
    more.push(1 as u8);
    var down = Countdown { left: 3 };
    var holder = SwapHolder { it: SwapIter { tag: String.from("initial-iterator-storage-32-bytes!"), n: 0 } };
    var swapped: i32 = 0;
    for k : &holder.it! { swapped = swapped + k; }
    println("{} {} {} {} {}", stepped, count_steps(Step { items: more, at: 0 }), drain(&down!), swapped, holder.it.n);
    var n: usize = 0;
    var checksum: usize = 0;
    for (n < ROUNDS) { checksum = checksum + round(n); n++; }
    println("{}", checksum / ROUNDS);
    0
}
"""
EXPECTED = "30\n6 5\n0 10\n1 20\n0 7\n1 8\n0 1\n1 0\n15 3 16\n9 1 6 3 2\n"


def run(command, root):
    result = subprocess.run(command, cwd=root, text=True, capture_output=True, timeout=300)
    assert result.returncode == 0, f"{command!r}: {result.stdout}{result.stderr}"
    return result.stdout


def build(qz, root, rounds, qzi):
    (root / "src/main.qz").write_text(PROGRAM.replace("ROUNDS", str(rounds)))
    common = ["--no-incremental", "--no-color", "--no-unicode", "--silent"]
    binary = root / f"program-{rounds}-{'qzi' if qzi else 'native'}"
    if qzi:
        run([str(qz), "build", *common, "-i", "-o", str(root / "program.qzi")], root)
        run([str(qz), "build", str(root / "program.qzi"), *common, "-o", str(binary)], root)
    else:
        run([str(qz), "build", *common, "-o", str(binary)], root)
    return binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/debug/qz"))
    args = parser.parse_args()
    qz = args.qz.resolve()
    with tempfile.TemporaryDirectory(prefix="quazi-array-loops-") as directory:
        root = Path(directory)
        (root / "src").mkdir()
        (root / "quazi.toml").write_text('[package]\nname="array_loops"\n[build]\nentry="src/main.qz"\n')
        for qzi in (False, True):
            small = build(qz, root, 1000, qzi)
            output = run([str(small)], root)
            assert output.startswith(EXPECTED), output
            # Separate processes: compare their own peaks.
            peaks = []
            for rounds in (20000, 200000):
                binary = build(qz, root, rounds, qzi)
                probe = subprocess.run(
                    ["python3", "-c",
                     "import resource,subprocess,sys;"
                     "r=subprocess.run([sys.argv[1]],capture_output=True);"
                     "print(r.returncode, resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)",
                     str(binary)],
                    text=True, capture_output=True, timeout=300)
                code, peak = probe.stdout.split()
                assert code == "0", probe.stdout
                peaks.append(int(peak))
            assert peaks[1] < peaks[0] + 2048, f"memory grows with iterations: {peaks}"
    print("PASS array loops: value/index-value over Array, arrays and iterators; owning elements moved without leaks; native and QZI")


if __name__ == "__main__":
    main()
