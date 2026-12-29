"""Offline checks for paired contention costs and the separate p99 run."""
import unittest

from . import contention
from .test_tables import fixture


class Contention(unittest.TestCase):
    def test_pair_before_median_and_keep_modes_separate(self):
        info = fixture("contend", 12, "compact")
        for task in info["results"]:
            spec = task["plan"]["spec"]
            if spec["engine"] != "ss":
                continue
            i = (task["plan"]["block"] - 1) % 3
            for sample in task["results"]:
                arm = sample["arm"]
                if arm not in ("ordered", "matched"):
                    continue
                calls = sample["calls"]
                if spec["mode"] == "all":
                    limits = calls // (4 if arm == "ordered" else 2)
                    elapsed, conflicts = 100_000_000, 8 * limits
                elif arm == "ordered":
                    limits, conflicts = 0, calls * i
                    elapsed = (40, 80, 120)[i] * 10**6
                else:
                    limits = calls // 5 if i == 0 else 0
                    conflicts = (8 * limits, 5 * calls, 0)[i]
                    elapsed = (20, 40, 120)[i] * 10**6
                success = calls - limits
                sample.update(success=success, limits=limits, conflicts=conflicts,
                              attempts=success + conflicts, elapsed_ns=elapsed, overlap_ns=elapsed,
                              rate=success * 1e9 / elapsed)
        rows = contention.summarize(info)
        self.assertEqual(len(rows), 30)
        row = rows[0]
        self.assertEqual((row["method"], row["left"], row["right"], row["n"]),
                         ("ss", "ordered", "matched", 12))
        # Attempt costs [1, 2, 3] and [3, 6, 1] give paired ratios [3, 3, 1/3].
        self.assertEqual(row["attempts_per_success_left"], 2)
        self.assertEqual(row["attempts_per_success_right"], 3)
        self.assertEqual(row["attempts_per_success_ratio"], 3)
        self.assertEqual(row["attempts_per_success_higher"], 8)
        self.assertEqual(row["calls_per_second_left"], 17_500_000)
        self.assertEqual(row["calls_per_second_right"], 35_000_000)
        self.assertEqual(row["calls_per_second_ratio"], 2)
        self.assertEqual(row["all_success_left"], .75)
        self.assertEqual(row["all_success_right"], .5)
        self.assertEqual(row["all_success_delta"], -.25)
        for row in rows[15:]:
            self.assertEqual(row["method"], "ss-grouped")
            self.assertEqual(row["attempts_per_success_higher"], 0)
            self.assertEqual(row["all_success_delta"], 0)

    def test_isolated_has_six_pairs_per_engine(self):
        rows = contention.summarize(fixture("contend", 12, "isolated"))
        self.assertEqual(len(rows), 12)
        for method in ("ss", "ss-grouped"):
            pairs = [(r["left"], r["right"]) for r in rows if r["method"] == method]
            self.assertEqual(len(pairs), 6)
            self.assertIn(("ordered", "ordered-ro"), pairs)
            self.assertIn(("matched", "matched-ro"), pairs)

    def test_missing_data_wrong_arm_and_zero_denominators(self):
        for change in (dict(arm="other"), dict(success=0), dict(elapsed_ns=0), dict(calls=0)):
            info = fixture("contend", 12, "bound")
            info["results"][0]["results"][0].update(change)
            with self.assertRaises(ValueError):
                contention.summarize(info)
        info = fixture("contend", 12, "early")
        info["results"].pop()
        with self.assertRaises(ValueError):
            contention.summarize(info)
