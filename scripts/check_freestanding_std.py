#!/usr/bin/env python3
"""Check a freestanding x86_64-none image built with `std = true`.

The prelude (String, Array, Option, formatting, panics) compiles for
x86_64-none. The image supplies `malloc`/`free`/`realloc`/`calloc` and the
console/shutdown functions `write`/`read`/`exit`; Quazi emits no system call.
The test image forwards them to Linux so it can run as a static executable.
Intrinsics that need an operating system are compile errors."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

MANIFEST = """[package]
name = "bare"
version = "0.1.0"
out_dir = "build"
std = true
crash_handler = false
mangling = false

[build]
entry = "src/main.qz"

[asm]
sources = ["src/entry.S"]

[target.x86_64-none.link]
linker = "auto"
script = "linker.ld"
libc = false
"""

LINKER = """OUTPUT_FORMAT(elf64-x86-64)
ENTRY(_start)
SECTIONS
{
    . = 0x400000;
    .text : ALIGN(0x1000) { KEEP(*(.text.boot)) *(.text .text.*) }
    .rodata : ALIGN(0x1000) { *(.rodata .rodata.*) }
    .data : ALIGN(0x1000) { *(.data .data.*) }
    .bss (NOLOAD) : ALIGN(0x1000) { *(COMMON) *(.bss .bss.*) }
    /DISCARD/ : { *(.note.GNU-stack) *(.eh_frame .eh_frame.*) }
}
"""

ENTRY = """/* Test harness: a freestanding image that a Linux kernel can run directly
 * (static ET_EXEC, no interpreter). It supplies the C allocator symbols the
 * std = true runtime imports on x86_64-none, then exits with main's result. */
.section .text.boot, "ax", @progbits
.global _start
_start:
    lea stack_top(%rip), %rsp
    andq $-16, %rsp
    xor %rbp, %rbp
    call main
    movl %eax, %edi
    movl $60, %eax
    syscall

/* write(fd, buf, len) and exit(code): the image's console and shutdown;
 * here they forward to Linux so the test can observe them. */
.global write
write:
    mov $1, %eax
    syscall
    ret
.global exit
exit:
    mov $60, %eax
    syscall

/* malloc(size): 16-byte aligned bump allocation; free is a no-op. */
.global malloc
malloc:
    lea heap_next(%rip), %rcx
    mov (%rcx), %rax
    test %rax, %rax
    jnz 1f
    lea heap(%rip), %rax
1:  add $15, %rdi
    and $-16, %rdi
    lea (%rax,%rdi), %rdx
    mov %rdx, (%rcx)
    ret
.global free
free:
    ret
.global realloc
realloc:
    push %rdi
    push %rsi
    mov %rsi, %rdi
    sub $8, %rsp
    call malloc
    add $8, %rsp
    pop %rdx           /* size */
    pop %rsi           /* old */
    test %rsi, %rsi
    jz 2f
    mov %rax, %rdi
    mov %rdx, %rcx
    rep movsb
2:  ret
.global calloc
calloc:
    imul %rsi, %rdi
    push %rdi
    call malloc
    pop %rcx
    mov %rax, %rdx
    mov %rax, %rdi
    xor %eax, %eax
    rep stosb
    mov %rdx, %rax
    ret

.section .bss, "aw", @nobits
.balign 16
heap_next: .skip 8
.balign 16
heap: .skip 1048576
stack_bottom: .skip 65536
stack_top:
.section .note.GNU-stack, "", @progbits
"""

WORKS = """fn find(values: &Array[i32], wanted: i32) Option[usize] {
    for index, value: values {
        if value == wanted { ret Some(index); }
    }
    None
}

fn main() i32 {
    var values: Array[i32] = Array.new();
    values.push(4);
    values.push(42);
    var text = String.new();
    text.push_str("value");
    const shown = "{text}={values.len()}";
    if shown.len() != 7 { ret 2; }
    match find(&values, 42) {
        Some(index): values[index],
        None: 1,
    }
}
"""

PANICS = """fn main() i32 {
    const values: [i32; 2] = [1, 2];
    const count: usize = values.len();
    if count == 2 { panic("bad count {}", count); }
    0
}
"""


# std = false: a page allocator returning payload enums from a loop through
# an exclusive receiver (a kernel PMM shape), and byte reads of `str` through
# the allocation-free intrinsic.
BARE_ENUMS = """@intrinsic("quazi.str.byte_at")
unsafe fn byte_at(text: str, index: usize) u8;

enum Page {
    Found(u64),
    Exhausted,
}

enum Report {
    Valid(Summary),
    Invalid(str),
}

struct Summary { a: u64, b: u64, c: u64 }

struct Pmm { free_pages: u64, next_page: u64, bits: u64 }

