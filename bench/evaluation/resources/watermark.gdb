set pagination off
set disable-randomization off
set language c
python
import gdb

marker = gdb.Breakpoint("*'probe::marker'")
gdb.execute("run > buffers.csv")
pattern = bytes([0xa5]) * (512 * 1024)
rows = []
while gdb.selected_inferior().pid:
    top = int(gdb.parse_and_eval("$rsp"))
    base = top - len(pattern)
    inferior = gdb.selected_inferior()
    for phase in ("initialize", "execute"):
        if int(gdb.parse_and_eval("$pc")) != marker.locations[0].address:
            raise RuntimeError("unexpected stop before " + phase)
        inferior.write_memory(base, pattern)
        gdb.execute("continue", to_string=True)
        if (int(gdb.parse_and_eval("$pc")) != marker.locations[0].address
                or int(gdb.parse_and_eval("$rsp")) != top):
            raise RuntimeError("unexpected stop after " + phase)
        memory = bytes(inferior.read_memory(base, len(pattern)))
        depth = len(memory.lstrip(b"\xa5"))
        if not 0 < depth < len(pattern) - 4096:
            raise RuntimeError("empty or saturated watermark")
        rows.append(f"{phase},{depth}")
    gdb.execute("continue", to_string=True)
if int(gdb.parse_and_eval("$_exitcode")) != 0 or not rows:
    raise RuntimeError("probe failed")
with open("buffers.csv") as file:
    identity, *conditions = file.read().splitlines()
workload = identity.split(",")[0].split("+")[1]
labels = conditions if workload == "batch" else [workload]
if len(labels) * 2 != len(rows):
    raise RuntimeError("marker count does not match workload")
with open("stack.csv", "x") as file:
    for index, row in enumerate(rows):
        print(identity.split(",")[0], labels[index // 2], row, sep=",", file=file)
end
