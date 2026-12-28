"""Offline checks of the early-position model and private experiment drivers."""
import sys
from unittest import TestCase, main
from unittest.mock import patch

from bench.stamp import schedule
if __package__:
    from . import early, pick, sensitivity
else:
    import early
    import pick
    import sensitivity


class Early(TestCase):
    def setUp(self):
        self.enterContext(patch.dict(schedule.READ_OPTIONS, compact=("position", "compact")))

    def test_strict_boundary_and_first_duplicate(self):
        self.assertFalse(early.compact([]))
        self.assertFalse(early.compact([1, 2, 3, 4]))
        # D = 3 and L = 6 is exactly on the boundary.
        self.assertFalse(early.compact([0, 0, 1, 1]))
        self.assertTrue(early.compact([0, 0, 1, 2]))
        self.assertTrue(early.compact([0, 0, 1, 2, 2]))
        self.assertFalse(early.compact([1, 2, 3, 3]))

    def test_prediction_matches_frozen_probe_and_preserves_imports(self):
        original = {k: sys.modules.get(k) for k in ("pick", "direct")}
        base = early.driver("pick")
        self.assertIsNot(base, pick)
        self.assertIs(base.source, early.source)
        for case in pick.CASES:
            for side in pick.SIDES:
                for diag in (False, True):
                    self.assertEqual(base.expected(case, side, diag), pick.expected(case, side, diag))
        self.assertIs(early.driver("main").pick.source, early.source)
        self.assertEqual(original, {k: sys.modules.get(k) for k in original})
        self.assertIsNot(pick.source, early.source)

    def test_sensitivity_compares_model_counts_for_each_policy(self):
        sweep = early.driver("sensitivity")
        probe = sweep.driver(None)
        self.assertIs(sweep.pick.source, early.source)
        selected = {"repeat-64-at-1", "repeat-64-at-16", "repeat-8-at-1",
                    "repeat-16-at-1", "interleaved-64", "adjacent-64"}
        for case in sweep.CASES:
            for side in pick.SIDES:
                row = probe.expected(case, side, True)
                mode = "compact" if side == "pick" and case in selected else "ordered"
                for key, value in sweep.model.model(case, mode).items():
                    self.assertEqual(row[key], value, (case, side, key))
                self.assertEqual(probe.expected(case, side, False), sensitivity.expected(case, side, False))
        late = "repeat-64-at-63"
        self.assertNotEqual(probe.expected(late, "pick", True), sensitivity.expected(late, "pick", True))


if __name__ == "__main__":
    main()
