set pagination off
set disable-randomization off
set language c
python
import gdb

with open("layout.csv") as layout:
    backends = [line.split(",")[1] for line in layout if line.startswith("store,")]
if len(set(backends)) != 3 or len(backends) != 3:
    raise RuntimeError("expected 3 distinct backend IDs")

# At marker entry rsp points at the return address. Only paint below it.
gdb.execute("break *'container_resources::marker'")
gdb.execute("run > /dev/null")
pattern = bytes([0xa5]) * (512 * 1024)
rows = ["backend,phase,touched_bytes_below_return_address"]
for backend in backends:
    top = int(gdb.parse_and_eval("$rsp"))
    base = top - len(pattern)
    inferior = gdb.selected_inferior()
    for phase in ("initialize", "fill", "composite"):
        inferior.write_memory(base, pattern)
        gdb.execute("continue", to_string=True)
        if top != int(gdb.parse_and_eval("$rsp")):
            raise RuntimeError("marker stack pointer changed")
        memory = bytes(inferior.read_memory(base, len(pattern)))
        depth = len(memory.lstrip(b"\xa5"))
        if not 0 < depth < len(pattern) - 4096:
            raise RuntimeError("empty or saturated watermark")
        rows.append(f"{backend},{phase},{depth}")
    gdb.execute("continue", to_string=True)
if int(gdb.parse_and_eval("$_exitcode")) != 0:
    raise RuntimeError("probe failed")
with open("stack.csv", "w") as file:
    print(*rows, sep="\n", file=file)
end
