"""Check protocol thresholds and the grouping of paired layout results."""
import unittest

from . import bundle, design, gates


def comparisons(study="single"):
    for candidate in design.ARMS[study][1:]:
        for stage in bundle.timing_stages(study):
            for spec in design.conditions(stage):
                for layout in design.LAYOUTS:
                    keys = ("suite", "app", "input", "method", "workers")
                    row = dict(zip(keys, map(str, design.key(spec)), strict=True))
                    row.update(study=study, stage=stage, layout=layout, left="ordered", right=candidate, n="12")
                    for metric, value in zip(("speed", "p99", "success", "limit"),
                                             ("0.97", "1.05", "-0.01", "0.01"), strict=True):
                        row[metric] = row[metric + "_low"] = row[metric + "_high"] = value
                    yield row


class Gates(unittest.TestCase):
    def test_thresholds_and_favorable_end(self):
        rows = list(comparisons())
        worst = dict(speed=0.9699999999999999, p99=1.06, success=-0.011, limit=0.011)
        for key, value in worst.items():
            end = "_low" if key in ("speed", "success") else "_high"
            rows[0][key] = rows[0][key + end] = str(value)
            rows[1][key] = rows[1][key + "_low"] = rows[1][key + "_high"] = str(value)
        rows.append(dict(rows[1], left="fast", right="matched"))
        result = gates.summarize("single", rows)
        self.assertEqual(len(result), 48)
        for row in result:
            affected = (row["candidate"], row["stage"], row["method"]) == ("fast", "synth", "ss")
            self.assertEqual(row["median_outside"], 2 if affected else 0)
            self.assertEqual(row["interval_outside"], 1 if affected else 0)
            if affected:
                self.assertEqual(row["worst_median"], worst[row["metric"]])

    def test_isolated_counts_all_candidates_against_ordered(self):
        rows = gates.summarize("isolated", comparisons("isolated"))
        self.assertEqual(len(rows), 72)
        self.assertEqual({r["candidate"] for r in rows}, {"matched", "ordered-ro", "matched-ro"})
        for candidate in ("matched", "ordered-ro", "matched-ro"):
            self.assertEqual(sum(r["comparisons"] for r in rows
                                 if r["candidate"] == candidate and r["metric"] == "speed"), 3 * 24)

    def test_same_condition_across_layouts(self):
        rows = list(comparisons("early"))
        for row in rows:
            if (row["right"], row["stage"], row["method"]) != ("early-one", "screen", "ss"):
                continue
            count = {("0", "1"): 1, ("0", "3"): 2, ("1", "7"): 3}
            if (row["app"] == "kmeans"
                    and design.LAYOUTS.index(row["layout"]) < count[row["input"], row["workers"]]):
                row.update(speed="0.9", speed_low="0.88")
        result = gates.summarize("early", reversed(rows))
        self.assertEqual(len(result), 120)
        affected = [row for row in result if row["median_outside"]]
        self.assertEqual(affected, [dict(
            study="early", candidate="early-one", stage="screen", method="ss", metric="speed",
            conditions=8, comparisons=24, median_outside=6, conditions_ge1=3,
            conditions_ge2=2, conditions_ge3=1, interval_outside=0, worst_median=0.9,
        )])

    def test_incomplete_duplicate_or_wrong_comparison(self):
        rows = list(comparisons())
        for invalid in (rows[1:], rows[3:], rows + rows[:1], [dict(rows[0], layout="other")] + rows[1:],
                        [dict(rows[0], study="early")] + rows[1:], [dict(rows[0], n="4")] + rows[1:]):
            with self.assertRaises(ValueError):
                gates.summarize("single", invalid)
