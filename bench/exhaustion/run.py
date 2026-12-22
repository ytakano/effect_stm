"""Build, measure and recheck the ID-width comparison on the HX90."""
import argparse
from collections import defaultdict
import csv
from fractions import Fraction
import io
import itertools
import json
from pathlib import Path
import shutil
from statistics import median
import subprocess
import tarfile

from bench.opt.intervals import interval
from bench.opt.precision import CPUS, check_environment, environment
from bench.opt.segmented.run import quantile, require, sha256

REVISIONS = {"base": "d21018d2f7e7e21e6d072603616de2119d94f5a5",
             "wide": "3f2f7146dcb6600247e3201c22731adf17e3363c"}
HERE = Path(__file__).resolve().parent
BACKENDS = ("dctl-bounded-64", "dcotl-bounded-64")
WORK = ("private-inc", "hot-inc", "transfer", "replace_pair")
KEYS = tuple(itertools.product(BACKENDS, WORK, (1, 2), (1, 8)))
RULES = {"rate": Fraction("0.97"), "success_pp": -1, "latency_success_pp": -1,
         "p99": Fraction("1.05"), "success_p99": None}


def build(source, out):
    out.mkdir()
    revision = REVISIONS[str(source)]
    root = (out / "source").resolve()
    data = subprocess.check_output(["git", "archive", revision, "Cargo.toml", "Cargo.lock", "crates"])
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        archive.extractall(root, filter="data")
    crates = {"stm": [], "stm-spi": [], "stm-host": [],
              "stm-backends": ["version64", "dctl-bounded", "dcotl-bounded"],
              "stm-workloads": ["explicit-layout", "free-list"]}
    manifest = """[workspace]
exclude = ["source"]
[package]
name = "writer-cost"
edition = "2024"
version = "0.0.0"
[[bin]]
name = "writer-cost"
path = "main.rs"
[dependencies]
rustix = { version = "1", features = ["thread"] }
serde_json = "1"
"""
    for crate, features in crates.items():
        path = json.dumps(str(root / "crates" / crate))
        manifest += f"{crate} = {{ path = {path}, features = {json.dumps(features)} }}\n"
    (out / "Cargo.toml").write_text(manifest)
    shutil.copyfile(HERE / "main.rs", out / "main.rs")
    shutil.copyfile(root / "Cargo.lock", out / "Cargo.lock")
    subprocess.run(["cargo", "+stable", "build", "--offline", "--release",
                    "--target-dir", "target"], cwd=out, check=True)
    files = [root / "Cargo.toml", root / "Cargo.lock"]
    for name in [*crates, "stm-macros", "stm-compiler", "stm-ir"]:
        folder = root / "crates" / name
        files.extend([folder / "Cargo.toml", *sorted((folder / "src").rglob("*.rs"))])
    build_info = {"revision": revision, "settings": fingerprint(out),
                  "sources": {str(f.relative_to(root)): sha256(f) for f in files},
                  "driver": sha256(out / "main.rs"), "lock": sha256(out / "Cargo.lock"),
                  "rustc": subprocess.check_output(["rustc", "+stable", "-Vv"], text=True),
                  "binary": sha256(out / "target/release/writer-cost")}
    (out / "build.json").write_text(json.dumps(build_info, indent=2))


