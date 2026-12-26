"""Separate CPPC load check on HX90. Never run alongside timed comparisons."""
from pathlib import Path
from statistics import median
import argparse
import re
import subprocess
import time

from .matrix import schedule
from .records import check_result, decode, fixed, require, seal
from .runner import argv, binding, environment, save


def counters(cpu):
    folder = Path(f"/sys/devices/system/cpu/cpu{cpu}/acpi_cppc")
    fields = ("reference_perf", "nominal_freq", "nominal_perf", "lowest_perf", "lowest_freq")
    values = {field: int((folder/field).read_text()) for field in fields}
    pair = re.fullmatch(r"ref:(\d+) del:(\d+)",(folder/"feedback_ctrs").read_text().strip())
    require(pair, "no CPPC counter pair")
    return dict(values, cpu=cpu, reference=int(pair[1]), delivered=int(pair[2]))


def performance(before, after):
    for k in ("cpu","reference_perf","nominal_freq","nominal_perf","lowest_perf","lowest_freq"):
        require(before[k] == after[k], "changed CPPC parameters")
    ref = after["reference"]-before["reference"]
    delivered = after["delivered"]-before["delivered"]
    require(ref > 0 and delivered > 0, "CPPC rollover or idle counter")
    # https://docs.kernel.org/admin-guide/acpi/cppc_sysfs.html
    perf = before["reference_perf"]*delivered/ref
    return dict(delivered_perf=perf, nominal_fraction=perf/before["nominal_perf"],
                nominal_equivalent_mhz=perf*before["nominal_freq"]/before["nominal_perf"])


def load(spec, temp):
    cpus = spec["cpus"]
    before = [counters(cpu) for cpu in cpus]
    begin = time.monotonic_ns()
    data = decode(subprocess.check_output(argv(spec,"pilot"), timeout=120))
    elapsed = time.monotonic_ns()-begin
    after = [counters(cpu) for cpu in cpus]
    tctl = int(temp.read_text())
    check_result(spec,data,{})
    require(data["status"] == "ok", "incomplete load")
    values = [performance(a,b) for a,b in zip(before,after,strict=True)]
    return dict(before=before, after=after, estimate=values, wall_ns=elapsed, tctl_millidegrees_c=tctl,
                process_ns=data["process_ns"], state_hash=data["state_hash"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    temp = next(p.parent/"temp1_input" for p in Path("/sys/class/hwmon").glob("hwmon*/name")
                if p.read_text().strip()=="k10temp")
    before = environment()
    loads = []
    specs = [j["spec"] for j in schedule("graph", "pilot") if j["rep"]==0]
    for count in (1, 7):
        spec = next(s for s in specs if s["case"]=="branch" and s["shape"]=="many" and
                    s["size"]==16384 and s["method"]=="ss-auto" and s["workers"]==count)
        rows = [load(spec,temp) for _ in range(45)]
        loads.append(dict(spec=spec,rows=rows))
        print(count,"workers",flush=True)
        for period in (rows[:10],rows[-10:]):
            print("CPPC nominal-equivalent MHz",median(x["nominal_equivalent_mhz"]
                 for r in period for x in r["estimate"]), "Tctl m°C", max(r["tctl_millidegrees_c"] for r in period),
                 "median processing ms",median(r["process_ns"] for r in period)/1e6,flush=True)
    after = environment()
    require(fixed(before)==fixed(after) and len({r["state_hash"] for series in loads for r in series["rows"]})==1,
            "load check mismatch")
    save(args.output,seal(dict(before=before,after=after,binding=binding("graph"),loads=loads)))


if __name__=="__main__":
    main()
