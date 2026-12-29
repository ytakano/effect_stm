"""Exercise each Intruder follow-up on a separate copy of the STAMP controller."""
from collections import Counter
from itertools import combinations, pairwise, permutations, product
from pathlib import Path
import tempfile

from . import test_stamp


class Intruder(test_stamp.PatchedStudy):
    def check_study(self, suite, first, cases, arms):
        self.assertEqual(set(self.m.SUITES), {suite})
        self.assertEqual(self.m.CANDIDATES, ("pair-ro",))
        self.assertEqual(self.m.arms("pair-ro"), arms)
        with self.assertRaises(ValueError):
            list(self.m.plans("split-ro", suite))
        plans = list(self.m.plans("pair-ro", suite))
        self.assertEqual(len(plans), 24)
        for i, mode in enumerate(("none", "all")):
            orders = []
            for b, plan in enumerate(plans[i::2]):
                start = b * len(cases) // 12
                self.assertEqual(plan["block"], b+1)
                self.assertEqual(plan["specs"], [
                    dict(suite="stamp", app="intruder", variant=v, workers=n, engine="ss",
                         seed=first+b, series="probe", mode=mode)
                    for v, n in cases[start:] + cases[:start]
                ])
                self.assertCountEqual(plan["order"], arms)
                orders.append(plan["order"])
            for column in zip(*orders, strict=True):
                self.assertEqual(Counter(column), dict.fromkeys(arms, 3))
            self.assertEqual(Counter(p for order in orders for p in pairwise(order)),
                             dict.fromkeys(permutations(arms, 2), 3))

        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        directory = root/"stamp-mutex"
        directory.mkdir()
        for layout in self.e.LAYOUTS:
            test_stamp.Stamp.write(self, directory, layout, "pair-ro", suite)
        conditions, rows = self.e.summarize(root)
        self.assertCountEqual([(r["app"], r["variant"], r["workers"]) for r in conditions],
                              [("intruder", str(v), n) for v, n in cases])
        self.assertCountEqual(
            [(r["app"], r["variant"], r["workers"], r["layout"], r["left"], r["right"], r["n"])
             for r in rows],
            [("intruder", str(v), n, layout, a, b, 12)
             for (v, n), layout, (a, b) in product(cases, self.e.LAYOUTS, combinations(arms, 2))],
        )


class Focus(Intruder):
    extra_patches = ("focus.patch",)

    def test_focus(self):
        self.check_study("focus", 25, [(0, 5), (0, 7), (1, 5), (1, 7)],
                         ("mutex", "ordered", "matched-ro", "pair-ro"))


class Isolate(Intruder):
    extra_patches = ("isolate.patch",)

    def test_isolate(self):
        self.check_study("isolate", 37, [(1, 7)], ("mutex", "matched-ro", "split-ro", "pair-ro"))
