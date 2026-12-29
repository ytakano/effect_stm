"""Apply the predeclared Mutex criteria to complete STAMP and parallel replay blocks."""
import argparse
from collections import defaultdict
from fractions import Fraction
import gzip
from pathlib import Path

from ..records import decode, require, unseal
from . import run, stamp_mutex, tables
from .design import LAYOUTS
from .shared_graph import capture, driver

DATA = Path(__file__).resolve().parent / "data"
BLOCKS = 12
FILES = ("conditions.csv", "comparisons.csv")


def _throughput(counts, arm, speed, success, rate=None, success_rate=None):
    # Keep exact fractions through paired subtraction, especially at the 1 pp boundary.
    return dict(speed=speed, rate=rate, success_rate=success_rate, success_fraction=success,
                limit_fraction=None if arm == "mutex" else Fraction(counts["limits"], counts["calls"]),
                conflicts=counts["conflicts"], attempts=counts["attempts"])


def _stamp(directory):
    cases = {case: defaultdict(dict) for case in stamp_mutex.APPS}
    seen = {}
    for layout in LAYOUTS:
        path = directory / f"{layout}.json.gz"
        require(stamp_mutex.verified_summary(path) == (directory / f"{layout}.csv").read_bytes(),
                "different STAMP Mutex summary")
        data = unseal(decode(gzip.decompress(path.read_bytes())))
        header = data["header"]
        require(header["layout"] == layout and header["blocks"] == BLOCKS, "wrong STAMP layout or blocks")
        # verified_summary checks that each index ends with a complete successful retry.
        # Discard every arm from earlier retries, even if that arm itself succeeded.
        last = {r["id"][0]: r["id"][1] for r in data["records"]}
        for record in data["records"]:
            index, retry, arm = record["id"]
            if retry != last[index]:
                continue
            for row in record["raw"]["data"]:
                case, counts, details = row["case"], row["counts"], row["details"]
                run.input_check(seen, dict(case, suite="stamp"), details)
                group = cases[case["app"], case["variant"], case["workers"]]
                sample = group[layout, arm, case["seed"]]
                if case["mode"] == "all":
                    sample["p99"] = row["latency"]["all"]["p99"]
                else:
                    units = counts["rounds"] * details["units_per_round"]
                    speed = Fraction(units, counts["round_ns"]) if units else None
                    sample.update(_throughput(counts, arm, speed, Fraction(counts["success"], counts["units"]),
                                              row["rate"], row["success_rate"]))
    return cases


def _graph(directory):
    driver.verify(directory)
    data = unseal(decode(gzip.decompress((directory / "samples.json.gz").read_bytes())))
    config = data["config"]
    expected = {f"{case}-w{n}" for case in capture.CASES for n in capture.WORKERS}
    require(config["layouts"] == list(LAYOUTS) and config["blocks"] == BLOCKS
            and config["rounds"].keys() == expected, "incomplete parallel replay plan")
    cases = defaultdict(lambda: defaultdict(dict))
    for record in data["samples"]:
        job, row = record["job"], record["row"]
        app, variant, _ = job["case"].split("-")
        arm = job["arm"]
        sample = cases[app, variant, row["workers"]][job["layout"], arm, job["block"]]
        if job["mode"] == "all":
            sample["p99"] = row["p99_ns"]
        else:
            # The verifier requires all requests to succeed. Replays have no restoration phase.
            sample.update(_throughput(row, arm, Fraction(row["successful"], row["elapsed_ns"]), 1))
    return cases


def _compare(samples, layout, left, right):
    pairs = [(samples[layout, left, b], samples[layout, right, b]) for b in range(1, BLOCKS+1)]

    def stats(metric):
        return stamp_mutex.paired_stats(metric, [(a[metric], b[metric]) for a, b in pairs])

    result = dict(layout=layout, left=left, right=right)
    for key in ("speed", "p99"):
        values = stats(key)
        if key == "speed":
            result["n"] = values["n"]
        result[key] = values["median"]
        result[key+"_low"], result[key+"_high"] = values["low"], values["high"]
    for key in ("success_fraction", "limit_fraction", "rate", "success_rate"):
        result[key.removesuffix("_fraction")] = stats(key)["median"]
    conflicts = sum(b["conflicts"] for _, b in pairs)
    attempts = sum(b["attempts"] for _, b in pairs)
    result.update(conflict_blocks=sum(b["conflicts"] > 0 for _, b in pairs),
                  conflicts=conflicts, attempts=attempts, conflicts_per_attempt=conflicts/attempts)
    return {k: float(v) if isinstance(v, Fraction) else v for k, v in result.items()}


def classify(workers, comparisons):
    """Return status and qualifying arms for one condition across the three layouts."""
    if workers == 1:
        return "control", ""
    groups = defaultdict(list)
    for row in comparisons:
        if row["left"] == "mutex":
            if row["n"] != BLOCKS:
                return "hold", ""
            groups[row["right"]].append(row)
    require(groups, "missing Mutex comparisons")
    qualifying = []
    for arm, rows in groups.items():
        require(sorted(r["layout"] for r in rows) == sorted(LAYOUTS), "missing or duplicate layout")
        if (all(r["speed"] > 1.03 and r["success"] >= -0.01 and r["conflict_blocks"] >= 6 for r in rows)
                and sum(r["speed_low"] > 1 for r in rows) >= 2):
            qualifying.append(arm)
    if qualifying:
        return "eligible", " ".join(qualifying)
    if all(r["speed"] <= 1.03 for rows in groups.values() for r in rows):
        return "excluded", ""
    return "hold", ""


def summarize(data=DATA):
    conditions, comparisons = [], []
    for suite, arms, cases in (("stamp", stamp_mutex.ARMS, _stamp(data / "stamp-mutex")),
                               ("shared-graph", driver.ARMS, _graph(data / "shared-graph"))):
        for (app, variant, workers), samples in sorted(cases.items()):
            axes = dict(suite=suite, app=app, variant=str(variant), workers=workers)
            rows = [dict(axes, **_compare(samples, layout, left, right))
                    for left in ("mutex", "ordered") for right in arms[1:] if left != right
                    for layout in LAYOUTS]
            status, qualifying = classify(workers, rows)
            conditions.append(dict(axes, status=status, qualifying=qualifying))
            comparisons.extend(rows)
    return conditions, comparisons


def verified(data=DATA):
    reports = summarize(data)
    for name, rows in zip(FILES, reports, strict=True):
        require((data / "eligibility" / name).read_bytes() == tables.csv_bytes(rows), f"different {name}")
    return reports


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, help="write both CSVs to a new directory instead of checking them")
    args = parser.parse_args()
    if args.out is None:
        verified()
    else:
        reports = summarize()
        args.out.mkdir(parents=True)
        for name, rows in zip(FILES, reports, strict=True):
            (args.out / name).write_bytes(tables.csv_bytes(rows))


if __name__ == "__main__":
    main()
