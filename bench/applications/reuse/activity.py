"""Untimed, one-worker full-round STAMP counters. Use a fresh root for build, run, verify."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import csv
import io
import os
from pathlib import Path
import subprocess
import sys

HERE = Path(__file__).resolve().parent
LIVE = HERE.parents[2]
sys.path.insert(0, str(LIVE))
from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.runner import save
from bench.stamp import audit, paired, runner

BASE = "fe755e9254117379533d88bfa51a15bb031aa9a5"
FEATURES = {"ordered": ["ss-ordered"], "always": ["ss-ordered", "ss-reread"],
            "capacity": ["ss-reuse-capacity"], "prefix": ["ss-reuse-prefix"]}
PHASE = {"ordered": ["ss-ordered"], "phase": ["ss-read-phase"],
         "matched": ["ss-reuse-match"], "plain": ["ss-reuse-plain"]}
CASES = [dict(app=app, variant=i, workers=1, engine="ss", mode="none", seed=1, series="reuse-activity")
         for app in audit.LAYOUTS for i in range(2)]
SCANS = ("slot_entries", "pending_entries", "link_entries", "revalidate_entries", "finalize_entries")
FIELDS = ("read_cap", "write_cap", "slot_calls", "slot_first", "slot_hits", "position_hits", "rereads",
          *SCANS, "revalidate_calls", "finalize_calls", "prefetched", "cas_attempts", "scanned_entries",
          "validations")
VARIABLE = {"rereads", "revalidate_entries", "revalidate_calls", "scanned_entries", "validations"}


def binary(root, name):
    return root/name/"release/stm-bench"


def patches(phase):
    return ("experiment.patch", "phase.patch", "activity.patch") if phase else ("experiment.patch", "activity.patch")


def build(root, phase=False):
    features = PHASE if phase else FEATURES
    source = root/"source"
    root.mkdir(parents=True)
    source.mkdir()
    # Include the Python drivers targeted by experiment.patch and embedded benchmark schedules.
    archive = subprocess.check_output(["git", "archive", BASE, "Cargo.toml", "Cargo.lock", "crates",
        "bench/*.toml", "bench/stamp/inputs", "bench/applications/optimization/paired.py",
        "bench/applications/reread/build.py", "bench/applications/reread/quick.py",
        "bench/stamp/paired.py", "bench/stamp/schedule.py"], cwd=LIVE)
    subprocess.run(["tar", "-xf", "-"], cwd=source, input=archive, check=True)
    for patch in patches(phase):
        if patch == "phase.patch":
            # Keep Git inside the extracted tree even when root sits under target/.
            env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
            env["GIT_CEILING_DIRECTORIES"] = str(root.resolve())
            subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "--include=crates/**",
                            HERE/patch], cwd=source, check=True, env=env)
        else:
            subprocess.run(["patch", "--batch", "--fuzz=0", "-p1", "-i", HERE/patch], cwd=source, check=True)

    def compile_one(name):
        flags = ["stamp", "version-groups", *("stm-backends/"+k for k in features[name])]
        command = ["cargo", "+stable", "build", "--release", "--locked", "-p", "stm-bench", "--bin",
                   "stm-bench", "--target-dir", root/name, "--features", ",".join(flags)]
        with (root/(name+".log")).open("xb") as log:
            subprocess.run(command, cwd=source, check=True, stdout=log, stderr=subprocess.STDOUT,
                           pass_fds=runner.PASS_FDS, env=dict(os.environ, CARGO_PROFILE_RELEASE_OPT_LEVEL="1"))
        print("built", name, flush=True)

    with ThreadPoolExecutor(max_workers=4) as pool:
        list(pool.map(compile_one, features))


def evidence(root, phase=False):
    features = PHASE if phase else FEATURES
    source = paired.source_digest()
    builds = {}
    for name in features:
        info = paired.identity(binary(root, name))
        mode = "off" if name in ("ordered", "always") else name
        require(info["source_sha256"] == source and info["ordered"] and info["position"]
                and not info["selective"] and not info["prefetch"] and info["index"] == "none"
                and info["reread"] is (name == "always") and info["reuse"] == mode
                and info["reuse_min"] == 16, "wrong diagnostic source or policy")
        builds[name] = info
    for field in ("generator_sha256", "build", "binary_sha256"):
        require(len({info[field] for info in builds.values()}) == (4 if field == "binary_sha256" else 1),
                "inconsistent diagnostic builds")
    return dict(base=BASE, builds=builds, features=features, cases=CASES,
                patches={p: file_hash(HERE/p) for p in patches(phase)})


def compare(app, rows):
    require(rows.keys() in (FEATURES.keys(), PHASE.keys()), "missing variant")
    base = rows["ordered"]
    _, r, w, _ = audit.LAYOUTS[app]
    for name, d in rows.items():
        require(set(d) == set(FIELDS) and all(type(v) is int and v >= 0 for v in d.values()),
                "invalid activity counters")
        # Fixed read-prefix hints are independent of loop prefetch. These
        # STAMP inputs pass distinct slots (notably Intruder's head and tail).
        require((d["read_cap"], d["write_cap"]) == (r, w) and d["prefetched"] <= d["slot_first"]
                and d["position_hits"] <= d["rereads"] <= d["slot_hits"] <= d["slot_entries"]
                and d["slot_calls"] == d["slot_first"] + d["slot_hits"] > 0
                and d["slot_calls"] == d["revalidate_calls"] + d["rereads"] + d["prefetched"]
                and d["validations"] == d["revalidate_calls"] + d["finalize_calls"]
                and d["scanned_entries"] == sum(d[k] for k in SCANS), "inconsistent activity totals")
        require(all(d[k] == base[k] for k in set(FIELDS)-VARIABLE), "changed lookup or commit work")
        extra = d["rereads"] - d["position_hits"]
        saved = base["revalidate_entries"] - d["revalidate_entries"]
        minimum = 16 if name == "prefix" else 1
        require(minimum*extra <= saved <= r*extra, "invalid revalidation savings")
    # A prefetch hit on an alias would bypass reread accounting. Reject it
    # here rather than attributing that hit to the additional reuse policy.
    if "phase" in rows:
        matched, plain = rows["matched"], rows["plain"]
        require(base["rereads"] == base["position_hits"] and rows["phase"] == base
                and matched["rereads"] == base["slot_hits"], "wrong phase reuse policy")
        # Plain keeps position hits but revalidates failed predictions.
        missed = matched["rereads"] - plain["rereads"]
        cost = plain["revalidate_entries"] - matched["revalidate_entries"]
        require(missed <= cost <= r * missed, "invalid position-miss revalidation cost")
        return
    require(base["rereads"] == base["position_hits"] and rows["always"]["rereads"] == base["slot_hits"]
            and rows["capacity"] == (rows["always"] if r >= 16 else base)
            and (r >= 16 or rows["prefix"] == base),
            "wrong reuse policy")
    missed = rows["always"]["rereads"] - rows["prefix"]["rereads"]
    cost = rows["prefix"]["revalidate_entries"] - rows["always"]["revalidate_entries"]
    require(missed <= cost <= min(15, r)*missed, "invalid short-prefix revalidation cost")


def table(batches, builds, phase=False):
    features = PHASE if phase else FEATURES
    require(batches.keys() == builds.keys() == features.keys(), "missing variant")
    for name in features:
        paired.check_batch(batches[name], CASES, builds[name])
    stream = io.StringIO()
    writer = None
    for i, case in enumerate(CASES):
        rows = {}
        reference = None
        for name in features:
            row = batches[name][i]
            c, d = row["counts"], row["details"]
            require(d["reuse"] == d["build_reuse"] == builds[name]["reuse"] and d["reuse_min"] == 16,
                    "wrong activity flags")
            [worker] = row["workers"]
            require(worker["counts"] == c and worker["drained_calls"] == 0 and c["rounds"] == 1
                    and c["calls"] == c["attempts"] > 0 and c["conflicts"] == c["limits"] == c["retried"] == 0
                    and 0 <= c["success"] <= c["units"] == d["units_per_round"], "incomplete round")
            same = (d["input_sha256"], c["units"], c["success"], c["calls"], c["attempts"])
            if reference is None:
                reference = same
            require(reference == same, "changed input or outcomes")
            rows[name] = d["activity"]
        compare(case["app"], rows)
        for name, counters in rows.items():
            item = dict(app=case["app"], input=case["variant"], variant=name, seed=case["seed"],
                        workers=1, input_sha256=reference[0], units=reference[1], success=reference[2],
                        calls=reference[3], attempts=reference[4], **{k: counters[k] for k in FIELDS},
                        extra_rereads=counters["rereads"]-counters["position_hits"],
                        saved_entries=rows["ordered"]["revalidate_entries"]-counters["revalidate_entries"])
            if writer is None:
                writer = csv.DictWriter(stream, tuple(item), lineterminator="\n")
                writer.writeheader()
            writer.writerow(item)
    return stream.getvalue().encode()


def collect(root, proof, phase=False):
    directory = root/"rounds"
    directory.mkdir()
    before = os.sched_getaffinity(0)
    try:
        cpus = set(range(0, 16, 2))
        os.sched_setaffinity(0, cpus)
        require(os.sched_getaffinity(0) == cpus, "need CPUs 0,2,...,14")
        for name in proof["features"]:
            rows = runner.invoke("smoke", [0, CASES], binary=binary(root, name))
            runner.seal(directory/(name+".gz"), rows)
    finally:
        os.sched_setaffinity(0, before)
    require(proof == evidence(root, phase), "diagnostic release changed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("action", choices=("build", "run", "verify"))
    parser.add_argument("--out", type=Path)
    parser.add_argument("--phase", action="store_true", help="use a separate root for phase, matched and plain")
    args = parser.parse_args()
    root = args.root.resolve()
    out = args.out.resolve() if args.out else None
    require(out is None or args.action == "verify", "use --out with verify")
    runner.MEASUREMENT_LOCK = LIVE/"results/applications/.measurement.lock"
    with runner.measurement_lock():
        if args.action == "build":
            build(root, args.phase)
        os.chdir(root/"source")
        proof = evidence(root, args.phase)
        if args.action == "build":
            save(root/"build.json", seal(proof))
            return
        require(unseal(decode((root/"build.json").read_bytes())) == proof, "changed release")
        if args.action == "run":
            collect(root, proof, args.phase)
        directory = root/"rounds"
        paths = {k: directory/(k+".gz") for k in proof["features"]}
        require(set(directory.iterdir()) == set(paths.values()), "unexpected diagnostic records")
        data = table({k: runner.read(p) for k, p in paths.items()}, proof["builds"], args.phase)
        csv_path = root/"activity.csv"
        if args.action == "run":
            with csv_path.open("xb") as fp:
                fp.write(data)
        require(csv_path.read_bytes() == data, "changed activity table")
        hashes = {str(p.relative_to(root)): file_hash(p) for p in (root/"build.json", csv_path, *paths.values())}
        if args.action == "run":
            save(root/"complete.json", seal(hashes))
        require(unseal(decode((root/"complete.json").read_bytes())) == hashes, "changed diagnostic records")
        if out:
            with out.open("xb") as fp:
                fp.write(data)
        print(len(CASES)*len(paths), "verified activity rows")


if __name__ == "__main__":
    main()
