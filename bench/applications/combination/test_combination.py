"""Run in the isolated copy so these checks see the same schedule as the probes."""
from copy import deepcopy
from unittest import TestCase, main
from unittest.mock import patch

import decision
from screen import TRIPLE, COMBOS
from updates import CASES, check, expected, model


class UpdateModel(TestCase):
    def test_fixed_counts(self):
        normal = model("ascending", "baseline")
        self.assertEqual((normal["pending"], normal["link"], normal["revalidate"]), (6048, 4160, 24512))
        for case, pending in (("ascending", 0), ("descending", 4032)):
            row = model(case, TRIPLE)
            self.assertEqual((row["pending"], row["link"], row["revalidate"]), (pending, 64, 115))
            self.assertEqual((row["position_hits"], row["cas_attempts"]), (128, 64))
        for name, hits in (("position", 5), ("ordered-prefetch", 5), (TRIPLE, 96)):
            self.assertEqual(model("duplicate", name)["position_hits"], hits)
        self.assertEqual(model("break", TRIPLE)["loop_prepared"], 0)
        self.assertEqual(model("break", TRIPLE)["link"], 64)

    def test_reject_foreign_trace_and_reordered_rows(self):
        rows = [expected(case, TRIPLE, True) for case in CASES]
        check(rows, TRIPLE, True)
        for key in ("pending", "slot", "revalidate", "checksum", "compact", "prefetched", "link"):
            changed = deepcopy(rows)
            changed[0][key] += 1
            with self.assertRaises(ValueError):
                check(changed, TRIPLE, True)
        for malformed in (rows[:-1], rows+rows[:1], rows[::-1]):
            with self.assertRaises(ValueError):
                check(malformed, TRIPLE, True)
        with self.assertRaises(ValueError):
            check(rows, "ordered-prefetch", True)


class Screen(TestCase):
    def test_boundaries_and_short_metrics(self):
        row = dict(suite="stamp", speed=1.05, p99=1.05, success=-.01, limit=.01)
        self.assertEqual(decision.misses(row, True), [])
        row.update(speed=.97, success=-.011)
        self.assertEqual(decision.misses(row, True), ["speed", "success"])
        self.assertEqual(decision.misses(dict(row, suite="short")), [])

    def test_recheck_uses_union_not_every_candidate(self):
        a, b = ("short", "read8", None, "ss-grouped", 1), ("stamp", "intruder", 1, "ss", 5)
        def sample(_, stage, name):
            if stage == "main":
                return {}
            return {a: dict(suite="short", speed=.96 if name == "aa" else 1, p99=1),
                    b: dict(suite="stamp", speed=1, p99=1.1 if name == TRIPLE else 1, success=0, limit=0)}
        with patch.object(decision, "initial", sample):
            groups = dict(decision.confirm(None))
        self.assertEqual(len(groups), 1+len(COMBOS))
        self.assertEqual(groups["check-guard-aa"]["only"], [list(a), list(b)])
        self.assertEqual(groups["check-guard-"+TRIPLE]["only"], [list(a), list(b)])
        self.assertEqual(groups["check-guard-ordered-prefetch"]["only"], [list(a)])

    def test_no_implicit_pooling(self):
        rows = [dict(comparison=TRIPLE, stage="main", suite="stamp", app="labyrinth", input=1,
                     method="ss", workers=7, pair=i+1, first="right" if i%2 else "left",
                     speed=1+i, p99=1, success=0, limit=0) for i in range(12)]
        options = dict(stage="main", comparison=TRIPLE, pairs=12)
        [summary] = decision.summarize(rows, options).values()
        self.assertEqual((summary["speed"], summary["speed_lo"], summary["speed_hi"]), (6.5, 3, 10))
        for bad in (rows[1:], rows+rows[:6], rows[::-1], [dict(rows[0], p99="nan"), *rows[1:]]):
            with self.assertRaises(ValueError):
                decision.summarize(bad, options)


if __name__ == "__main__":
    main()
