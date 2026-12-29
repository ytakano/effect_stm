"""Explore STAMP throughput with worker counts selected separately for each arm."""
import argparse
from math import isfinite
from pathlib import Path
from statistics import median

from ..records import require
from . import eligibility, stamp_mutex, tables
from .design import LAYOUTS

WORKERS = (1, 3, 5, 7)
METRICS = ("speed", "rate", "success_rate")
SELECT = range(1, 7)
EVALUATE = range(7, 13)


def _choose(groups, layout, arm, metric):
    scores = {}
    for workers in WORKERS:
        samples = groups[workers]
        for seed in (*SELECT, *EVALUATE):
            sample = samples.get((layout, arm, seed), {})
            value = sample.get(metric)
            success = sample.get("success_fraction")
            require(value is not None and isfinite(value) and value > 0
                    and success is not None and 0 <= success <= 1,
                    f"invalid {metric} or success fraction at {layout}/{arm}/{workers}/{seed}")
        scores[workers] = median(samples[layout, arm, seed][metric] for seed in SELECT)
    return max(WORKERS, key=lambda n: (scores[n], -n))


def summarize(cases):
    require(cases.keys() == set(stamp_mutex.APPS), "incomplete STAMP cases")
    rows = []
    for app, variant in sorted({(a, v) for a, v, _ in stamp_mutex.APPS}):
        groups = {n: cases[app, variant, n] for n in WORKERS}
        for layout in LAYOUTS:
            for metric in METRICS:
                chosen = {arm: _choose(groups, layout, arm, metric) for arm in stamp_mutex.ARMS}
                held = {arm: [groups[n][layout, arm, seed] for seed in EVALUATE]
                        for arm, n in chosen.items()}
                for left, right in (("mutex", "ordered"), ("mutex", "matched"), ("mutex", "matched-ro"),
                                    ("ordered", "matched"), ("ordered", "matched-ro")):
                    pairs = list(zip(held[left], held[right], strict=True))
                    stats = stamp_mutex.paired_stats(metric, [(a[metric], b[metric]) for a, b in pairs])
                    delta = median(b["success_fraction"] - a["success_fraction"] for a, b in pairs)
                    scale = 10**9 if metric == "speed" else 1
                    rows.append(dict(app=app, variant=variant, layout=layout, metric=metric,
                                     left=left, right=right, left_workers=chosen[left],
                                     right_workers=chosen[right], n=stats["n"],
                                     left_per_s=float(scale * stats["mutex"]),
                                     right_per_s=float(scale * stats["stm"]),
                                     ratio=float(stats["median"]), wins=stats["wins"],
                                     success_delta=float(delta)))
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, help="write a new CSV instead of checking the saved one")
    args = parser.parse_args()
    data = eligibility.DATA
    report = tables.csv_bytes(summarize(eligibility._stamp(data / "stamp-mutex")))
    if args.out is None:
        require((data / "worker-choice.csv").read_bytes() == report, "different worker-choice.csv")
    else:
        with args.out.open("xb") as output:
            output.write(report)


if __name__ == "__main__":
    main()
