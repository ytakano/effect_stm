# x86_64 Linux, debug profile. Count Rust allocator shims exactly once.
set pagination off
set confirm off
set disable-randomization off
set startup-with-shell off
set language c
python
import gdb

phases = [
    ("control",              0, 1, 1, 1),
    ("targets",              2, 0, 0, 0),
    ("store_and_contexts",   3, 0, 0, 0),
    ("sync_timeout",         0, 0, 0, 0),
    ("event_register",       0, 0, 0, 0),
    ("event_drop",           0, 0, 0, 0),
    ("future_create",        0, 0, 0, 0),
    ("first_install",        1, 0, 0, 0),
    ("same_target",          0, 0, 0, 0),
    ("replace",              1, 0, 0, 1),
    ("cancel_signal",        0, 0, 0, 0),
    ("cancel_ready",         0, 0, 0, 1),
    ("install_for_drop",     1, 0, 0, 0),
    ("pending_drop",         0, 0, 0, 1),
    ("install_for_success",  1, 0, 0, 0),
    ("commit_notify",        0, 0, 0, 0),
    ("success_ready",        0, 0, 0, 1),
    ("release_targets",      0, 0, 0, 2),
    ("release_port",         0, 0, 0, 3),
]
ops = ("alloc", "alloc_zeroed", "realloc", "dealloc")

class Count(gdb.Breakpoint):
    calls = 0

    def stop(self):
        self.calls += 1
        return False

def check_marker(i):
    if (not gdb.selected_inferior().pid or
            int(gdb.parse_and_eval("$pc")) != marker.locations[0].address or
            int(gdb.parse_and_eval("$edi")) != i):
        raise RuntimeError(f"missing marker {i}")

marker = gdb.Breakpoint("*'retry_alloc::marker'", internal=True)
marker.silent = True
gdb.execute("run", to_string=True)
check_marker(0)
counters = [Count(f"*'__rustc::__rust_{op}'", internal=True) for op in ops]
previous = [0] * len(ops)
results = []
for i, (name, *expected) in enumerate(phases, 1):
    gdb.execute("continue", to_string=True)
    check_marker(i)
    current = [bp.calls for bp in counters]
    actual = [after - before for before, after in zip(previous, current)]
    results.append((name, *actual))
    if actual != expected:
        raise RuntimeError(f"{name}: expected {expected}, got {actual}")
    previous = current

gdb.execute("continue", to_string=True)
if gdb.selected_inferior().pid or int(gdb.parse_and_eval("$_exitcode")) != 0:
    raise RuntimeError("unexpected stop or failed probe")
print("phase", *ops, sep=",")
for row in results:
    print(*row, sep=",")
end
