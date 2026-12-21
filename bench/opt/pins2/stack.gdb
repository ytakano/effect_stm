set pagination off
set disable-randomization off
set language c
python
import gdb
from itertools import product

gdb.execute("break *'pins_probe::marker'")
gdb.execute("run stack")
pattern = bytes([0xa5]) * (512 * 1024)
rows = ["backend,w,busy,touched_bytes_below_return_address"]
for backend, n, busy in product(("tl2-bounded", "tl2-bounded-64"), (4, 10), ("false", "true")):
    # The top word holds the return address. Paint below it only.
    top = int(gdb.parse_and_eval("$rsp"))
    base = top - len(pattern)
    inferior = gdb.selected_inferior()
    inferior.write_memory(base, pattern)
    gdb.execute("continue", to_string=True)
    if top != int(gdb.parse_and_eval("$rsp")):
        raise RuntimeError("marker stack pointer changed")
    memory = bytes(inferior.read_memory(base, len(pattern)))
    depth = len(memory.lstrip(b"\xa5"))
    if not 0 < depth < len(pattern) - 4096:
        raise RuntimeError("empty or saturated watermark")
    rows.append(f"{backend},{n},{busy},{depth}")
    gdb.execute("continue", to_string=True)
if int(gdb.parse_and_eval("$_exitcode")) != 0:
    raise RuntimeError("probe failed")
with open("stack.csv", "w") as file:
    print(*rows, sep="\n", file=file)
end
