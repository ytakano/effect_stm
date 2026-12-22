import csv
from fractions import Fraction
import hashlib
import io
from itertools import product
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from . import decision
else:
    import decision


def fixed_rows():
    for backend, width, load, workers, limit, (mode, metric) in product(
            ["global-try", "tl2-bounded", "norec-bounded"], ["32", "64"], decision.WORKLOADS,
            ["1", "2"], ["1", "8"], decision.FIXED):
        yield dict(backend=backend, version_bits=width, workload=load, mode=mode, metric=metric,
                   workers=workers, max_attempts=limit, operation="all", target="True",
                   backend_version_bits="NA" if backend == "global-try" else width, writer_id_bits="NA",
                   guard="True", median="1.05", n="12", na="0")


def segmented_rows():
    for backend, op, workers, limit, (series, metric) in product(
            decision.segmented.BACKENDS, ["replace_pair", "sum"],
            ["1", "2"], ["1", "8"], decision.SEGMENTED):
        target = op == "replace_pair" and backend.startswith("tl2-")
        median = {"throughput": "1.05" if target else "0.97", "success_rate": "-0.01",
                  "latency_success_rate": "-0.01", "success_p99_ns": "1.05"}[metric]
        yield dict(backend=backend, operation=op, workers=workers, max_attempts=limit,
                   series=series, metric=metric, median=median, median_exact=str(Fraction(median)),
                   n="12", missing="0")
    for backend, phase, limit in product(decision.segmented.BACKENDS, decision.segmented.PHASES,
                                         ["1", "8"]):
        if (backend, phase) != ("global-try", "reclaim"):
            yield dict(backend=backend, operation=phase, workers="1", max_attempts=limit,
                       series="ratio", metric="p99_ns", median="1.05", median_exact="21/20",
                       n="12", missing="0")


