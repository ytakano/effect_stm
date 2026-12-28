from unittest import TestCase, main
from unittest.mock import patch

import filtered


class Followup(TestCase):
    def test_only_flagged_conditions_repeat_but_both_sides_are_remeasured(self):
        main_key = ("stamp", "labyrinth", 1, "ss", 7)
        stamp_key = ("stamp", "intruder", 1, "ss", 5)
        short_key = ("short", "read8", None, "ss-grouped", 1)
        base = dict(pairs=6, suite="stamp", speed=1, p99=1, success=0, limit=0)
        initial = {
            "main-aa": {main_key: base},
            "main-"+filtered.TARGET: {main_key: dict(base, speed=1.2)},
            "guard-aa": {stamp_key: base, short_key: dict(base, suite="short", speed=.93)},
            "guard-"+filtered.TARGET: {stamp_key: dict(base, speed=.94), short_key: dict(base, suite="short")},
        }
        with patch.object(filtered.decision, "initial", lambda _, stage, key: initial[stage+"-"+key]):
            plan = dict(filtered.plan(None))
        self.assertEqual(len(plan), 6)
        for name in filtered.NAMES:
            block = "check-guard-"+name
            self.assertEqual(plan[block]["only"], [list(short_key), list(stamp_key)])
            self.assertTrue(plan[block]["long"])
            self.assertEqual(plan[block]["pairs"], 12)
            initial[block] = {key: dict(row, pairs=12) for key, row in initial["guard-"+name].items()}
        primary, regression, noisy = filtered.decisions(initial)
        self.assertEqual((primary["screen"], primary["pairs"]), ("advance", 6))
        self.assertEqual((regression["screen"], regression["issues"], regression["pairs"]), ("stop", "speed", 12))
        self.assertEqual((noisy["screen"], noisy["aa"], noisy["pairs"]), ("hold", "speed", 12))


if __name__ == "__main__":
    main()
