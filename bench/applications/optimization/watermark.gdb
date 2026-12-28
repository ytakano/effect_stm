# Run ss_search resources on Linux x86-64. Only instrument this probe process.
set pagination off
set disable-randomization off
set language c
python
import gdb
import json
import os
import shlex
import tempfile

gdb.execute("break *'ss_search::control::marker'")
fill = bytes([int(os.environ["PROBE_FILL"])])
pattern = fill * (512 * 1024)
depths = []
generated = os.environ.get("PROBE_GENERATED") == "1"
command = "loop-resources" if generated else "resources"
with tempfile.NamedTemporaryFile() as output:
    gdb.execute("run " + command + " > " + shlex.quote(output.name))
    for index in range(4 if generated else 8):
        top = int(gdb.parse_and_eval("$rsp"))
        base = top - len(pattern)
        process = gdb.selected_inferior()
        process.write_memory(base, pattern)
        gdb.execute("continue", to_string=True)
        if top != int(gdb.parse_and_eval("$rsp")):
            raise RuntimeError("resource marker moved")
        touched = len(bytes(process.read_memory(base, len(pattern))).lstrip(fill))
        if not 0 < touched < len(pattern) - 4096:
            raise RuntimeError("empty or saturated probe")
        depths.append(touched)
        gdb.execute("continue", to_string=True)
    if int(gdb.parse_and_eval("$_exitcode")):
        raise RuntimeError("resource probe failed")
    for line, depth in zip(output, depths, strict=True):
        print("WATERMARK", json.dumps(dict(json.loads(line), touched_bytes=depth)))
end
