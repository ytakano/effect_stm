set pagination off
set disable-randomization off
set language c
python
import gdb
gdb.execute("break *'deque_index::stack::probe'")
gdb.execute("break *'deque_index::stack::marker'")
gdb.execute("run --stack")
entry = int(gdb.parse_and_eval("$rsp"))
gdb.execute("continue", to_string=True)
# Paint below the return address after the probe warmed the stack.
pattern = bytes([0xa5]) * (1024 * 1024)
top = int(gdb.parse_and_eval("$rsp"))
print(f"probe frame including marker return address: {entry - top} bytes")
base = top - len(pattern)
inferior = gdb.selected_inferior()
for phase in ("build", "append", "connect", "connect_small", "recover"):
    inferior.write_memory(base, pattern)
    gdb.execute("continue", to_string=True)
    if top != int(gdb.parse_and_eval("$rsp")):
        raise RuntimeError("marker stack pointer changed")
    memory = bytes(inferior.read_memory(base, len(pattern)))
    depth = len(memory.lstrip(b"\xa5"))
    if not 0 < depth < len(pattern) - 4096:
        raise RuntimeError("empty or saturated watermark")
    print(f"{phase}: {depth} bytes below the marker's return address")
gdb.execute("continue", to_string=True)
if int(gdb.parse_and_eval("$_exitcode")) != 0:
    raise RuntimeError("probe failed")
end
