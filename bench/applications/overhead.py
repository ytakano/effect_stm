"""Empty operations for diagnostic interpretation. Run after the graph binary audit."""
import argparse
import fcntl
from pathlib import Path
import re
import subprocess

from .matrix import CPUS
from .records import BASE, BUILD, METER, decode, encode, file_hash, fixed, require, seal, unseal
from .runner import ROOT, environment, save

PROBE = BASE/"clock_probe.rs"
OUTPUT = ROOT/"validation/clock-overhead.json"


def compile_probe(link_map):
    text = link_map.read_text()
    args = []
    inputs = [PROBE, link_map, METER]
    for crate in ("app_instruments","serde_json"):
        lib, = set(re.findall(rf"lib{crate}-[a-f0-9]+\.rlib",text))
        path = BUILD/"deps"/lib
        inputs.append(path)
        args.extend(["--extern",crate+"="+str(path)])
    exe = BUILD/"clock-probe"
    subprocess.run(["rustfmt","+stable","--check","--edition=2024",PROBE],check=True)
    subprocess.run(["rustc","+stable","-O","--edition=2024","-Dwarnings","-L","dependency="+str(BUILD/"deps"),
                    *args, PROBE, "-o", exe],check=True)
    return exe, {str(p):file_hash(p) for p in [*inputs,exe]}


def check(data):
    require(fixed(data["before"])==fixed(data["after"]), "different clock probe environment")
    rows = data["rows"]
    require([d["cpus"] for d in rows]==[[c] for c in CPUS], "incomplete CPU coverage")
    checks = subprocess.check_output([METER,"verify"], input="".join(encode(d)+"\n" for d in rows),text=True)
    for d, check in zip(rows, checks.splitlines(), strict=True):
        require(decode(check)=={"samples":65536} and d["samples"]==65536, "invalid clock trace")
        for k in ("tsc","instant"):
            require(0<d[k]["p50_ns"]<=d[k]["p99_ns"]<d[k]["batch_ns"], "probe quantiles")
        print(d["cpus"][0],d["tsc"],d["instant"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--link-map",type=Path,default=ROOT/"audit-02/graph/link.map")
    parser.add_argument("--output",type=Path,default=OUTPUT)
    parser.add_argument("--verify",action="store_true")
    args = parser.parse_args()
    if args.verify:
        check(unseal(decode(args.output.read_text())))
        return
    with (ROOT/".measurement.lock").open("a") as lock:
        fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        exe, hashes = compile_probe(args.link_map)
        before = environment()
        rows = [decode(subprocess.check_output(["taskset","-c",str(cpu),exe,str(cpu)],text=True,timeout=30))
                for cpu in CPUS]
        after = environment()
        require(file_hash(exe)==hashes[str(exe)],"probe changed during measurement")
    data = dict(hashes=hashes,before=before,after=after,rows=rows)
    check(data)
    save(args.output,seal(data))


if __name__=="__main__":
    main()
