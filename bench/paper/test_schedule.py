import unittest
from collections import Counter, defaultdict
from itertools import groupby

from .schedule import APPS, FIGURES, schedule


class TestOrder(unittest.TestCase):
    def test_schedule(self):
        for stage, count in (("pilot", 336), ("study", 13104),
                             ("smoke", 336), ("diagnostic", 120)):
            rows = schedule(stage)
            self.assertEqual(len(rows), count)
            self.assertEqual(len({r["id"] for r in rows}), count)
            self.assertEqual(rows, schedule(stage))
            for (f, phase, rep), group in groupby(rows, lambda r: (r["figure"], r["phase"], r["rep"])):
                apps = []
                for app, conditions in groupby(group, lambda r: r["app"]):
                    apps.append(app)
                    self.assertCountEqual(FIGURES[f], [(r["engine"], r["workers"]) for r in conditions])
                self.assertCountEqual(APPS, apps)

    def test_reversal_and_balance(self):
        by_case = defaultdict(list)
        by_rep = defaultdict(list)
        for r in schedule("study"):
            key = (r["figure"], r["app"], r["engine"], r["workers"])
            by_case[key].append(r)
            if r["phase"] == "study":
                by_rep[r["figure"], r["rep"]].append(key)
        self.assertEqual(len(by_case), 336)
        for case, rows in by_case.items():
            self.assertEqual([r["phase"] for r in rows], ["warm"] * 3 + ["study"] * 36)
            counts = Counter(r["position"] for r in rows[3:])
            self.assertEqual(len(counts), len(FIGURES[case[0]]))
            for pos, count in counts.items():
                n = len(counts)
                if n == 5 and pos == 3:
                    self.assertIn(count, (6, 8))
                else:
                    self.assertIn(count, (36 // n, -(-36 // n)))
        for (f, rep), group in by_rep.items():
            if rep % 2:
                self.assertEqual(group[::-1], by_rep[f, rep + 1])
