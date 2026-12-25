"""Regression tests for paired growable SS-STM measurements."""

import json
from pathlib import Path
import tempfile
import unittest

import growable_report as gg


def sample(key):
    app, mode, workers, engine, seed, series = key
    growing = mode == "growth"
    diag = series == "diagnostic"
    calls = 1024 if growing else 4096
    stats = dict.fromkeys(gg.COUNT, 0)
    stats.update(calls=calls, attempts=calls + int(growing), additions=int(growing),
                 management_attempts=2 * int(growing), resubmissions=int(growing))
    if diag:
        stats.update(cas=calls, validations=calls, scans=2 * calls,
                     management_cas=2 * int(growing))
    return dict(app=app, mode=mode, engine=engine, workers=workers, seed=seed, series=series,
                rounds=1, stats=stats, ns=2_000_000_000, initial_bytes=20, max_bytes=100,
                segment_bytes=20, peak_segments=2, worker_bytes=64,
                p99_ns=160 if series == "latency" else None)


class Growable(unittest.TestCase):
    def test_rotation_and_complete_archive(self):
        orders = {tuple(k[3] for k in list(gg.schedule(seed))[:3]) for seed in gg.SEEDS}
        self.assertEqual(len(orders), 6)
        rows = [json.dumps(sample(k)) for seed in gg.SEEDS for k in gg.schedule(seed)]
        self.assertEqual(len(rows), 864)
        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / "sample.jsonl"
            source.write_text("\n".join(rows))
            comparison = list(gg.compare(gg.load([source])))
            self.assertEqual(len(comparison), 48)
            self.assertTrue(all(r["grouped_over_rate"] == 1.0 for r in comparison))
            self.assertIn("16条件中", gg.report(comparison, "test", "fixture"))
            for invalid in (rows[:-1], rows[:2][::-1] + rows[2:], [rows[0]] + rows):
                source.write_text("\n".join(invalid))
                with self.assertRaises(ValueError):
                    gg.load([source])

    def test_inconsistent_counts_and_unmeasured_latency(self):
        for field in ("management_attempts", "resubmissions", "attempts", "conflicts", "additions"):
            row = sample(next(gg.schedule(1)))
            row["stats"][field] = 0 if row["stats"][field] else 1
            with self.assertRaises(ValueError):
                gg.validate(row)
        for key, value in [("ns", 1), ("rounds", 4), ("p99_ns", 4), ("peak_segments", 6)]:
            row = sample(next(gg.schedule(1)))
            row[key] = value
            with self.assertRaises(ValueError):
                gg.validate(row)

    def test_pair_before_taking_median(self):
        rows = {k: sample(k) for seed in gg.SEEDS for k in gg.schedule(seed)}
        for seed, a, b in zip(gg.SEEDS, [2, 2, 2, 10, 10, 10], [2, 2, 4, 4, 5, 5]):
            for engine, seconds in [("ss", a), ("grouped", b)]:
                rows["list", "growth", 1, engine, seed, "throughput"]["ns"] = seconds * 10**9
        result = next(gg.compare(rows))
        self.assertEqual(result["grouped_over_rate"], 1.5)
        self.assertGreater(result["grouped_over_rate_q3"], result["grouped_over_rate_q1"])