class DecisionTest(unittest.TestCase):
    def test_fixed_suite_rejects_writer_width(self):
        rows = list(fixed_rows())
        rows[0]["writer_id_bits"] = "32"
        with self.assertRaisesRegex(ValueError, "writer ID"):
            decision.count(rows, "mask")

    def test_scopes_and_thresholds(self):
        for name, total in (("mask", 72), ("ordered", 24), ("sort", 8), ("pins-fixed", 0)):
            rows = list(fixed_rows())
            rows.extend(dict(row, operation="read8") for row in rows[:4])
            rows[0]["target"] = rows[0]["guard"] = rows[2]["guard"] = "False"
            rows[0]["median"], rows[2]["median"] = "0.95", "-2"
            result = decision.count(rows, name)
            mask = int(name == "mask")
            self.assertEqual(result["target_met"], [total - mask, total, 0, 0])
            self.assertEqual(result["other_below_min"], [1 - mask, 216 - total, 0, 0])
            self.assertEqual(result["success_drop_throughput"], [0, 216, 0, 0])
            self.assertEqual(result["success_drop_latency"], [1, 216, 0, 0])

    def test_segmented_scope_and_inclusive_thresholds(self):
        rows = list(segmented_rows())
        rows[0]["median"] = "0.969"
        rows[1]["median"] = "-0.0101"
        rows[3]["median"] = "1.051"
        rows[-1]["median"] = "1.051"
        next(r for r in rows if r["backend"] == "tl2-bounded-64" and
             r["metric"] == "throughput" and r["operation"] == "replace_pair")["median"] = "1.049"
        for row in rows:
            row["median_exact"] = str(Fraction(row["median"]))
        self.assertEqual(decision.count(rows, "pins-segmented"), {
            "target_met": [7, 8, 0, 0], "other_below_min": [1, 32, 0, 0],
            "success_drop_throughput": [1, 40, 0, 0], "success_drop_latency": [0, 40, 0, 0],
            "p99_increase": [1, 40, 0, 0], "management_p99_increase": [1, 58, 0, 0]})
        for partial in (rows[:-1], [r for r in rows if r["metric"] != "latency_success_rate"]):
            with self.assertRaisesRegex(ValueError, "missing"):
                decision.count(partial, "pins-segmented")

    def test_segmented_decision_uses_unrounded_median(self):
        for metric, limit, direction in (("target_met", "1.05", -1),
                                         ("other_below_min", "0.97", -1),
                                         ("success_drop_latency", "-0.01", -1),
                                         ("p99_increase", "1.05", 1),
                                         ("management_p99_increase", "1.05", 1)):
            row = dict(median=limit, median_exact=str(Fraction(limit)))
            self.assertTrue(decision.passes(row, metric, True))
            row["median_exact"] = str(Fraction(limit) + Fraction(direction, 10**20))
            self.assertFalse(decision.passes(row, metric, True))

    def test_segmented_self_comparison_is_excluded(self):
        with TemporaryDirectory() as temp:
            root = Path(temp)
            builds = {side: dict(sources_sha256="same", binary_sha256=side)
                      for side in decision.segmented.SIDES}
            meta = dict(requests=4096, cpus=[0, 2], control_cpu=4, management_cpu=0, builds=builds)
            (root / "metadata.json").write_text(json.dumps(meta))
            with self.assertRaisesRegex(ValueError, "identical segmented sources"):
                decision.check_metadata(root, True)

    @patch.object(decision, "check_metadata", return_value=("base", "variant"))
    def test_report_identifies_the_analyzed_bytes(self, check):
        with TemporaryDirectory() as temp:
            root = Path(temp)
            path = root / "summary.csv"
            with path.open("w", newline="") as stream:
                writer = csv.DictWriter(stream, next(fixed_rows()).keys())
                writer.writeheader()
                writer.writerows(fixed_rows())
            output = io.StringIO()
            decision.report(root, "mask", output)
            check.assert_called_once_with(root, False)
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            output.seek(0)
            rows = list(csv.DictReader(output))
            self.assertEqual(len(rows), 5)
            for row in rows:
                self.assertEqual((row["candidate"], row["base_sha256"], row["candidate_sha256"],
                                  row["summary_sha256"]), ("mask", "base", "variant", digest))

    def test_missing_samples_are_separate_from_threshold_failures(self):
        rows = list(fixed_rows())
        rows[0].update(n="11", na="1", guard="NA", target="NA")
        rows[3].update(n="0", na="12", guard="NA", median="NA")
        result = decision.count(rows, "mask")
        self.assertEqual(result["target_met"], [71, 72, 1, 1])
        self.assertEqual(result["p99_increase"], [0, 216, 1, 12])

    def test_incomplete_or_duplicate_decisions_fail(self):
        for name, rows in (("ordered", list(fixed_rows())), ("pins-segmented", list(segmented_rows()))):
            for broken in (rows[1:], rows + rows[:1], [dict(rows[0], n="4")] + rows[1:],
                           [dict(rows[0], median="NaN")] + rows[1:]):
                with self.assertRaises(ValueError):
                    decision.count(broken, name)
        with self.assertRaisesRegex(ValueError, "disabled threshold"):
            decision.count([dict(row, guard="NA") for row in fixed_rows()], "sort")
        with self.assertRaisesRegex(ValueError, "inconsistent flag"):
            decision.passes(dict(median="0.5", target="True"), "target_met", False)
        self.assertFalse(decision.passes(dict(median="1.050000000", target="False"), "target_met", False))

    def test_partial_and_unreviewed_metadata_fail(self):
        runner = decision.fixed
        with TemporaryDirectory() as temp:
            root = Path(temp)
            meta = dict(runner.AXES, cpus=[4, 0, 2], rounds=6, warmup_rounds=1,
                        seeds=[11, 29], first_side=list(runner.SIDES) * 3,
                        limits=runner.LIMITS, binaries={"base": {"sha256": "", "receipt": False}})
            (root / "base").mkdir()
            (root / "base/stm-bench").touch()
            path = root / "metadata.json"
            path.write_text(json.dumps(meta))
            with self.assertRaisesRegex(ValueError, "G05"):
                decision.check_metadata(root, False)
            path.write_text(json.dumps(dict(meta, modes=["latency"])))
            with self.assertRaisesRegex(ValueError, "partial"):
                decision.check_metadata(root, False)


if __name__ == "__main__":
    unittest.main()
