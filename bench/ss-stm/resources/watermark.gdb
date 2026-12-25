# x86-64 Linux. Measure the deepest changed byte below each marker's return slot.
set pagination off
set disable-randomization off
set language c
python
import gdb
import os
import shlex
import tempfile

name = os.path.basename(gdb.current_progspace().filename)
if name not in ("fixed", "growable"):
    raise RuntimeError("unexpected probe")
gdb.execute("break *'%s::marker'" % name)
pattern = bytes([0xa5]) * (512 * 1024)
phases = (("init", "worker", "first_append", "snapshot", "second_append"),
          ("suspend",), ("resume",), ("register", "submit"))
with tempfile.NamedTemporaryFile() as actual:
    gdb.execute("run > " + shlex.quote(actual.name))
    for group in phases:
        top = int(gdb.parse_and_eval("$rsp"))
        base = top - len(pattern)
        inferior = gdb.selected_inferior()
        for phase in group:
            inferior.write_memory(base, pattern)
            gdb.execute("continue", to_string=True)
            if top != int(gdb.parse_and_eval("$rsp")):
                raise RuntimeError("marker stack pointer changed")
            memory = bytes(inferior.read_memory(base, len(pattern)))
            depth = len(memory.lstrip(b"\xa5"))
            if not 0 < depth < len(pattern) - 4096:
                raise RuntimeError("empty or saturated stack watermark")
            print("stack,%s,%d" % (phase, depth))
        gdb.execute("continue", to_string=True)
    if int(gdb.parse_and_eval("$_exitcode")) != 0:
        raise RuntimeError("probe failed")
    print("row," + actual.read().decode().strip())
end
