"""Keep the published comparisons, units and offline data aligned with the raw jobs."""
import csv
from io import StringIO
import re
import unittest
from urllib.parse import unquote

from ..records import decode, seal
from . import findings, results, reuse, supplement
from .matrix import make_plan
from .report import summarize
from .test_local import trial
from .test_reuse import trial as reuse_trial


class PublishedTables(unittest.TestCase):
    def test_explorer_includes_write_limit_and_preserves_measurement_intervals(self):
        groups = {}
        for stage in ("full", "diagnostic", "counts"):
            plan = seal(make_plan("radio", stage, {}))
            samples, summary = summarize([trial(plan, i) for i, job in enumerate(plan["jobs"])
                                          if job["index"] == 0], stage)
            if stage == "full":
                results.group_data(groups, "samples", samples)
                results.group_data(groups, "summary", summary)
                results.group_data(groups, "quality", [p for p in samples if p["method"] == "seq"])
            else:
                results.group_data(groups, stage, samples)
        packed = decode(results.packed(groups))
        g = packed["groups"]["radio-4-8"]
        self.assertEqual((g["size"], g["rounds"]), (8192, 4))
        for name, fields in packed["fields"].items():
            self.assertEqual(len(set(fields)), len(fields))
            for row in g[name]:
                point = dict(zip(fields, row, strict=True))
                if name in ("counts", "diagnostic"):
                    self.assertEqual(point["rounds"], 2)
                if name == "summary" and point["method"] == "ss-auto":
                    self.assertEqual(point["write_words"], 1)
                    self.assertEqual(point["read_words"], 9)
                    self.assertEqual(point["version_mode"], "cell")
                    self.assertEqual(point["fallback"], "no_shared_groups")
                    self.assertEqual(point["scan_x_n"], 6)

    def test_five_and_seven_are_paired_by_seed_before_medians(self):
        def sample(seed, workers, duration, status="ok"):
            return dict(method="direct", seed=seed, workers=workers, process_ms=duration, status=status)
        group = {"samples": [sample(3, 5, 500), sample(1, 7, 3), sample(3, 7, 10, "timeout"),
                             sample(2, 5, 100), sample(2, 7, 60), sample(1, 5, 1), sample(4, 7, 4)]}
        self.assertEqual(findings.paired_threads(group), [3, 0.6])
        self.assertEqual(findings.thread_effect(group), ("1.800 倍 (1/2 勝)", "1.200–2.400"))
        self.assertEqual(findings.thread_effect({"samples": []}), ("—", "—"))
        self.assertNotEqual(results.fmt(1.004), "1.00")
        self.assertNotEqual(results.fmt(0.998), "1.00")

    def test_reuse_rounds_do_not_pool_and_csv_has_its_own_inputs(self):
        plan = seal(reuse.make_plan("full", {}))
        rows = [reuse_trial(plan, i, None) for i in range(plan["count"])]
        for i, row in enumerate(rows, 1):
            d = row["data"]
            d["process_ns"] = d["rounds"]*1000 if d["workers"] == 7 else 50_000
            start, duration = i*2_000_000, d["process_ns"]+1000
            row["metrics"].update(start_raw_ns=start, wall_ns=duration, end_raw_ns=start+duration)
        points, summary = summarize(rows, "full")
        self.assertEqual((len(points), len(summary)), (1200, 200))
        data = {(p["shape"], p["width"], p["rounds"], p["method"], p["workers"]): p for p in summary}
        for w in supplement.WIDTHS:
            for r in reuse.ROUNDS:
                p = data["tight", w, r, "direct", 7]
                self.assertEqual(p["seq_x_n"], 6)
                self.assertAlmostEqual(p["seq_x"], 50/r)
                self.assertEqual(p["seq_x_wins"], 6 if r == 16 else 0)
        series = {"routing-tight-64": {"summary": [data["tight", 64, 16, "direct", 7]]}}
        html = supplement.section(points, summary, series)
        self.assertEqual(html.count("<circle "), 24)
        self.assertIn("3.12 (6/6)", html)
        self.assertNotIn("両時間窓とも処理・全体の両方で全 6 入力", html)
        href = re.search(r'href="data:text/csv;charset=utf-8,([^"]+)"', html)
        records = list(csv.DictReader(StringIO(unquote(href[1]))))
        self.assertEqual(len(records), len(rows))
        for record, point in zip(records, points, strict=True):
            for key in ("seed", "rounds", "workers", "seq_x", "wall_seq_x", "kernel_seq_x"):
                self.assertEqual(record[key], str(point[key]))
        with self.assertRaises(ValueError):
            supplement.section(points, summary[:-1], series)
