# Isolated panics: no double free on threads, no leaks in qoroutines

Date: 2026-12-13

Audience: Quazi users and runtime maintainers
([D-041](../decisions/isolated-panic-cleanup.md)).

- **Double free (soundness).** A panic inside a closure started by
  `thread.spawn` freed the user closure and the runner closure twice: the
  cleanup pads of the abandoned frames destroy them since D-041, and std's
  `__thread_entry` still freed them afterwards. With libc's allocator the
  process aborted (`free(): double free detected`); with the built-in
  allocator the heap was silently corrupted. std `thread.qz` no longer frees
  them.
- **Leaks.** A panicking qoroutine (`qo f(..)`) leaked both closure
  environments (the unwinding bound lies inside the runtime's `__qo_run`, so
  no pad destroys them); `__qo_abandon_on_panic` now destroys them as
  closures (their drop glue runs for captures not moved out yet). Every
  isolated panic also leaked the heap string of the reported line number; the
  report now writes the number without allocating.

Known gap (plan C23): values already produced for a pending call (a
temporary argument, a capture the closure body loaded) leak when a later
argument panics.

Remaining by design: the qoroutine runtime keeps its worker threads, their
alternate signal stacks and the stack arena for the whole process.

Compatibility: none (memory behavior only).

Regressions: `scripts/check_isolated_cleanup.py --valgrind VALGRIND` runs
every case with libc under memcheck (only the process-lifetime runtime
allocations are suppressed); new case `qo_owned_argument`.
