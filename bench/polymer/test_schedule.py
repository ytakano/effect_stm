"""Checks for paired scheduling measurements and incomplete runs."""
import csv
import io
import unittest

import schedule


class SummaryTests(unittest.TestCase):
    def setUp(self):
        self.rows = [
            dict(sites=n, threads=t, seed=seed, mode=m, requests=schedule.REQUESTS,
                 formed=10 + seed, broken=5, conflicts=0, resubmits=0,
                 schedule_ns=0 if m == "serial" else 200, execute_ns=1200 if m == "serial" else 400,
                 total_ns=1200 if m == "serial" else 600)
            for n in schedule.SIZES for m, t in schedule.CASES for seed in schedule.SEEDS
        ]

    def summary(self):
        raw = io.StringIO()
        writer = csv.DictWriter(raw, self.rows[0])
        writer.writeheader()
        writer.writerows(self.rows)
        raw.seek(0)
        result = io.StringIO()
        schedule.summarize(raw, result)
        return list(csv.DictReader(result.getvalue().splitlines()))

    def test_speedup_includes_schedule(self):
        rows = self.summary()
        self.assertEqual(len(rows), 42)
        for row in rows:
            self.assertEqual(float(row["speedup_vs_serial"]), 1 if row["mode"] == "serial" else 2)

    def test_reject_mismatch_even_if_final_bond_count_agrees(self):
        self.rows[-1]["formed"] += 1
        self.rows[-1]["broken"] += 1
        with self.assertRaises(ValueError):
            self.summary()

    def test_reject_inconsistent_total_or_retries(self):
        for field in ("total_ns", "resubmits"):
            with self.subTest(field=field):
                self.rows[-1][field] += 1
                with self.assertRaises(ValueError):
                    self.summary()
                self.rows[-1][field] -= 1

    def test_reject_missing_or_duplicate(self):
        self.rows.pop()
        with self.assertRaises(ValueError):
            self.summary()
        self.rows.append(self.rows[-1])
        with self.assertRaises(ValueError):
            self.summary()


if __name__ == "__main__":
    unittest.main()
