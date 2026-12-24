set pagination off
set disable-randomization off
set language c
python
import gdb
import itertools

# Match the order in pool/engine/stack.rs. Use a new working directory.
backends = ["global-try", "tl2-bounded", "norec-bounded", "dctl-bounded",
            "dcotl-bounded", "2plsf-bounded", "multiverse-bounded", "ss-stm"]
policies = ["free-list", "indexed", "bitmap", "worker-free-list", "hierarchical-bitmap"]
gdb.execute("break *'stm_bench::pool::engine::stack::marker'")
gdb.execute("run pool stack")
pattern = bytes([0xa5]) * (512 * 1024)
rows = ["backend,policy,operation,phase,touched_bytes_below_return_address"]
for backend, policy, op in itertools.product(backends, policies, ("steady", "grow", "trim")):
    top = int(gdb.parse_and_eval("$rsp"))
    base = top - len(pattern)
    inferior = gdb.selected_inferior()
    for phase in ("initialize", "execute"):
        inferior.write_memory(base, pattern)
        gdb.execute("continue", to_string=True)
        if top != int(gdb.parse_and_eval("$rsp")):
            raise RuntimeError("marker stack pointer changed")
        memory = bytes(inferior.read_memory(base, len(pattern)))
        depth = len(memory.lstrip(b"\xa5"))
        if not 0 < depth < len(pattern) - 4096:
            raise RuntimeError("empty or saturated watermark")
        rows.append(f"{backend},{policy},{op},{phase},{depth}")
    gdb.execute("continue", to_string=True)
if int(gdb.parse_and_eval("$_exitcode")) != 0:
    raise RuntimeError("probe failed")
with open("pool-stack.csv", "x") as file:
    print(*rows, sep="\n", file=file)
end
