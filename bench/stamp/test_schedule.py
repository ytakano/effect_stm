"""Independent checks of STAMP grouping, pairing, and missing observations."""

import csv
import io
import unittest
from collections import Counter
from itertools import permutations

if __package__:
    from . import schedule
else:
    import schedule


def row(engine="global", seed=1, rate=100, p99=100, mode="none", series="throughput"):
    def latency(n):
        value = p99 if n else None
        return dict(n=n, p50=value, p95=value, p99=value, mean=value, max=value)

    n = 0 if mode == "none" or p99 is None else 8 if mode == "sample" else 64
    return {
        "case": dict(app="labyrinth", variant=1, workers=7, engine=engine, seed=seed,
                     mode=mode, series=series),
        "counts": dict(units=40, success=30, calls=64, attempts=80, conflicts=16,
                       limits=0, eligible=0, leaders=0, members=0, rounds=2, round_ns=400),
        "rate": rate, "success_rate": rate * 0.75, "jain": 0.8,
        "latency": dict(all=latency(n), committed=latency(n), reply=latency(0)),
        "details": {"reroutes": 12},
    }


def metric(rows, name, **filters):
    results = list(csv.DictReader(io.StringIO(schedule.csv_summary(rows))))
    (match,) = [entry for entry in results if entry["metric"] == name
                and all(entry[k] == v for k, v in filters.items())]
    return match


class Schedule(unittest.TestCase):
    def test_grouped_plan_and_fallback(self):
        groups = schedule.version_groups()
        cases = [c for g in groups for c in g]
        self.assertEqual(len(groups), 408)
        self.assertEqual(Counter(c["series"] for c in cases),
                         dict(throughput=256, latency=128, impact=72))
        self.assertEqual({c["engine"] for c in cases}, {"ss-grouped"})
        self.assertEqual([dict(c, engine="ss") for c in cases],
                         [c for g in schedule.groups() for c in g if c["engine"] == "ss"])
        item = dict(case=dict(app="vacation"), details=dict(backend="ss", version_groups=0, grouped_words=0))
        schedule.check_backend(item)
        item["case"]["app"] = "labyrinth"
        with self.assertRaises(ValueError):
            schedule.check_backend(item)

    def test_full_plan(self):
        groups = schedule.groups()
        self.assertEqual(schedule.groups(), groups)
        self.assertEqual(len(groups), 696)
        cases = [case for group in groups for case in group]
        self.assertEqual(len({tuple(sorted(c.items())) for c in cases}), 4648)
        self.assertEqual(Counter(c["series"] for c in cases),
                         dict(throughput=2944, latency=768, impact=936))
        self.assertEqual({c["workers"] for c in cases}, {1, 3, 5, 7})
        self.assertEqual({c["app"] for c in cases}, {"vacation", "intruder", "labyrinth", "kmeans"})
        for group in groups:
            first = group[0]
            for key in ("app", "variant", "workers", "series", "seed"):
                self.assertEqual({c[key] for c in group}, {first[key]})
            engines = {c["engine"] for c in group}
            if first["series"] == "impact":
                self.assertEqual((first["workers"], first["variant"]), (7, 1))
                self.assertEqual(len(engines), 1)
                self.assertEqual(len(group), 3)
            else:
                self.assertIn(first["seed"], {101, 102, 1, 2, 3, 4, 5, 6})
                if first["series"] == "throughput":
                    self.assertEqual(len(engines), 13 if first["variant"] else 10)
                    self.assertEqual({c["mode"] for c in group}, {"none"})
                    self.assertIn("mutex", engines)
                else:
                    self.assertEqual(first["variant"], 1)
                    self.assertEqual({c["mode"] for c in group}, {"all"})
                    self.assertEqual(engines, {"ss", "ss-single", "ss-multi",
                                               "norec", "norec-single", "norec-multi"})

    def test_six_mode_permutations_for_every_engine(self):
        orders = Counter()
        for group in schedule.groups():
            c = group[0]
            if c["series"] == "impact":
                self.assertIn(c["seed"], range(301, 307))
                orders[c["app"], c["engine"], tuple(x["mode"] for x in group)] += 1
        expected = Counter((app, engine, order) for app in schedule.APPS
                           for engine in schedule.ENGINES
                           for order in permutations(("none", "all", "sample")))
        self.assertEqual(orders, expected)

    def test_main_uses_three_rotations_and_their_reverses(self):
        for series, variant in (("throughput", 0), ("throughput", 1), ("latency", 1)):
            orders = [[c["engine"] for c in group] for group in schedule.groups()
                      if group[0]["app"] == "vacation" and group[0]["workers"] == 7
                      and group[0]["series"] == series and group[0]["variant"] == variant
                      and group[0]["seed"] in range(1, 7)]
            self.assertEqual(len(orders), 6)
            self.assertEqual(len({tuple(o) for o in orders[::2]}), 3)
            for direct, reverse in zip(orders[::2], orders[1::2]):
                self.assertEqual(direct, reverse[::-1])
                self.assertIn(direct, [(orders[0] * 2)[i:i+len(direct)]
                                       for i in range(len(direct))])

    def test_pair_before_aggregation_and_separate_pilots(self):
        rows = []
        for seed, a, b in [(1, 10, 10), (2, 6, 2), (3, 12, 3), (4, 1, 0), (101, 50, 1)]:
            rows.extend([row("global", seed, a), row("mutex", seed, b)])
        result = metric(rows, "rate_vs_mutex", engine="global", phase="main")
        self.assertEqual((result["n"], result["missing"]), ("3", "1"))
        self.assertEqual((result["q1"], result["median"], result["q3"]), ("2.0", "3.0", "3.5"))
        self.assertEqual(result["by_seed"], "1=1.0 2=3.0 3=4.0 4=NA")
        self.assertEqual(metric(rows, "rate_vs_mutex", engine="global", phase="pilot")["median"], "50.0")
        self.assertEqual(metric(rows, "conflict_fraction", engine="mutex", phase="main")["median"], "NA")
        self.assertEqual(schedule.summary(rows), schedule.summary(list(reversed(rows))))
        with self.assertRaises(ValueError):
            schedule.summary(rows + rows[:1])

    def test_latency_uses_corresponding_direct_engine(self):
        rows = [row(engine, p99=p99, mode="all", series="latency")
                for engine, p99 in [("ss", 40), ("norec", 80), ("ss-multi", 50)]]
        self.assertEqual(metric(rows, "all_p99_ns_delta_vs_ss", engine="ss-multi")["median"], "10.0")
        self.assertEqual(metric(rows, "reply_p99_ns", engine="ss-multi")["median"], "NA")
        self.assertEqual(metric(rows, "detail_reroutes", engine="ss-multi")["median"], "12.0")

    def test_impact_handles_missing_samples_and_thresholds(self):
        for rate, p99, expected in [(95, 110, "pass"), (94, 100, "fail"), (100, 89, "fail"),
                                    (100, None, "insufficient")]:
            rows = [row(seed=seed, series="impact", mode=mode,
                        rate=rate if mode == "sample" else 100,
                        p99=p99 if mode == "sample" else 100)
                    for seed in range(301, 307) for mode in ("sample", "none", "all")]
            result = metric(rows, "p99_relative_error", mode="sample")
            self.assertEqual(result["sampling_check"], expected)
            self.assertEqual(result["missing"], "6" if p99 is None else "0")
            self.assertIn(expected, schedule.summary(rows))
        self.assertEqual(metric([row()], "rate_vs_mutex")["missing"], "1")


if __name__ == "__main__":
    unittest.main()
