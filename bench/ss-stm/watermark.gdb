# Run on x86-64 Linux in the directory containing layout.csv.
# Report the deepest changed byte below each marker's return address.
set pagination off
set disable-randomization off
set language c
python
import csv
import gdb
import shlex
import tempfile

with open("layout.csv") as layout:
    expected = layout.read()
    layout.seek(0)
    probes = [(r["backend"], r["module"]) for r in csv.DictReader(layout)]
backends = ["ss-stm-64", "ss-stm-base-64"]
if len(probes) == 8:
    backends += ["ss-stm", "ss-stm-base"]
if probes != [(b, m) for b in backends for m in ("small", "mixed")]:
    raise RuntimeError("unexpected SS-STM layout rows")

gdb.execute("break *'ss_stm_resources::marker'")
pattern = bytes([0xa5]) * (512 * 1024)
rows = ["backend,module,phase,touched_bytes_below_return_address"]
with tempfile.NamedTemporaryFile(dir=".") as actual:
    gdb.execute("run > " + shlex.quote(actual.name))
    for backend, module in probes:
        top = int(gdb.parse_and_eval("$rsp"))
        base = top - len(pattern)
        inferior = gdb.selected_inferior()
        for phase in ("register", "worker_run", "direct"):
            inferior.write_memory(base, pattern)
            gdb.execute("continue", to_string=True)
            if top != int(gdb.parse_and_eval("$rsp")):
                raise RuntimeError("marker stack pointer changed")
            memory = bytes(inferior.read_memory(base, len(pattern)))
            depth = len(memory.lstrip(b"\xa5"))
            if not 0 < depth < len(pattern) - 4096:
                raise RuntimeError("empty or saturated stack watermark")
            rows.append(f"{backend},{module},{phase},{depth}")
        gdb.execute("continue", to_string=True)
    if int(gdb.parse_and_eval("$_exitcode")) != 0:
        raise RuntimeError("resource probe failed")
    if actual.read().decode() != expected:
        raise RuntimeError("layout or probe order changed")
with open("stack.csv", "w") as output:
    print(*rows, sep="\n", file=output)
end