def metrics(row, bits, seed):
    workers, timed = row["workers"], row["timed"]
    p, limit = len(workers), row["max_attempts"]
    key = (row["backend"], row["workload"], p, limit)
    require(key in KEYS and isinstance(workers, list) and type(timed) is bool, "identity")
    for field, expected in (("version_bits", 64), ("writer_id_bits", bits), ("seed", seed),
                            ("max_attempts", limit)):
        require(type(row[field]) is int and row[field] == expected, "identity")
    n = 16384 // p if key[1] == "replace_pair" else 2000 if timed else 10000
    elapsed = row["elapsed_ns"]
    require(type(row["requests_per_worker"]) is int and row["requests_per_worker"] == n
            and type(elapsed) is int and elapsed > 0, "size")
    successes, good, bad = 0, [], []
    for worker in workers:
        ok, attempts = worker["ok"], worker["attempts"]
        require(type(ok) is int and 0 <= ok <= n and type(attempts) is int
                and ok + limit * (n-ok) <= attempts <= limit * n, "counts")
        if p == 1 or key[1] == "private-inc":
            require(ok == attempts == n, "unexpected conflict")
        for samples, count, target in [(worker["success"], ok, good),
                                       (worker["failed"], n-ok, bad)]:
            require(isinstance(samples, list) and len(samples) == (count if timed else 0)
                    and all(type(t) is int and t >= 0 for t in samples), "times")
            target.extend(samples)
        require(sum(worker["success"]) + sum(worker["failed"]) <= elapsed, "elapsed")
        successes += ok
    rate = Fraction(100 * successes, p*n)
    if timed:
        return key, dict(latency_success_pp=rate, p99=quantile(sorted(good + bad), 99),
                         success_p99=quantile(sorted(good), 99))
    return key, dict(success_pp=rate, rate=Fraction(successes * 10**9, elapsed))


def read(path, bits, seed):
    rows = defaultdict(dict)
    with path.open() as file:
        for line in file:
            key, values = metrics(json.loads(line), bits, seed)
            require(not rows[key].keys() & values.keys(), "duplicate mode")
            rows[key].update(values)
    require(rows.keys() == set(KEYS) and all(r.keys() == RULES.keys() for r in rows.values()),
            "missing condition")
    return rows


def jobs(rounds):
    for series in range(rounds):
        for seed in range(13):
            order = (0, 1) if (seed % 2) != series else (1, 0)
            for side in order:
                yield series, seed, side, f"{series}-{seed:02}-{side}.jsonl"


def fingerprint(out):
    file, = (out / "target/release/.fingerprint").glob("*/bin-writer-cost.json")
    settings = json.loads(file.read_text())
    return {k: settings[k] for k in ("rustc", "profile", "rustflags", "config", "compile_kind")}


def identify(paths):
    builds = [json.loads((p / "build.json").read_text()) for p in paths]
    for p, info in zip(paths, builds):
        require(info["binary"] == sha256(p / "target/release/writer-cost")
                and info["driver"] == sha256(p / "main.rs") == sha256(HERE / "main.rs")
                and info["settings"] == fingerprint(p)
                and info["lock"] == sha256(p / "Cargo.lock"), "build hashes")
        for name, digest in info["sources"].items():
            require(sha256(p / "source" / name) == digest, name)
    a, b = builds
    require(a["revision"] == REVISIONS["base"] and b["revision"] in REVISIONS.values(), "revisions")
    for field in ("driver", "lock", "rustc", "settings"):
        require(a[field] == b[field], field)
    for name in a["sources"].keys() | b["sources"].keys():
        if not name.startswith("crates/stm-backends/src/"):
            require(a["sources"].get(name) == b["sources"].get(name), name)
    return builds


def bounds(metric, values):
    if None in values:
        return None, None, None, "missing"
    low, high = interval(sorted(values))
    threshold = RULES[metric]
    if threshold is None:
        verdict = "info"
    elif metric == "p99":
        verdict = "pass" if high <= threshold else "fail" if low > threshold else "hold"
    else:
        verdict = "pass" if low >= threshold else "fail" if high < threshold else "hold"
    return median(values), low, high, verdict


def analyze(out, kind):
    info = json.loads((out / "measure.json").read_text())
    builds = identify([Path(p) for p in info["paths"]])
    require(builds == info["builds"], "provenance")
    aa = builds[0]["binary"] == builds[1]["binary"]
    require(aa == (info["kind"] == "aa") and info["kind"] == kind, "comparison")
    require(builds[1]["revision"] == REVISIONS["base" if aa else "wide"], "candidate")
    check_environment(info["before"], info["after"])
    rounds = info["rounds"]
    require(rounds in (1, 2), "rounds")
    samples = defaultdict(list)
    pair = {}
    for job, record in zip(jobs(rounds), info["records"], strict=True):
        _, seed, side, name = job
        require(record == [name, sha256(out / name)], "record")
        pair[side] = read(out / name, 32 if aa or side == 0 else 64, seed)
        if len(pair) == 2:
            if seed:
                for key, metric in itertools.product(KEYS, RULES):
                    a, b = (pair[i][key][metric] for i in (0, 1))
                    value = (b-a if metric.endswith("_pp") else
                             b/a if a and b is not None else None)
                    samples[key, metric].append(value)
            pair.clear()
    return info, samples


