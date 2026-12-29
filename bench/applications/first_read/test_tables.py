"""Offline fixtures in the shape of a decoded verified.json.gz."""
from itertools import combinations
import unittest

from . import design, observe, pmu, tables


def fixture(stage, blocks=4, study="single"):
    width = len(design.conditions(stage)) if stage == "screen" else 1
    n = len(design.ARMS[study])
    rows = []
    for i, plan in enumerate(design.tasks(study, stage, blocks)):
        spec = plan["spec"]
        samples = []
        for j, arm in enumerate(plan["order"]):
            start = ((i // width * n + j) * width + i % width) * 200_000_000
            calls = observe.CALLS * spec["workers"]
            stamp = spec["suite"] == "stamp"
            seed = spec["seed"] if spec.get("app") in ("intruder", "vacation") else 0
            sample = dict(arm=arm, start=start, end=start + 160_000_000, rate=calls * 10,
                          p99=100 if spec["mode"] == "all" else None,
                          input_sha256=f"{seed:064x}" if stamp else None, units=calls,
                          success=calls, calls=calls, limits=0, attempts=calls, conflicts=0)
            if stage == "pmu":
                k = plan["block"]
                counts = dict.fromkeys(pmu.EVENTS, calls * k)
                counts["cache-misses"] = 0
                sample.update(counts=counts, elapsed_ns=100_000_000, runtime_ns=90_000_000 + k * 2_000_000)
            if stage == "contend":
                sample.update(elapsed_ns=100_000_000, overlap_ns=80_000_000)
            samples.append(sample)
        rows.append(dict(plan=plan, results=samples, retries=0))
    env = dict(comparison=study, suite=stage, pairs=blocks, windows=1, clocksource="hpet",
               processes=len(rows) // width * n)
    return dict(stage=stage, study=study, layout="normal", blocks=blocks, results=rows,
                header="a"*64, source="b"*64, binary="c"*64, short="d"*64,
                environment=env, perf="perf version 6" if stage == "pmu" else None)


class Tables(unittest.TestCase):
    def test_paired_ratios_deltas_and_strict_wins(self):
        info = fixture("screen", 12)
        for row in info["results"]:
            k = row["plan"]["block"]
            samples = {s["arm"]: s for s in row["results"]}
            left, right = samples["ordered"], samples["fast"]
            if row["plan"]["spec"]["mode"] == "all":
                left.update(p99=10 * k)
                right.update(p99=k * k, rate=1)
            else:
                left.update(rate=k, success=50, units=100, calls=1000, limits=5, conflicts=40, attempts=1035)
                right.update(rate=k * k, success=80 + 2*k, units=200,
                             calls=2000, limits=k, conflicts=8*k, attempts=2000 + 7*k)
        rows = tables.summary(info)
        self.assertEqual(len(rows), len(design.APPS) * 6)
        row = rows[0]
        self.assertEqual(tuple(row[k] for k in tables.stats.KEY), ("stamp", "labyrinth", 1, "ss", 7))
        self.assertEqual((row["left"], row["right"], row["n"]), ("ordered", "fast", 12))
        for key, expected in (("speed", (6.5, 3, 10, 11)), ("p99", (.65, .3, 1., 9)),
                              ("success", (-.035, -.07, 0., 2)), ("limit", (-.00175, -.0035, 0., 9))):
            for suffix, value in zip(("", "_low", "_high", "_wins"), expected, strict=True):
                self.assertAlmostEqual(row[key + suffix], value)

    def test_short_trials_and_all_arm_pairs(self):
        for study, arms in design.ARMS.items():
            n = len(arms)
            rows = tables.summary(fixture("synth", n, study))
            pairs = list(combinations(design.ARMS[study], 2))
            self.assertEqual([(r["left"], r["right"]) for r in rows], pairs * len(design.conditions("synth")))
            for row in rows:
                self.assertEqual((row["input"], row["n"]), ("-", n))
                for key in ("speed", "p99", "success", "limit"):
                    self.assertIsNone(row[key + "_low"])
                    self.assertIsNone(row[key + "_high"])
                    self.assertEqual(row[key + "_wins"], 0)

    def test_contended_increments_include_exhausted_requests(self):
        info = fixture("contend", 6, "compact")
        calls = 7 * observe.CALLS
        for row in info["results"]:
            for sample in row["results"]:
                if sample["arm"] == "solo":
                    sample.update(success=calls-1, limits=1, conflicts=9, attempts=calls+8, rate=(calls-1)*10)
        pairs = [r for r in tables.summary(info) if (r["left"], r["right"]) == ("ordered", "solo")]
        self.assertEqual(len(pairs), 2)
        for pair in pairs:
            self.assertAlmostEqual(pair["success"], -1/calls)
            self.assertAlmostEqual(pair["limit"], 1/calls)
        for changes in (dict(success=calls), dict(units=calls+1), dict(attempts=calls+9),
                        dict(conflicts=7, attempts=calls+6)):
            sample = next(s for s in info["results"][0]["results"] if s["arm"] == "solo")
            original = sample.copy()
            sample.update(changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                tables.validate(info)
            sample.update(original)

    def test_contended_timing_must_explain_rate_and_fit_the_process(self):
        for field in ("overlap_ns", "elapsed_ns"):
            info = fixture("contend", 6, "compact")
            del info["results"][0]["results"][0][field]
            with self.subTest(missing=field), self.assertRaises(ValueError):
                tables.validate(info)
        calls = 7 * observe.CALLS
        for change in (dict(overlap_ns=0), dict(overlap_ns=True), dict(overlap_ns=100_000_001),
                       dict(elapsed_ns=0), dict(elapsed_ns=100_000_000.0),
                       dict(elapsed_ns=200_000_000, rate=calls*5), dict(rate=calls*10-1),
                       dict(success=0, limits=calls, conflicts=8*calls, attempts=8*calls),
                       dict(p99=100_000_001), dict(runtime_ns=1), dict(counts={})):
            info = fixture("contend", 6, "compact")
            info["results"][1]["results"][0].update(change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                tables.validate(info)
        for stage in ("synth", "screen", "pmu"):
            info = fixture(stage)
            info["results"][0]["results"][0]["overlap_ns"] = 1
            with self.subTest(stage=stage), self.assertRaisesRegex(ValueError, "overlap"):
                tables.validate(info)

    def test_conflicts_remain_invalid_for_uncontended_cases(self):
        info = fixture("synth")
        for row in info["results"][:2 * len(design.conditions("synth"))]:
            sample = row["results"][0]
            sample.update(conflicts=1, attempts=sample["calls"]+1)
            with self.subTest(spec=row["plan"]["spec"]), self.assertRaisesRegex(ValueError, "conflict"):
                tables.validate(info)
            sample.update(conflicts=0, attempts=sample["calls"])

    def test_counters_per_success_and_unclipped_coverage(self):
        rows = tables.counters(fixture("pmu", 24))
        self.assertEqual(len(rows), 28)
        for row in rows:
            self.assertEqual((row["branch-misses"], row["branch-misses_low"], row["branch-misses_high"]),
                             (12.5, 7, 18))
            self.assertEqual(row["cache-misses"], 0)
            self.assertAlmostEqual(row["coverage"], 1.15)
            self.assertEqual((row["coverage_min"], row["coverage_max"]), (.92, 1.38))
        with self.assertRaises(ValueError):
            tables.summary(fixture("pmu"))
        with self.assertRaises(ValueError):
            tables.counters(fixture("synth"))

    def test_wrong_task_or_arm_order(self):
        for fault in ("extra", "missing", "duplicate", "block", "workers", "order", "arm", "short", "long"):
            info = fixture("synth")
            rows = info["results"]
            first = rows[0]
            if fault == "extra":
                rows.append(first)
            elif fault == "missing":
                rows.pop()
            elif fault == "duplicate":
                rows[1] = first
            elif fault == "block":
                first["plan"]["block"] = True
            elif fault == "workers":
                first["plan"]["spec"]["workers"] = 1.0
            elif fault == "order":
                first["plan"]["order"].reverse()
                first["results"].reverse()
            elif fault == "arm":
                first["results"].reverse()
            elif fault == "short":
                first["results"].pop()
            else:
                first["results"].append(first["results"][0])
            with self.subTest(fault=fault), self.assertRaises(ValueError):
                tables.summary(info)

    def test_process_order_inputs_and_retries(self):
        for stage in ("synth", "screen"):
            info = fixture(stage)
            rows = info["results"]
            width = len(design.APPS) if stage == "screen" else 1
            for row in rows[:width]:
                row["retries"] = 1
            with self.assertRaises(ValueError):
                tables.validate(info)
            info["environment"]["processes"] += 2
            tables.validate(info)
            last = rows[width - 1]["results"][0]
            rows[0]["results"][1]["start"] = last["end"] - 1
            with self.subTest(stage=stage), self.assertRaises(ValueError):
                tables.validate(info)
        info = fixture("screen")
        rows = info["results"]
        rows[1]["retries"] = 1
        with self.assertRaises(ValueError):
            tables.validate(info)
        rows[1]["retries"] = 0
        for s in rows[len(design.APPS)]["results"]:
            s["input_sha256"] = "f"*64
        with self.assertRaises(ValueError):
            tables.validate(info)

    def test_invalid_measurements(self):
        for changes in (dict(rate=float("nan")), dict(rate=float("inf")), dict(rate=True),
                        dict(rate=0), dict(rate=1e308), dict(p99=1), dict(start=-1), dict(end=0),
                        dict(end=149_999_999), dict(input_sha256="x"),
                        dict(units=0), dict(success=2**64), dict(calls=1.0), dict(attempts=0),
                        dict(conflicts=False), dict(limits=1, attempts=1_399_999), dict(counts={})):
            info = fixture("screen")
            info["results"][0]["results"][0].update(changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                tables.summary(info)
        info = fixture("synth")
        info["results"][1]["results"][1]["p99"] = None
        with self.assertRaises(ValueError):
            tables.validate(info)

    def test_invalid_pmu_sample(self):
        for field, value in (("runtime_ns", 0), ("elapsed_ns", 1), ("rate", 1), ("cycles", 0),
                             ("branches", False), ("cache-misses", -1), ("instructions", 2**64),
                             ("foreign", 4), ("branch-misses", None)):
            info = fixture("pmu")
            sample = info["results"][0]["results"][0]
            target = sample if field in sample else sample["counts"]
            if value is None:
                del target[field]
            else:
                target[field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                tables.counters(info)

    def test_csv_preserves_first_row_order(self):
        self.assertEqual(tables.csv_bytes([dict(z="a,b", a=None), dict(a=2, z=3)]),
                         b'z,a\n"a,b",\n3,2\n')
        with self.assertRaises(ValueError):
            tables.csv_bytes([dict(z=1), dict(a=2)])
