import csv
from fractions import Fraction
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import run
else:
    import run


class Comparison(unittest.TestCase):
    def test_interpolation_and_missing(self):
        self.assertEqual(run.quantile([1, 3], 99), Fraction("2.98"))
        self.assertIsNone(run.quantile([], 99))
        self.assertIsNone(run.change("ratio", 0, 3))
        self.assertIsNone(run.change("difference", 3, None))
        self.assertEqual(run.change("difference", 4, 1), -3)

    def test_exact_boundaries(self):
        base = run.quantile([197, 257], 99)
        candidate = run.quantile([192, 270], 99)
        self.assertEqual((base, candidate), (Fraction("256.4"), Fraction("269.22")))
        self.assertEqual(run.change("ratio", base, candidate), Fraction(21, 20))
        self.assertEqual(run.change("ratio", 100, 97), Fraction(97, 100))
        worker = dict(ok=1, attempts=3, conflicts=2, success_ns=[], limit_ns=[])
        row = dict(timed=False, elapsed_ns=3, workers=[worker, worker])
        result = run.metrics(row, 2, 6, 1, False)
        self.assertEqual(result["throughput"], Fraction(2 * 10**9, 3))
        self.assertEqual(result["success_rate"], Fraction(1, 3))

    def test_counters_and_latency(self):
        worker = dict(ok=1, attempts=9, conflicts=8, success_ns=[2], limit_ns=[4])
        row = dict(timed=True, elapsed_ns=7, workers=[worker])
        with self.assertRaisesRegex(ValueError, "single-worker"):
            run.metrics(row, 1, 2, 8, True)
        row["workers"].append(worker)
        metrics = run.metrics(row, 2, 4, 8, True)
        self.assertEqual(metrics["latency_success_rate"], 0.5)
        self.assertEqual(metrics["success_p99_ns"], 2)
        self.assertEqual(metrics["limit_p99_ns"], 4)
        for key, value in (("ok", 2), ("attempts", 8), ("conflicts", 7),
                           ("success_ns", []), ("limit_ns", [6])):
            with self.subTest(key=key), self.assertRaises(ValueError):
                run.metrics(dict(row, workers=[worker, dict(worker, **{key: value})]), 2, 4, 8, True)

    @patch.object(run, "SAMPLES", 1)
    @patch.object(run, "BACKENDS", ["tl2-bounded"])
    def test_paired_summary_and_integrity(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            meta = dict(requests=2, cpus=[1, 3], control_cpu=4, management_cpu=1, programs={}, runs=[])
            for seed, side in run.schedule():
                path = out / f"{seed:02}-{side}.jsonl"
                # Ratios alternate 1 and 3; the ratio of medians is different.
                ns = 100 if side == "candidate" else (100 if seed % 2 else 300)
                rows = [dict(requests=2, cpus=[1, 3], control_cpu=4, seed=seed, programs={})]
                for limit in (1, 8):
                    common = dict(backend="tl2-bounded", limit=limit)
                    for n in (1, 2):
                        for operation in ("sum", "replace_pair"):
                            for timed in (False, True):
                                worker = dict(ok=2//n, attempts=2//n, conflicts=0, limit_ns=[],
                                              success_ns=[5] * (2//n) if timed else [])
                                workers = [worker] * n
                                if timed and side == "candidate" and n == 2:
                                    workers[1] = dict(ok=0, attempts=limit, conflicts=limit,
                                                      limit_ns=[4], success_ns=[])
                                rows.append(dict(common, operation=operation, elapsed_ns=ns,
                                                 timed=timed, workers=workers))
                    rows.append(dict(common, **{k: [5] for k in run.PHASES}))
                path.write_text("".join(json.dumps(row) + "\n" for row in rows))
                meta["runs"].append(dict(seed=seed, side=side, sha256=run.sha256(path)))
            (out / "metadata.json").write_text(json.dumps(meta))
            run.summarize(out)
            with (out / "summary.csv").open() as f:
                result = {(r["metric"], r["series"]): r for r in csv.DictReader(f)}
            self.assertEqual(float(result["throughput", "ratio"]["median"]), 2)
            self.assertEqual(float(result["success_rate", "difference"]["median"]), 0)
            self.assertEqual(float(result["latency_success_rate", "difference"]["median"]), -0.5)
            self.assertEqual(result["latency_success_rate", "difference"]["median_exact"], "-1/2")
            self.assertEqual(result["limit_p99_ns", "ratio"]["median_exact"], "NA")
            self.assertNotIn(("latency_success_rate", "ratio"), result)
            self.assertEqual(result["limit_p99_ns", "ratio"]["missing"], "12")
            for changes in (dict(cpus=[3, 1]), dict(control_cpu=1), dict(seed=0)):
                rows[0].update(changes)
                path.write_text("".join(json.dumps(row) + "\n" for row in rows))
                with self.assertRaisesRegex(ValueError, "digest"):
                    run.summarize(out)
                with self.assertRaisesRegex(ValueError, "inputs"):
                    run.validate(path, seed, meta)
                rows[0]["cpus"] = meta["cpus"]
                rows[0]["control_cpu"] = meta["control_cpu"]


if __name__ == "__main__":
    unittest.main()
