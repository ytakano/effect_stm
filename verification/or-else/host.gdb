# From the workspace root, with the dual-width release example built with --features version32:
# gdb -nx -batch -x verification/or-else/host.gdb --args target/release/examples/or_else_cost --probe
set pagination off
set confirm off
set disable-randomization off
set startup-with-shell off
set language c
python
import gdb
import os
import sys

program = os.path.realpath("target/release/examples/or_else_cost")
ops = ("alloc", "alloc_zeroed", "realloc", "dealloc")
cases = 624
window = 16 * 1024
paint = bytes((i * 73 + 165) % 256 for i in range(window))


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


class Counter(gdb.Breakpoint):
    calls = 0

    def stop(self):
        self.calls += 1
        return False


def stop_at(phase):
    inferior = gdb.selected_inferior()
    require(inferior.pid and int(gdb.parse_and_eval("$pc")) == marker.locations[0].address
            and int(gdb.parse_and_eval("$edi")) == phase, f"missing phase {phase}")
    return int(gdb.parse_and_eval("$rsp"))


require(sys.platform == "linux" and os.path.realpath(gdb.current_progspace().filename) == program,
        "expected local or_else_cost --probe")
marker = gdb.Breakpoint("*'or_else_cost::marker'", internal=True)
marker.silent = True
gdb.execute("run", to_string=True)
inferior = gdb.selected_inferior()
require(inferior.pid and gdb.selected_frame().architecture().name() == "i386:x86-64",
        "expected a native x86_64 Linux process")
proc = f"/proc/{inferior.pid}"
require(os.path.samefile(proc + "/exe", program), "unexpected executable")
with open(proc + "/cmdline", "rb") as source:
    require(source.read().split(b"\0")[1:] == [b"--probe", b""], "unexpected arguments")
with open(proc + "/maps") as source:
    stacks = [line.split()[0] for line in source
              if line.rstrip().endswith("[stack]") and line.split()[1].startswith("rw")]
require(len(stacks) == 1, "no unique writable main stack")
bottom, top = (int(addr, 16) for addr in stacks[0].split("-"))
counters = [Counter(f"*'__rustc::__rust_{op}'", internal=True) for op in ops]
rows = []
for ordinal in range(1, cases + 1):
    rsp = stop_at(0)
    start = rsp - window
    require(bottom <= start and rsp + 8 <= top and rsp % 16 == 8,
            "unexpected stack bounds or alignment")
    before = [bp.calls for bp in counters]
    # Only the leaf marker is live here. Leave its return address untouched.
    inferior.write_memory(start, paint)
    gdb.execute("continue", to_string=True)
    require(stop_at(1) == rsp, f"unbalanced stack in case {ordinal}")
    delta = [bp.calls - n for bp, n in zip(counters, before)]
    require(not any(delta), f"allocator calls in case {ordinal}: {delta}")
    data = bytes(inferior.read_memory(start, window))
    first = next((i for i, b in enumerate(data) if b != paint[i]), window)
    # Reserve a guard and reject changes confined to the marker's own red zone.
    require(1024 <= first < window - 128, f"invalid stack watermark in case {ordinal}")
    rows.append(window - first + 8)
    gdb.execute("continue", to_string=True)

require(not inferior.pid and int(gdb.parse_and_eval("$_exitcode")) == 0,
        "unexpected stop, extra phase or failed probe")
controls = [bp.calls for bp in counters]
require(controls[0] + controls[1] > 0 and controls[3] > 0, "no allocator positive control")
for ordinal, depth in enumerate(rows, 1):
    print(f"probe ordinal={ordinal} stack={depth} allocator_calls=0")
print(f"verified cases={cases} allocator_calls=0",
      *(f"outside_{op}={n}" for op, n in zip(ops, controls)))
end
