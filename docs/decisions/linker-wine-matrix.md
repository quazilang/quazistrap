# D-040: the linker matrix's Windows column runs under Wine

Decided 2026-12-01 by the maintainer: native Windows is not required to
complete the built-in linker. The final validation matrix is Linux native,
Windows executables under Wine and NetBSD 11.1
(`scripts/check_linker_matrix.py --wine ... --netbsd-run ...`), all of which
pass. The built-in linker plan item is complete (9/9).
