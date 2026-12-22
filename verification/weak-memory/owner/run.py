"""Reproduce and check GenMC logs for the owner-publication experiment."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import csv
from itertools import product
import os
from pathlib import Path
import re
import shlex
import subprocess

MODEL = Path(__file__).resolve().with_name("owner.c")
GENMC = os.environ.get("GENMC", "genmc")
CASES = "INC SKEW PAIR REVERSE CANCEL REPEAT BLIND SELF PEER EXTERNAL TORN LIMIT NEXT"
PROBES = {
    "INC": {"cas": "a.result == LOST || b.result == LOST"},
    "SKEW": {"conflict": "a.result == OTHER_STALE && b.result == OTHER_STALE"},
    "PAIR": {"retry": "b.result == INVISIBLE && b2.returned[1] && b2.observed[0] == 30"},
    "REVERSE": {"retry": "b.result == INVISIBLE && b2.returned[1] && b2.observed[0] == 60"},
    "CANCEL": {"abort": "b2.result == ABORTED && b2.observed[0] == 30"},
    "REPEAT": {
        "same": "a.published == 1 && a2.published == 1 && b2.returned[1] && b2.observed[0] == 15",
        "middle": "a.published == 1 && a2.published == 2 && b2.returned[1] && b2.observed[0] == 30",
    },
    "BLIND": {"partial": "a.result == BUSY && a.acquired == 1"},
    "EXTERNAL": {"validation": "a.result == OTHER_STALE && a.acquired == 1"},
    "TORN": {"mixed": "a.returned[1] && a.read[1].writer == A_ID && a.read[1].version == 2"},
    "LIMIT": {"max": "a.ticked && a2.result == EXHAUSTED && a2.acquired == 2"},
}


def jobs():
    for backend, bits, order in product(("dctl", "dcotl"), (32, 64), ("seq_cst", "release")):
        overwrite = backend == "dcotl"
        for case in CASES.split():
            name = f"{backend}-{bits}-{order}-{case.lower()}"
            flags = [f"-DBITS={bits}", f"-DOVERWRITE={int(overwrite)}",
                     f"-DPUBLISH=memory_order_{order}", f"-DCASE={case}"]
            yield name, flags, "complete"
            probes = PROBES.get(case, {}).copy()
            if case == "BLIND":
                expected = "UPDATED" if overwrite else "REJECTED"
                probes["overwrite"] = f"b.result == UPDATED && a.result == {expected} && a.saved[1].writer == B_ID"
            if case == "SELF":
                probes["owner"] = "a.result == SELF_STALE" if overwrite else "b.result == REJECTED"
            if case == "PEER":
                expected = "SELF_STALE" if overwrite else "REJECTED"
                probes["version"] = f"a.result == {expected} && a.read[1].version == 1 && a.saved[1].version == 2"
            if case == "NEXT" and order == "release":
                probes["both"] = "a2.result == READ_BUSY && b2.result == READ_BUSY"
            for probe, condition in probes.items():
                # This GenMC version passes the compiler flags through a shell.
                yield f"{name}-{probe}", flags + [f"-DPROBE={shlex.quote(condition)}"], "reached"
            if overwrite and case in ("SELF", "PEER"):
                omit = "ID" if case == "SELF" else "VERSION"
                yield f"{name}-omit", flags + [f"-DOMIT_{omit}"], "detected"


def check_ir(ir, flags):
    # GenMC reports promotion of memory intrinsics. Check the transformed IR.
    body = ir.read_text()
    if re.search(r"call .*@llvm\.mem(cpy|move|set)", body):
        return False
    cas = [line for line in body.splitlines() if " = cmpxchg " in line]
    if not cas or any("seq_cst seq_cst" not in line or "weak" in line for line in cas):
        return False
    word = "i64" if "-DBITS=64" in flags else "i32"
    if any(f" {word} " not in line for line in cas):
        return False
    releases = re.findall(r"store atomic (i\d+).* release,", body)
    return (bool(releases) == ("-DPUBLISH=memory_order_release" in flags)
            and all(width == word for width in releases))


def check(out, job):
    name, flags, kind = job
    log = out / f"{name}.log"
    graph = out / f"{name}.dot"
    ir = out / f"{name}.ll"
    cost = out / f"{name}.time"
    command = ["/usr/bin/time", "-q", "-o", str(cost), "-f", "%e\t%M\t%x",
               GENMC, "--rc11", "--disable-mm-detector", "--disable-estimation",
               "--disable-spin-assume", f"--dump-error-graph={graph}", f"--output-llvm-after={ir}",
               "--", "-std=c11", *flags, str(MODEL)]
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    output = result.stdout
    log.write_text(f"{shlex.join(command)}\n{output}exit_code={result.returncode}\n")
    seconds, rss, rc = cost.read_text().strip().split("\t")
    valid = int(rc) == result.returncode and ir.exists() and check_ir(ir, flags)
    if kind == "complete":
        counts = re.findall(r"^Number of complete executions explored: ([1-9][0-9]*)$", output, re.M)
        valid &= (result.returncode == 0 and "*** Verification complete." in output.splitlines()
                  and len(counts) == 1 and "blocked executions" not in output
                  and "exceeded bound" not in output)
    else:
        expected = "!reached" if kind == "reached" else "legal"
        valid &= (result.returncode == 42 and f"Assertion violation: {expected}" in output.splitlines()
                  and graph.exists() and graph.stat().st_size > 0)
    if not valid:
        raise RuntimeError(f"Unexpected outcome in {log}")
    return (name, kind, counts[0] if kind == "complete" else "-"), (name, seconds, rss, rc)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--workers", type=int, default=4)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir()
    version = subprocess.check_output([GENMC, "--version"], text=True)
    (out / "version.txt").write_text(version)
    if "GenMC v0.20.0 " not in version:
        raise RuntimeError(version)
    with ThreadPoolExecutor(args.workers) as pool:
        results = list(pool.map(lambda job: check(out, job), jobs()))
    for path, rows in zip(("summary.tsv", "cost.tsv"), zip(*results)):
        with (out / path).open("w") as stream:
            csv.writer(stream, delimiter="\t", lineterminator="\n").writerows(rows)


if __name__ == "__main__":
    main()
