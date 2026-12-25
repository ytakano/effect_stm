"""Recheck both STAMP archives and pair direct version grouping with historical engines."""

import argparse
import csv
import io
import sys
from pathlib import Path
from statistics import median

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from bench.stamp import runner, schedule

HISTORY = "72ad07fc1a4234f39236a1dcbfa146bee1be6f3b"
ENGINE = "ss-grouped"
require = runner.require


def check_preflight(preflight, binding, grouped):
    require(preflight["hx90"]["ok"]
            and preflight["audit"]["binary_sha256"] == binding["binary_sha256"]
            and runner.environment(preflight["probes"]) == binding["environment"]
            and preflight["recording_windows"] == (48 if grouped else 224),
            "incomplete preflight evidence")
    if grouped:
        require(preflight["audit"]["grouped_apps"] == 2, "missing grouped application evidence")


def archive(root, grouped):
    plan = schedule.version_groups() if grouped else schedule.groups()
    manifest = runner.read(root / "manifest.gz")
    completion = runner.read(root / "completion.gz")
    binding = manifest["binding"]
    require(manifest["plan"] == plan and binding["cases_sha256"] == runner.sha(runner.packed(plan)),
            "unexpected run schedule")
    require(grouped or manifest["revision"] == HISTORY, "wrong historical revision")
    require(binding["format"] == ("stamp-groups-v1" if grouped else "stamp-v1")
            and binding["attempts"] == 8 and binding["duration_ns"] == 2_000_000_000
            and binding["version_bits"] == 64, "incompatible configuration")
    require(completion["groups"] == len(plan) and completion["rows"] == sum(map(len, plan))
            and completion["hx90"]["ok"] and manifest["preflight"]["hx90"]["ok"],
            "incomplete run")
    check_preflight(manifest["preflight"], binding, grouped)
    for path in root.glob("preflight-*.gz"):
        check_preflight(runner.read(path), binding, grouped)
    rows = []
    for index, cases in enumerate(plan):
        path = runner.latest(root, index)
        require(path is not None, f"missing group {index}")
        record = runner.read(path)
        for row in runner.validate(record, cases, binding):
            if grouped:
                schedule.check_backend(row)
            row.pop("traces")
            rows.append(row)
    require(schedule.csv_summary(rows).encode() == (root / "summary.csv").read_bytes(),
            "recomputed CSV differs from archive")
    return manifest, rows


def metrics(row):
    data = schedule._metrics(row)
    c = row["counts"]
    data["reset_fraction"] = c["reset_ns"] / row["workers"][0]["elapsed_ns"]
    return data


def paired(current, baseline):
    """Equal weight per main seed. Missing denominators are never imputed."""
    seeds = schedule.MAIN
    require(set(current) == set(baseline) == set(seeds), "missing main seed")
    result = {}
    for key in ("rate", "success_rate", "completed_round_rate", "round_mean_ns",
                "success_fraction", "conflict_fraction", "limit_fraction", "attempts_per_call",
                "jain", "reset_fraction", "all_p99_ns", "committed_p99_ns", "all_n"):
        a = [current[s][key] for s in seeds]
        b = [baseline[s][key] for s in seeds]
        ratio = [schedule._ratio(x, y) for x, y in zip(a, b)]
        for prefix, values in (("new", a), ("old", b), ("ratio", ratio)):
            stats = schedule._quartiles(values)
            result[f"{prefix}_{key}"] = stats[1]
            if key in ("rate", "all_p99_ns", "success_rate", "completed_round_rate"):
                result[f"{prefix}_{key}_q1"] = stats[0]
                result[f"{prefix}_{key}_q3"] = stats[2]
                result[f"{prefix}_{key}_n"] = sum(x is not None for x in values)
    return result


def compare(before, after):
    values = {}
    hashes = {}
    for row in before + after:
        c, details = row["case"], row["details"]
        key = c["app"], c["variant"], c["workers"], c["series"]
        sample = key[:3] + (c["seed"],)
        inputs = details["input_sha256"], details["units_per_round"]
        require(hashes.setdefault(sample, inputs) == inputs, f"input changed {sample}")
        if c["seed"] not in schedule.MAIN or c["series"] == "impact":
            continue
        engines = values.setdefault(key, {})
        runs = engines.setdefault(c["engine"], {})
        require(c["seed"] not in runs, f"duplicate seed {sample}")
        runs[c["seed"]] = metrics(row)
    out = []
    for (app, variant, workers, series), engines in sorted(values.items()):
        current = engines.pop(ENGINE)
        rank = 1 + sum(median(d["rate"] for d in runs.values()) >
                       median(d["rate"] for d in current.values()) for runs in engines.values())
        for name, runs in sorted(engines.items()):
            out.append(dict(app=app, variant=variant, workers=workers, series=series,
                            actual_backend=ENGINE if app in ("kmeans", "labyrinth") else "ss",
                            reference=name, rate_rank=rank, engines=len(engines) + 1,
                            **paired(current, runs)))
    return out


def csv_data(rows):
    output = io.StringIO()
    writer = csv.DictWriter(output, fieldnames=tuple(rows[0]), lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)
    return output.getvalue()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("historical", type=Path)
    parser.add_argument("current", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    old, before = archive(args.historical, False)
    new, after = archive(args.current, True)
    require(old["binding"]["environment"] == new["binding"]["environment"],
            "machine or clock changed")
    rows = compare(before, after)
    require(len(rows) == 464, "incomplete comparison")
    args.output.mkdir(parents=True, exist_ok=True)
    (args.output / "comparison.csv").write_text(csv_data(rows), encoding="utf-8")
    print(f'{old["revision"]} → {new["revision"]}, {len(rows)} comparisons')


if __name__ == "__main__":
    main()