def verdict(samples):
    results = {bounds(metric, values)[-1] for (_, metric), values in samples.items()
               if RULES[metric] is not None}
    if "missing" in results:
        return "hold"
    if "fail" in results:
        return "fail"
    return "pass" if results == {"pass"} else "hold"


def decide(aa, ab):
    return ab if aa == "pass" else "hold"


def report(samples, csv_path, kind):
    with csv_path.open("x") as f:
        writer = csv.writer(f, lineterminator="\n")
        writer.writerow(["backend", "operation", "workers", "limit", "version_bits",
                         "base_writer_id_bits", "candidate_writer_id_bits", "metric", "pairs",
                         "median", "lower", "upper", "verdict"])
        for (key, metric), values in samples.items():
            med, lo, hi, result = bounds(metric, values)
            writer.writerow([*key, 64, 32, 32 if kind == "aa" else 64, metric, len(values),
                             *["NA" if x is None else f"{float(x):.8f}" for x in (med, lo, hi)],
                             result])


def verify(out, report_dir):
    a, aa = analyze(out / "aa", "aa")
    b, ab = analyze(out / "ab", "ab")
    require(a["builds"][0] == b["builds"][0], "baseline")
    check_environment(a["before"], b["before"])
    require(a["rounds"] == b["rounds"], "pair counts")
    precision, comparison = verdict(aa), verdict(ab)
    if a["rounds"] == 1:
        require(precision == "pass" and comparison != "hold", "second round required")
    report_dir.mkdir()
    report(aa, report_dir / "aa.csv", "aa")
    report(ab, report_dir / "ab.csv", "ab")
    result = dict(pairs=a["rounds"] * 12, aa=precision, ab=comparison,
                  decision=decide(precision, comparison))
    (report_dir / "decision.json").write_text(json.dumps(result, indent=2) + "\n")
    print(result)


def series(out, kind, paths, index):
    dest = out / kind
    if index == 0:
        dest.mkdir()
        info = dict(kind=kind, paths=[str(p.resolve()) for p in paths],
                    builds=identify(paths), records=[], before=environment())
    else:
        info = json.loads((dest / "measure.json").read_text())
    check_environment(info["before"], environment())
    require(set(CPUS) <= set(info["before"]["affinity"]), "affinity")
    for idx, seed, side, name in jobs(index+1):
        if idx != index:
            continue
        with (dest / name).open("xb") as f:
            subprocess.run([paths[side] / "target/release/writer-cost", str(seed)],
                           stdout=f, check=True, timeout=60)
        info["records"].append([name, sha256(dest / name)])
    info.update(rounds=index+1, after=environment())
    (dest / "measure.json").write_text(json.dumps(info, indent=2))
    _, samples = analyze(dest, kind)
    report(samples, dest / f"intervals-{(index+1)*12}.csv", kind)
    return verdict(samples)


def measure(base, new, out):
    out.mkdir()
    identify((base, new))
    aa = series(out, "aa", (base, base), 0)
    if aa != "pass":
        series(out, "aa", (base, base), 1)
    ab = series(out, "ab", (base, new), 0)
    if aa == "pass" and ab == "hold":
        series(out, "aa", (base, base), 1)
    if aa != "pass" or ab == "hold":
        series(out, "ab", (base, new), 1)
    verify(out, out / "report")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True)
    for func, names in ((build, ["source", "out"]), (measure, ["base", "new", "out"]),
                        (verify, ["out", "report_dir"])):
        command = commands.add_parser(func.__name__)
        command.set_defaults(func=func)
        for name in names:
            command.add_argument(name, type=Path)
    args = vars(parser.parse_args())
    args.pop("func")(**args)
