import json
from fractions import Fraction
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from . import run


class Comparison(unittest.TestCase):
    def row(self):
        worker = dict(ok=10000, attempts=10000, success=[], failed=[])
        return dict(backend=run.BACKENDS[0], workload="hot-inc", max_attempts=8,
                    version_bits=64, writer_id_bits=32, seed=1, timed=False,
                    requests_per_worker=10000, elapsed_ns=50000, workers=[worker])

    def test_identity_and_conflicts(self):
        row = self.row()
        self.assertEqual(run.metrics(row, 32, 1)[1]["rate"], 200000000)
        with self.assertRaisesRegex(ValueError, "identity"):
            run.metrics(row, 64, 1)
        with self.assertRaisesRegex(ValueError, "identity"):
            run.metrics(row, 32, 2)
        row["workers"][0].update(ok=0, attempts=80000)
        with self.assertRaisesRegex(ValueError, "unexpected conflict"):
            run.metrics(row, 32, 1)
        row["workers"].append(self.row()["workers"][0])
        self.assertEqual(run.metrics(row, 32, 1)[1]["success_pp"], 50)
        row["workload"] = "private-inc"
        with self.assertRaisesRegex(ValueError, "unexpected conflict"):
            run.metrics(row, 32, 1)

    def test_p99_includes_retries_and_failed_requests(self):
        row = self.row()
        row.update(requests_per_worker=2000, timed=True)
        row["workers"] = [dict(ok=1900, attempts=2700, success=[2]*1900, failed=[20]*100)
                          for _ in range(2)]
        _, result = run.metrics(row, 32, 1)
        self.assertEqual(result, {"latency_success_pp": 95, "p99": 20, "success_p99": 2})
        row["elapsed_ns"] = 5799
        with self.assertRaisesRegex(ValueError, "elapsed"):
            run.metrics(row, 32, 1)
        row["workers"][0]["success"].pop()
        with self.assertRaisesRegex(ValueError, "times"):
            run.metrics(row, 32, 1)

    def test_reject_partial_and_duplicate_runs(self):
        with TemporaryDirectory() as d:
            file = Path(d) / "rows"
            line = json.dumps(self.row()) + "\n"
            for count, reason in enumerate(("missing condition", "duplicate mode"), 1):
                file.write_text(line * count)
                with self.assertRaisesRegex(ValueError, reason):
                    run.read(file, 32, 1)

    def test_schedule(self):
        rows = list(run.jobs(2))
        self.assertEqual(len({job[3] for job in rows}), 52)
        for first, second in zip(rows[:26], rows[26:], strict=True):
            self.assertEqual(first[1], second[1])
            self.assertEqual(first[2], 1 - second[2])

    def test_boundary_and_precision(self):
        for metric, boundary in run.RULES.items():
            if boundary is None:
                continue
            outside = boundary + Fraction(1 if metric == "p99" else -1, 100)
            self.assertEqual(run.bounds(metric, [boundary]*12)[-1], "pass")
            self.assertEqual(run.bounds(metric, [outside]*24)[-1], "fail")
            self.assertEqual(run.bounds(metric, [outside, boundary]*12)[-1], "hold")
        self.assertEqual(run.verdict({((), "p99"): [None]*12}), "hold")
        self.assertEqual(run.verdict({((), "rate"): [1]*12, ((), "success_p99"): [None]*12}), "pass")
        for decision in ("hold", "fail", "pass"):
            self.assertEqual(run.decide("pass", decision), decision)
            self.assertEqual(run.decide("hold", decision), "hold")
            self.assertEqual(run.decide("fail", decision), "hold")

    @patch.object(run, "check_environment")
    @patch.object(run, "analyze")
    def test_require_matched_pairs_and_repeat_if_imprecise(self, analyze, _):
        meta = dict(rounds=1, builds=["same"], before={})
        ok = {((), "rate"): [1]*12}
        noisy = {((), "rate"): [1, 0]*6}
        for aa, ab in ((ok, noisy), (noisy, ok)):
            analyze.side_effect = [(meta, aa), (meta, ab)]
            with self.assertRaisesRegex(ValueError, "second round"):
                run.verify(Path(), None)
        for other, reason in ((dict(meta, rounds=2), "pair counts"),
                              (dict(meta, builds=["different"]), "baseline")):
            analyze.side_effect = [(meta, ok), (other, ok)]
            with self.assertRaisesRegex(ValueError, reason):
                run.verify(Path(), None)
