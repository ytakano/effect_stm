# Run from the directory containing the example's comparison-layout.csv.
set pagination off
set disable-randomization off
set language c
python
import csv
import gdb
import shlex
import tempfile

with open("comparison-layout.csv") as layout:
    expected = layout.read()
    layout.seek(0)
    probes = [(r["backend"], r["type"]) for r in csv.DictReader(layout)]
backends = [b for b, dtype in probes if dtype == "u64"]
if len(backends) not in (7, 13) or len(set(backends)) != len(backends):
    raise RuntimeError("expected 7 or 13 distinct backend IDs")
if probes != [(b, dtype) for b in backends for dtype in ("u64", "Key")]:
    raise RuntimeError("expected an u64/Key pair for each backend")

gdb.execute("break *'comparison_resources::marker'")
pattern = bytes([0xa5]) * (512 * 1024)
rows = ["backend,type,phase,touched_bytes_below_return_address"]
with tempfile.NamedTemporaryFile(dir=".") as actual:
    gdb.execute("run > " + shlex.quote(actual.name))
    for backend, dtype in probes:
        # At marker entry rsp points at the return address. Paint below it.
        top = int(gdb.parse_and_eval("$rsp"))
        base = top - len(pattern)
        inferior = gdb.selected_inferior()
        for phase in ("initialize", "success", "budget", "recovery"):
            inferior.write_memory(base, pattern)
            gdb.execute("continue", to_string=True)
            if top != int(gdb.parse_and_eval("$rsp")):
                raise RuntimeError("marker stack pointer changed")
            memory = bytes(inferior.read_memory(base, len(pattern)))
            depth = len(memory.lstrip(b"\xa5"))
            if not 0 < depth < len(pattern) - 4096:
                raise RuntimeError("empty or saturated watermark")
            rows.append(f"{backend},{dtype},{phase},{depth}")
        gdb.execute("continue", to_string=True)
    if int(gdb.parse_and_eval("$_exitcode")) != 0:
        raise RuntimeError("probe failed")
    if actual.read().decode() != expected:
        raise RuntimeError("layout or probe order changed")
with open("comparison-stack.csv", "w") as file:
    print(*rows, sep="\n", file=file)
end
