import unittest
from collections import Counter, defaultdict
from itertools import groupby

from .archive import packed, sha
from .schedule import APPS, FIGURES, KMEANS_FIGURES, schedule


class TestOrder(unittest.TestCase):
    def test_original_schedule_digests(self):
        for stage, digest in {
                "pilot": "5fc3ba688a9818fa56ff26aca44fbd34d8ea2d01fd27233ef0426c7f042c0992",
                "smoke": "6e1f86fed405cd8627c119b98a71eaec15657f439a2a936107fecfbbdcf7b527",
                "study": "95987d01cb8ae194987396285dd88531b2ec6686cee69b540068eebc7bae9040",
                "diagnostic": "c92d67be5283cee1863b8d337bc19f1720da43718ce80a7f22e769d12ad73960",
        }.items():
            self.assertEqual(sha(packed(schedule(stage))), digest)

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


class KmeansOrder(unittest.TestCase):
    vg = {3: ("tx", 7), 8: ("tx", 1), 9: ("task", 7), 10: ("task", 1)}

    def test_conditions_and_blocks(self):
        engines = "ss-all ss-legacy ss-rlar ss tl2-both tl2-legacy tl2-rlar tl2".split()
        for f in (1, 2, 4, 5):
            self.assertEqual(KMEANS_FIGURES[f], FIGURES[f])
        for f, (_, workers) in self.vg.items():
            self.assertEqual(KMEANS_FIGURES[f], [(engine, workers) for engine in engines])
        for stage, count in (("smoke", 55), ("pilot", 55), ("study", 2145), ("diagnostic", 16)):
            rows = schedule(stage, kmeans=True)
            self.assertEqual(rows, schedule(stage, kmeans=True))
            self.assertEqual([r["index"] for r in rows], list(range(count)))
            self.assertEqual(len({r["id"] for r in rows}), count)
            self.assertEqual({r["app"] for r in rows}, {"kmeans"})
            self.assertEqual({r["figure"] for r in rows},
                             {9, 10} if stage == "diagnostic" else {1, 2, 3, 4, 5, 8, 9, 10})
            for (f, _, _), group in groupby(rows, lambda r: (r["figure"], r["phase"], r["rep"])):
                block = list(group)
                self.assertCountEqual([(r["engine"], r["workers"]) for r in block], KMEANS_FIGURES[f])
                if f in self.vg:
                    self.assertTrue(all(r["experiment"] == 3 and (r["mode"], r["workers"]) == self.vg[f]
                                        for r in block))
                    families = [r["engine"].split("-")[0] for r in block]
                    self.assertIn(families, (["ss"]*4 + ["tl2"]*4, ["tl2"]*4 + ["ss"]*4))

    def test_reversal_and_balance_within_and_between_blocks(self):
        cases, reps = defaultdict(list), defaultdict(list)
        for r in schedule("study", kmeans=True):
            key = r["figure"], r["engine"], r["workers"]
            cases[key].append(r)
            if r["phase"] == "study":
                reps[r["figure"], r["rep"]].append(key)
        self.assertEqual(len(cases), 55)
        for (f, _, _), rows in cases.items():
            self.assertEqual([r["phase"] for r in rows], ["warm"]*3 + ["study"]*36)
            counts = Counter(r["position"] for r in rows[3:])
            size = len(KMEANS_FIGURES[f])
            self.assertEqual(len(counts), size)
            self.assertTrue(all(36//size <= v <= -(-36//size) for v in counts.values()))
            if f in self.vg:
                self.assertEqual([counts[i]+counts[i+4] for i in range(1, 5)], [9]*4)
                self.assertEqual(sum(counts[i] for i in range(1, 5)), 18)
        for (f, rep), group in reps.items():
            if rep % 2:
                self.assertEqual(group[::-1], reps[f, rep+1])
