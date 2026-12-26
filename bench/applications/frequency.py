"""Sample Linux CPUFreq readings in a separate load test, outside timed runs."""
import argparse
from pathlib import Path
import subprocess
import tempfile
import time

from .matrix import schedule
from .records import check_result, decode, fixed, require, seal
from .runner import argv, binding, environment, save


def probe(spec):
    paths = [Path(f"/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_cur_freq")
             for cpu in spec["cpus"]]
    cmd = argv(spec, "pilot")
    samples = []
    start = time.monotonic()
    with tempfile.TemporaryFile() as output, subprocess.Popen(cmd, stdout=output) as proc:
        try:
            while proc.poll() is None:
                elapsed = time.monotonic()-start
                require(elapsed < 120, "frequency probe time limit")
                samples.append((round(elapsed*1000), [int(p.read_text()) for p in paths]))
                time.sleep(.025)
        finally:
            if proc.poll() is None:
                proc.kill()
        output.seek(0)
        out = output.read()
        require(proc.returncode == 0 and samples, "load failed")
        result = decode(out)
        check_result(spec, result, {})
        require(result["status"] == "ok", "load interrupted")
    return dict(spec=spec, elapsed_ms_and_cpu_khz=samples, state_hash=result["state_hash"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    before = environment()
    data = fixed(before)
    specs = [j["spec"] for j in schedule("graph", "pilot") if j["rep"] == 0]
    loads = [probe(s) for s in specs if s["case"] == "branch" and s["shape"] == "many"
             and s["size"] == 16384 and s["method"] == "ss-auto" and s["workers"] in (1, 7)]
    after = environment()
    require(data == fixed(after) and len(loads) == 2 and loads[0]["state_hash"] == loads[1]["state_hash"],
            "changed host or load")
    save(args.output, seal(dict(before=before, after=after, binding=binding("graph"), loads=loads,
                               source="scaling_cur_freq (kHz), sampled proxy only")))


if __name__ == "__main__":
    main()
