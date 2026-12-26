"""Collect complete, clock-checked HX90 batches and resume only verified results."""

import argparse
import hashlib
import itertools
import json
import os
from pathlib import Path
import subprocess
import time

from growable_report import ENGINES, SERIES, SEEDS, require
from run_growable import check, digest

BINARY = Path("target/release/examples/default_groups")
KERNELS = ("head", "tail", "full", "read100", "read95", "read50", "update2", "update4", "update8",
           "update17", "spread", "fallback")
SERVICES = ("direct-hot", "delegate-hot", "direct-spread", "delegate-spread",
            "wait", "async", "wait-delegate", "async-delegate")
APPS = {f"{p}-{k}": 1 for p in ("fixed", "node") for k in KERNELS}
APPS.update({f"service-{p}-{k}": 2 for p in ("fixed", "grow") for k in SERVICES})
APPS.update({"service-grow-append": 2, "service-grow-append-delegate": 2})
FIELDS = set("calls attempts conflicts failures waiter_full waits wakes resubmissions additions members leaders served "
             "cas scans validations management_attempts management_conflicts".split())


def batches():
    for seed in SEEDS:
        for name, n in sorted(APPS.items(), key=lambda kv: -kv[1]):
            for workers in (n, 7):
                yield name, workers, seed


def order(seed):
    engines = list(ENGINES)
    index = (seed - 1) % 3
    engines = engines[index:] + engines[:index]
    if seed > 3:
        engines.reverse()
    return itertools.product(SERIES, engines)


def validate(rows, key, ms=2000):
    app, workers, seed = key
    require(app in APPS and workers in (APPS[app], 7) and seed in SEEDS, key)
    service = app.startswith("service-")
    wait = "wait" in app or "async" in app
    for r, (series, engine) in zip(rows, order(seed), strict=True):
        require((r["app"], r["workers"], r["seed"]) == key, key)
        require((r["series"], r["engine"]) == (series, engine), key)
        s = r["stats"]
        require(set(s) == FIELDS and all(type(v) is int and v >= 0 for v in s.values()), key)
        require(len(r["worker_calls"]) == len(r["worker_ns"]) == workers, key)
        require(all(type(n) is int and n > 0 for n in
                    [r["rounds"], r["ns"], *r["worker_calls"], *r["worker_ns"]]), key)
        require(max(r["worker_ns"]) <= r["ns"] and sum(r["worker_calls"]) == s["calls"], key)
        require(s["attempts"] - s["conflicts"] == s["calls"] + s["resubmissions"], key)
        require(s["failures"] * 8 <= s["conflicts"], key)
        require(s["waits"] == s["wakes"] and (wait or s["waits"] + s["waiter_full"] == 0), key)
        require(s["resubmissions"] >= s["waiter_full"], key)
        require("delegate" in app or s["members"] + s["leaders"] + s["served"] == 0, key)
        require(s["served"] >= s["leaders"] and (wait or s["members"] == s["served"]), key)
        if "append" in app:
            require(s["additions"] == r["rounds"] * workers * 2, key)
            require(s["management_attempts"] >= s["management_conflicts"] + 2 * s["additions"], key)
        else:
            require(s["additions"] + s["management_attempts"] + s["management_conflicts"] == 0, key)
        if service:
            require(series != "diagnostic" or r["rounds"] == 1, key)
            n = 512 if wait else 128 if "-grow-" in app else 2048
            require(all(c == r["rounds"] * n for c in r["worker_calls"]), key)
        else:
            require(r["rounds"] * 320 == s["calls"], key)
        if series != "diagnostic":
            require(r["ns"] >= ms * 1_000_000, key)
        if series == "diagnostic" and not service:
            require(r["rounds"] == workers and s["validations"] >= s["calls"], key)
            require((s["cas"] == 0) == (app.split("-")[-1] in ("head", "tail", "full", "read100")), key)
        else:
            require(s["cas"] + s["scans"] + s["validations"] == 0, key)
        if series == "latency":
            a, b, c = r["percentiles"]
            require(0 < a <= b <= c <= 2 * r["ns"], key)
        else:
            require(r["percentiles"] is None, key)


def binding():
    require(not subprocess.check_output(["git", "diff", "HEAD", "--name-only"]),
            "commit the sources before measurement")
    return dict(revision=subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
                binary=digest(BINARY))


def read(path, key):
    rows = [json.loads(line) for line in path.read_text().splitlines()]
    validate(rows, key)
    return path.read_bytes()


def collect(root, key, pin):
    app, n, seed = key
    record = root / f"{app}-{n}-{seed}.json"
    if record.exists():
        saved = json.loads(record.read_text())
        data = read(root / saved["data"], key)
        require(hashlib.sha256(data).hexdigest() == saved["sha256"], record)
        require(digest(root / saved["trace"]) == saved["clock_sha256"], record)
        return data
    for _ in range(3):
        require(binding() == pin, "binary or revision changed")
        before = check()
        stem = f"{app}-{n}-{seed}-{time.time_ns()}"
        path = root / (stem + ".jsonl")
        trace = root / (stem + ".trace")
        errors = root / (stem + ".stderr")
        with path.open("xb") as output, errors.open("xb") as err:
            proc = subprocess.run([BINARY, app, str(n), str(seed), "2000", trace],
                                  stdout=output, stderr=err, timeout=150)
        after = check()
        if proc.returncode:
            reason = errors.read_text().strip()
            if reason.startswith(("Error: inconsistent:", "Error: uncheckable:",
                                  "Error: reference:")):
                print("clock rejection", stem, reason, flush=True)
                continue
            raise RuntimeError(f"{stem} failed: {reason[-1400:]}")
        data = read(path, key)
        require(binding() == pin, "measurement sources changed")
        require(len(trace.read_text().splitlines()) == 10, "incomplete clock evidence")
        receipt = dict(data=path.name, sha256=digest(path), trace=trace.name,
                       clock_sha256=digest(trace), before=before, after=after)
        temp = record.with_suffix(".tmp")
        temp.write_text(json.dumps(receipt))
        temp.replace(record)
        return data
    raise RuntimeError(f"repeated clock rejection for {key}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    os.sched_setaffinity(0, {0})
    pin = binding()
    root = args.directory
    root.mkdir(parents=True, exist_ok=True)
    receipt = root / "binding.json"
    if receipt.exists():
        require(json.loads(receipt.read_text()) == pin, "commit or binary changed")
    else:
        require(not any(root.iterdir()), "unrelated files")
        receipt.write_text(json.dumps(pin))
    actual = subprocess.check_output([BINARY, "list"], text=True).splitlines()
    require(sorted(actual) == sorted(f"{a} {w}" for a, w in APPS.items()), "schedule mismatch")
    output = []
    for i, k in enumerate(batches(), 1):
        output.append(collect(root, k, pin))
        print(i, k, flush=True)
    (root / "accepted.jsonl").write_bytes(b"".join(output))
    print(len(output) * 9, "rows verified", flush=True)


if __name__ == "__main__":
    main()