impl Pmm {
    fn allocate_above(self: &Pmm!, minimum: u64) Page {
        if self.free_pages == 0 || minimum >= 4096 {
            ret Page.Exhausted;
        }
        var page = self.next_page;
        const advance = minimum / 64 <= self.next_page;
        unsafe {
            for (page < 64) {
                if (self.bits >> page) & 1 == 0 {
                    self.bits = self.bits | ((1 as u64) << page);
                    self.free_pages -= 1;
                    if advance { self.next_page = page + 1; }
                    ret Page.Found(page * 4096);
                }
                page += 1;
            }
        }
        Page.Exhausted
    }
}

fn summarize(ok: bool) Report {
    if !ok { ret Report.Invalid("nope"); }
    Report.Valid(Summary { a: 1, b: 2, c: 3 })
}

fn main() i32 {
    var pmm = Pmm { free_pages: 3, next_page: 0, bits: 5 };
    var total: u64 = 0;
    var count: u64 = 0;
    for (count < 5) {
        total = total + match pmm.allocate_above(0) {
            Page.Found(address): address / 4096 + 1,
            Page.Exhausted: 100,
        };
        count += 1;
    }
    total = total + match summarize(true) {
        Report.Valid(s): s.a + s.b * 10 + s.c * 100,
        Report.Invalid(t): t.len() as u64,
    };
    total = total + match summarize(false) {
        Report.Valid(s): s.a,
        Report.Invalid(t): t.len() as u64 * 1000,
    };
    const text: str = "serial";
    var i: usize = 0;
    for i < text.len() {
        unsafe { total = total + byte_at(text, i) as u64; }
        i = i + 1;
    }
    (total % 241) as i32
}
"""
# 211 (pages 1, 3, 4 then two exhaustions) + 321 + 4000 + bytes("serial")
BARE_ENUMS_STATUS = (211 + 321 + 4000 + sum(b"serial")) % 241


def project(root, source, std=True):
    shutil.rmtree(root, ignore_errors=True)
    (root / "src").mkdir(parents=True)
    (root / "quazi.toml").write_text(MANIFEST if std else MANIFEST.replace("std = true", "std = false"))
    (root / "linker.ld").write_text(LINKER)
    (root / "src/entry.S").write_text(ENTRY)
    (root / "src/main.qz").write_text(source)


def build(qz, root, *extra):
    return subprocess.run([qz, "build", "--target", "x86_64-none", "--no-incremental",
                           "--no-color", "--silent", *extra], cwd=root, text=True,
                          capture_output=True, timeout=600)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qz", type=Path, default=Path("target/debug/qz"))
    qz = str(parser.parse_args().qz.resolve())
    if not (shutil.which("ld.lld") or shutil.which("ld")):
        print("SKIP freestanding std: no GNU ld or ld.lld")
        return
    with tempfile.TemporaryDirectory(prefix="quazi-freestanding-std-") as directory:
        root = Path(directory) / "bare"
        project(root, WORKS)
        result = build(qz, root)
        assert result.returncode == 0, result.stdout + result.stderr
        run = subprocess.run([str(root / "build/bare")], capture_output=True, timeout=60)
        assert run.returncode == 42, (run.returncode, run.stdout, run.stderr)

        obj = root / "bare.o"
        result = build(qz, root, "-c", "-o", str(obj))
        assert result.returncode == 0, result.stdout + result.stderr
        undefined = set(subprocess.run(["nm", "-u", str(obj)], text=True, capture_output=True,
                                       timeout=60).stdout.split()) - {"U"}
        assert undefined <= {"malloc", "free", "realloc", "calloc", "write", "read", "exit"}, undefined
        disassembly = subprocess.run(["objdump", "-d", str(obj)], text=True,
                                     capture_output=True, timeout=60).stdout
        assert "syscall" not in disassembly, "x86_64-none code must not use Linux system calls"

        project(root, PANICS)
        result = build(qz, root)
        assert result.returncode == 0, result.stdout + result.stderr
        run = subprocess.run([str(root / "build/bare")], text=True, capture_output=True,
                             timeout=60)
        assert run.returncode == 101 and "panicked at 'bad count 2'" in run.stderr, (
            run.returncode, run.stderr)
        project(root, BARE_ENUMS, std=False)
        result = build(qz, root)
        assert result.returncode == 0, result.stdout + result.stderr
        run = subprocess.run([str(root / "build/bare")], capture_output=True, timeout=60)
        assert run.returncode == BARE_ENUMS_STATUS, (run.returncode, BARE_ENUMS_STATUS)
    print("PASS freestanding std: std = false payload enums from an exclusive-receiver loop; "
          "prelude collections, formatting and panics on x86_64-none "
          "through image-supplied allocator/write/exit; no system calls")


if __name__ == "__main__":
    main()
