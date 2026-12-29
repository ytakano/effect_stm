"""Regression controls for the original dependent probe and its exact request counts."""
import unittest

from . import dependent, design


class Dependent(unittest.TestCase):
    def test_previous_scan_totals_and_revalidation_costs(self):
        # Pinned independently from reuse/data/single-probes/diagnostics.csv.
        # In the duplicate case, 65 of 128 revisits hit a position prediction.
        for arm in design.ARMS["leading"]:
            rows = [dependent.expected(case, arm, False) for case in dependent.CASES]
            dependent.check(rows, arm, False)
            self.assertEqual([r["position_hits"] for r in rows], [0, 0, 0, 128, 65])
            self.assertEqual([r["pending"] for r in rows], [0, 0, 4096, 0, 1056])
            self.assertEqual([r["cas_attempts"] for r in rows], [0, 0, 64, 64, 32])
            self.assertEqual([r["checksum"] for r in rows], [1, 1, 1, 4160, 2144])
            observed = [(r["rereads"], r["revalidate_calls"], r["revalidate"], r["scanned_entries"])
                        for r in rows]
            if arm == "ordered":
                self.assertEqual(observed, [(0, 8, 28, 28), (0, 8, 22, 32), (0, 64, 1520, 6704),
                                            (128, 128, 8128, 12544), (65, 159, 10112, 15967)])
            else:
                self.assertEqual(observed, [(0, 8, 28, 28), (4, 4, 6, 16), (32, 32, 496, 5680),
                                            (128, 128, 8128, 12544), (128, 96, 4560, 10415)])

    def test_control_sizes_and_checksums(self):
        timed = [dict(dependent.expected(c, "ordered", True), elapsed_ns=1) for c in dependent.CASES]
        dependent.check(timed, "ordered", True)
        self.assertEqual([r["requests"] for r in timed], [60000, 60000, 1500, 600, 600])
        self.assertEqual([r["checksum"] for r in timed], [60000, 60000, 1500, 25497600, 47289600])
        columns = [dependent.columns(c) for c in dependent.CASES]
        self.assertEqual([c["reads"] for c in columns], [8, 8, 128, 256, 256])
        self.assertEqual([c["read_cap"] for c in columns], [64, 64, 64, 128, 128])
        for change in (dict(elapsed_ns=0), dict(elapsed_ns=True), dict(requests=80000),
                       dict(write_cap=8), dict(cells=16), dict(checksum=1), dict(slot=0)):
            with self.subTest(change=change), self.assertRaises(ValueError):
                dependent.check([dict(timed[0], **change), *timed[1:]], "ordered", True)

    def test_dropped_reordered_or_inconsistent_diagnostics(self):
        rows = [dependent.expected(c, "wide", False) for c in dependent.CASES]
        for invalid in (rows[1:], rows[::-1], [*rows[:-1], rows[0]]):
            with self.assertRaises(ValueError):
                dependent.check(invalid, "wide", False)
        with self.assertRaises(ValueError):
            dependent.check(rows, "split", False)
        with self.assertRaises(ValueError):
            dependent.check(rows, "wide", True)
        for change in (dict(rereads=65), dict(slot_first=128), dict(prefetched=False),
                       dict(revalidate=4561, scanned_entries=10416), dict(period=64), dict(elapsed_ns=1)):
            with self.subTest(change=change), self.assertRaises(ValueError):
                dependent.check([*rows[:-1], dict(rows[-1], **change)], "wide", False)
