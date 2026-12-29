"""Check the post-hoc reset bounds without running a benchmark."""
from fractions import Fraction
from unittest.mock import patch
import unittest

if __package__:
    from . import focus
else:
    import focus


class Focus(unittest.TestCase):
    def test_last_reset_can_be_missing_on_either_side(self):
        row = dict(left_rounds=5, left_round_ns=50_000_000, left_reset_ns=200_000_000,
                   left_elapsed_ns=400_000_000, left_reset_fraction=.5,
                   right_rounds=3, right_round_ns=60_000_000, right_reset_ns=60_000_000,
                   right_elapsed_ns=400_000_000, right_reset_fraction=.15, round_speed=.5)
        self.assertEqual(focus.observation(row), (Fraction(4, 3), Fraction(5, 2), Fraction(1, 2),
                                                  Fraction(1, 2), Fraction(3, 20)))
        for change in (dict(left_rounds=1), dict(right_reset_ns=0), dict(left_reset_fraction=.4),
                       dict(right_elapsed_ns=150_000_000), dict(round_speed=2)):
            with self.assertRaises(ValueError):
                focus.observation(row | change)

    def test_ranks_and_strict_wins(self):
        samples = [(1 if i <= 7 else 2, 3, Fraction(i, 6), .5, .25) for i in range(12, 0, -1)]
        self.assertEqual(focus.summarize(samples), (1, 3, 5, 13/12, .5, 5/3, 6, .5, .25))
        with self.assertRaises(ValueError):
            focus.summarize(samples[1:])

    def test_published_groups_and_pair_binding(self):
        rows = focus.report(focus.DATA)
        self.assertEqual([r[:3] for r in rows], focus.GROUPS)
        self.assertTrue(all(len(r) == len(focus.FIELDS) and r[3] == 12 for r in rows))
        original = focus.index

        def changed(directory, name):
            records = original(directory, name)
            if name == "timing":
                records["vacation", "1", "matched", "1"]["input_sha256"] = "0"*64
            return records

        with patch.object(focus, "index", changed), self.assertRaisesRegex(ValueError, "inconsistent pair"):
            focus.report(focus.DATA)


if __name__ == "__main__":
    unittest.main()
