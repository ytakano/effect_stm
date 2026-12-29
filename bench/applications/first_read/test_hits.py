"""Deliberately inconsistent diagnostics must not look like zero opportunities."""
import unittest

from . import hits


class Counts(unittest.TestCase):
    def setUp(self):
        self.totals = dict(calls=4096, rounds=1, units=4096, conflicts=0, limits=0)
        self.details = dict(units_per_round=4096, delete_requests=8)
        self.d = dict.fromkeys(hits.KEYS, 0)
        self.d.update(read_cap=65, write_cap=65, reads=4096, read_leading=8, read_first=8,
                      slot_calls=4096, slot_first=4096, commit_calls=4096, commit_read_only=4096,
                      revalidate_calls=4096, validations=4096)

    def check(self, arm, **changes):
        hits.verify_counts("vacation", 1, arm, self.totals, dict(self.d, **changes), self.details)

    def test_independent_hint_count(self):
        for arm in hits.ARMS:
            self.check(arm, read_first=8 if arm in ("leading", "wide") else 0)
            with self.assertRaisesRegex(ValueError, "Vacation"):
                self.check(arm, read_first=0, read_leading=0)

    def test_kmeans_commit_paths_against_serial_round(self):
        for variant, units, calls, single, leading, updates, readonly in (
            (0, 8192, 11211, 2736, 8352, 2732, 164),
            (1, 6144, 8273, 2052, 6189, 2049, 48),
        ):
            counts = dict(self.totals, calls=calls, units=units)
            details = dict(units_per_round=units)
            reads = units * 18 + (leading - units) * 17 + single + units // 2048 - 1
            d = dict.fromkeys(hits.KEYS, 0)
            d.update(read_cap=18, write_cap=18, reads=reads, read_single=single,
                     read_leading=leading, slot_calls=reads, slot_first=reads,
                     revalidate_calls=reads, commit_calls=calls, commit_update=updates,
                     commit_one_write=updates, commit_read_only=readonly, finalize_calls=calls-readonly,
                     validations=reads+calls-readonly)
            hits.verify_counts("kmeans", variant, "ordered", counts, d, details)
            # Each mutation still satisfies the generic commit and validation identities.
            for changes in (dict(commit_update=0, commit_one_write=0), dict(commit_update=updates-1),
                            dict(commit_one_write=updates+1),
                            dict(commit_read_only=0, finalize_calls=calls, validations=reads+calls)):
                with self.subTest(variant=variant, changes=changes), self.assertRaisesRegex(ValueError, "K-means commit"):
                    hits.verify_counts("kmeans", variant, "ordered", counts, dict(d, **changes), details)

    def test_double_counted_validation(self):
        self.check("wide")
        with self.assertRaisesRegex(ValueError, "scans"):
            self.check("wide", revalidate_calls=4097, validations=4097)

    def test_path_and_completion_checks(self):
        for changes in (dict(read_first=7), dict(read_after_hint_miss=1), dict(commit_one_write=1),
                        dict(commit_update=1), dict(commit_calls=4095)):
            with self.assertRaises(ValueError):
                self.check("wide", **changes)
        self.details.update(units_per_round=5)
        with self.assertRaises(ValueError):
            self.check("wide")
