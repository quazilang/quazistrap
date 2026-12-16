# 2026-12-15: Pending array and closure operands destroyed on a panic

When a later operand of a call panicked (an isolated panic, D-041), some
earlier operands were not destroyed (plan C37):

- an array assigned to a local and then passed (`x = [..]; wa(x, boom())`):
  only its first element was destroyed. The argument's register block
  reused the registers of an element owner of the earlier array literal,
  and the cleanup pad reused that element's node. Pad nodes are now keyed
  by how their owner is destroyed, not only by its registers;
- an array assigned inside an argument (`wa((x = mk_arr()), boom())`) and
  an array `match` result (`wa(match c { .. }, boom())`) had no pending
  owner;
- a closure literal argument (`wf(|| t.id, boom())`) leaked the values it
  captured.

Each is now a pending owner of the call, destroyed exactly once.

Regression: `scripts/check_isolated_cleanup.py`
(`pending_arrays_and_closures`, also under valgrind).
