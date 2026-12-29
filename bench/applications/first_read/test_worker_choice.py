from fractions import Fraction
import unittest
from unittest.mock import patch

from . import worker_choice as w


class WorkerChoiceTests(unittest.TestCase):
    def setUp(self):
        self.cases = {}
        for case in w.stamp_mutex.APPS:
            workers = case[2]
            self.cases[case] = {
                (layout, arm, seed): dict(speed=Fraction(1, 10**9), rate=workers,
                                          success_rate=1, success_fraction=Fraction(1, 2))
                for layout in w.LAYOUTS for arm in w.stamp_mutex.ARMS for seed in range(1, 13)
            }

    def test_select_and_pair(self):
        app, variant, _ = w.stamp_mutex.APPS[0]
        layout = w.LAYOUTS[0]

        def sample(n, arm, seed):
            return self.cases[app, variant, n][layout, arm, seed]

        for seed in w.SELECT:
            for n in (3, 5):
                sample(n, "mutex", seed)["speed"] = Fraction(2, 10**9)
            sample(7, "matched-ro", seed)["speed"] = Fraction(3, 10**9)
        # An outlier in selection and a faster evaluation run must not change the choice.
        sample(1, "mutex", 1)["speed"] = 100
        pairs = [(1, 4), (2, 4), (3, 6), (4, 4), (10, 4), (20, 2)]
        for seed, (left, right) in enumerate(pairs, 7):
            sample(1, "mutex", seed)["speed"] = 100
            sample(3, "mutex", seed)["speed"] = Fraction(left, 10**9)
            sample(7, "matched-ro", seed).update(
                speed=Fraction(right, 10**9), success_fraction=Fraction(3, 4))

        rows = w.summarize(self.cases)
        self.assertEqual(len(rows), 360)
        selected = {r["metric"]: r for r in rows if (r["app"], r["variant"], r["layout"],
                    r["left"], r["right"]) == (app, variant, layout, "mutex", "matched-ro")}
        speed = selected["speed"]
        self.assertEqual((speed["left_workers"], speed["right_workers"]), (3, 7))
        self.assertEqual((speed["left_per_s"], speed["right_per_s"]), (3.5, 4))
        self.assertEqual((speed["n"], speed["wins"], speed["success_delta"]), (6, 3, 0.25))
        self.assertEqual(speed["ratio"], 1.5)
        self.assertEqual(selected["rate"]["left_per_s"], 7)
        self.assertEqual(selected["success_rate"]["right_workers"], 1)

    def test_invalid_even_for_unselected_worker(self):
        group = self.cases[w.stamp_mutex.APPS[0]]
        key = w.LAYOUTS[0], "ordered", 12
        for value in (None, 0, -1, float("inf"), float("nan")):
            with self.subTest(value=value), patch.dict(group[key], success_rate=value):
                with self.assertRaises(ValueError):
                    w.summarize(self.cases)
        del group[key]
        with self.assertRaises(ValueError):
            w.summarize(self.cases)
        self.cases.pop(w.stamp_mutex.APPS[0])
        with self.assertRaises(ValueError):
            w.summarize(self.cases)
