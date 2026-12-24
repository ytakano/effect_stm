set pagination off
set confirm off
set disable-randomization off
set language c
set print thread-events off
python
import gdb
import json
from pathlib import Path
import shlex
import tempfile

# x86_64 Linux. Paint below the return address before the function prologue.
# Only the second run is recorded. Do not use its elapsed time.
exe = Path(gdb.current_progspace().filename)
symbols = (exe.parent / "symbols.txt").read_text().splitlines()
pattern = b"\xa5" * (512 * 1024)

def watermark(symbol, spec, path):
    entry = gdb.Breakpoint("*'" + symbol + "'", internal=True)
    gdb.execute("set environment STM_COMPARISON_RAW=" + str(path))
    gdb.execute("run segment sample " + shlex.quote(json.dumps(spec)) + " > /dev/null", to_string=True)
    for phase in ("warmup", "measurement"):
        if entry.hit_count != (1 if phase == "warmup" else 2):
            raise RuntimeError("missing worker entry")
        inferior = gdb.selected_inferior()
        top = int(gdb.parse_and_eval("$rsp"))
        pc = int.from_bytes(inferior.read_memory(top, 8), "little")
        end = gdb.Breakpoint(f"*{pc:#x}", internal=True, temporary=True)
        end.thread = gdb.selected_thread().global_num
        base = top - len(pattern)
        inferior.write_memory(base, pattern)
        gdb.execute("continue", to_string=True)
        if int(gdb.parse_and_eval("$rsp")) != top + 8:
            raise RuntimeError("worker return stack mismatch")
        depth = len(bytes(inferior.read_memory(base, len(pattern))).lstrip(b"\xa5"))
        if not 0 < depth < len(pattern) - 4096:
            raise RuntimeError("empty or saturated watermark")
        gdb.execute("continue", to_string=True)
    if int(gdb.parse_and_eval("$_exitcode")) != 0:
        raise RuntimeError("probe failed")
    entry.delete()
    return depth

def run_measurements(tmp):
    rows = ["backend,bits,store,workload,touched_bytes_below_return_address"]
    for name in ("global", "tl2", "norec"):
        backend = name + ("-try" if name == "global" else "-bounded")
        for bits in ([64] if name == "global" else [32, 64]):
            ty = "stm_backends::" + ("wide::" if bits == 64 and name != "global" else "") + name + "::"
            for store in ("fixed", "segmented"):
                for op in ("sum", "replace_pair", "churn", "grow", "cancel"):
                    growth = op in ("grow", "cancel")
                    if growth and store == "fixed":
                        continue
                    func = "growth::run" if growth else "worker"
                    marker = "stm_bench::segment::" + func + "::<"
                    symbol, = [line.split(" ", 3)[3] for line in symbols if marker in line and ty in line
                               and (growth or ("PoolStore<" in line) == (store == "segmented"))]
                    spec = dict(backend=backend, bits=bits, store=store, workload=op, mode="latency",
                                cpus=[2], control=0, attempts=8, requests=4, seed=1, sync="handoff")
                    depth = watermark(symbol, spec, tmp / str(len(rows)))
                    rows.append(f"{backend},{bits},{store},{op},{depth}")
    with open("segment-stack.csv", "x") as output:
        print(*rows, sep="\n", file=output)

with tempfile.TemporaryDirectory() as tmp:
    run_measurements(Path(tmp))
end
