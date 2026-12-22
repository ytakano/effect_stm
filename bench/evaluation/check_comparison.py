"""Exercise real D5a/WM3a binaries, raw replay, reaggregation and interrupted groups."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess

from comparison import PRIMARY, BACKENDS, filename, require


def verify_recovery(invoke, root, workload, candidate):
    # Keep fault injection small and independent of the complete smoke run.
    plan, broken = root/"small-plan", root/"interrupted"
    invoke("plan", "--ids", candidate, "--modes", "throughput", "--widths", "32",
           "--workloads", workload, "--out", plan)
    invoke("run", "--plan", plan, "--out", broken)
    (broken / filename(0)).unlink()
    shutil.copyfile(broken / filename(3), broken / filename(1))
    (broken / filename(2)).write_bytes(b'{"interrupted":""}')
    invoke("verify", broken, fail=True)
    for action in ("resume", "summarize"):
        invoke(action, broken, "--out", broken/"child", fail=True)
        require(not (broken/"child").exists(), "modified source directory")
    excluded = root / "missing"
    invoke("summarize", broken, "--out", excluded)
    failures = json.loads((excluded/"exclusions.json").read_bytes())["invalid_groups"]
    require([i for i, _ in failures] == [0, 1, 2], f"bad exclusions {failures}")
    recovered = root / "resumed"
    result = invoke("resume", broken, "--out", recovered)
    require("3 groups measured" in result, result)
    invoke("verify", recovered)
    require(not any(recovered.glob("raw-*")), "raw samples retained after recovery")
    for path in broken.iterdir():
        if path.name.startswith(("raw-", "group-")) and int(path.name.split("-")[1][:6]) >= 3:
            require(path.read_bytes() == (recovered/path.name).read_bytes(), "valid data changed")


def check(builds, out, suite, ids, audit, recovery):
    def invoke(action, *args, fail=False):
        command = [builds/"normal/baseline/stm-bench", suite, action, *args]
        if action == "plan":
            command += ["--builds", builds, "--storage-bytes", str(8 << 30)]
        result = subprocess.run(command, text=True, capture_output=True, timeout=1800)
        if (result.returncode == 0) == fail or result.returncode < 0:
            raise RuntimeError(f"{command} returned {result.returncode} {result.stdout} {result.stderr}")
        if not fail:
            print(suite, action, result.stdout.strip(), flush=True)
        return result.stdout

    out.mkdir(parents=True)
    plan, run = out / "plan", out / "run"
    invoke("plan", "--ids", ",".join(ids), "--out", plan)
    invoke("verify-plan", plan)
    if audit and suite == "segment":
        invoke("audit", plan)
    invoke("run", "--plan", plan, "--out", run)
    require(not any(run.glob("raw-*")), "raw samples retained after successful run")
    invoke("verify", run)
    for name in ("tables", "replay"):
        invoke("summarize", run, "--out", out / name)
        invalid = json.loads((out/name/"exclusions.json").read_bytes())["invalid_groups"]
        require(not invalid, f"exclusions: {invalid[:3]}")
    for path in (out/"tables").iterdir():
        require(path.read_bytes() == (out/"replay"/path.name).read_bytes(), f"changed {path}")
    if recovery:
        verify_recovery(invoke, out, "churn" if suite == "segment" else "hot-inc", ids[0])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", choices=["segment", "ordering"])
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--builds", type=Path, required=True)
    parser.add_argument("--ids", nargs="+", choices=BACKENDS)
    parser.add_argument("--audit", action="store_true")
    parser.add_argument("--recovery", action="store_true")
    options = parser.parse_args()
    default = PRIMARY if options.suite == "segment" else BACKENDS
    check(options.builds, options.out, options.suite, options.ids or list(default),
          options.audit, options.recovery)
