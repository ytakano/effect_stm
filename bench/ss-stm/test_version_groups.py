import io
import unittest
from fractions import Fraction

import version_groups as vg


def fixture():
    rows = [vg.HEADER.split(",")]
    for seed, modes in enumerate(("sit", "its", "tsi", "tis", "ist", "sti"), 1):
        for p in range(3):
            program = ("record", "correct", "signal_at")[(seed - 1 + p) % 3]
            for run, order in enumerate((modes, modes[::-1]), 1):
                for pos, mode in enumerate(order, 1):
                    method = dict(s="ss", i="identity", t="inferred")[mode]
                    rows.append([program, str(seed), str(run), str(pos), method,
                                 "4000000", "100", str(seed + p), "0", "4095"])
    return rows


def read(rows):
    return vg.read_times(io.StringIO("\n".join(",".join(row) for row in rows) + "\n"))


class VersionGroupsTests(unittest.TestCase):
    def test_paired_medians(self):
        times = read(fixture())
        for seed, change in enumerate((8, -2, 1, -1, 2, 10), 1):
            times["record", seed, "inferred", 1] += change
            # The six ratios are 1, 2, ..., 6 despite unequal pair totals.
            for run in (1, 2):
                times["record", seed, "identity", run] = seed * (200 + change)
                times["record", seed, "inferred", run] *= 2
        summary = list(vg.summarize(times))
        self.assertEqual(len(summary), 6)
        self.assertEqual(summary[0], ("record", "identity", Fraction(1, 50),
                                      0, Fraction(7, 2), "faster"))
        self.assertEqual(summary[1][1], "ss")
        self.assertEqual(summary[1][-1], "slower")
        self.assertEqual(summary[-1], ("signal_at", "ss", 0, 0, 1, "undecided"))

    def test_exact_thresholds(self):
        aa, epsilon = Fraction(1, 50), Fraction(1, 10**20)
        fast, slow = Fraction(21, 20), Fraction(20, 21)
        self.assertEqual(vg.decision(fast, aa, aa), "faster")
        self.assertEqual(vg.decision(slow, aa, aa), "slower")
        for ratio in (fast - epsilon, slow + epsilon):
            self.assertEqual(vg.decision(ratio, aa, aa), "undecided")
        for ratio in (fast, slow):
            self.assertEqual(vg.decision(ratio, aa + epsilon, 0), "undecided")
            self.assertEqual(vg.decision(ratio, 0, aa + epsilon), "undecided")

    def test_invalid_fields(self):
        for column, value in enumerate(("correct", "2", "2", "2", "identity", "2000000",
                                        "0", "2", "-1", "4096")):
            with self.subTest(column=column), self.assertRaises(ValueError):
                rows = fixture()
                rows[1][column] = value
                read(rows)
        for column, value in ((6, "1_000"), (6, str((1 << 64) * 10**9)), (7, str(1 << 64))):
            with self.subTest(value=value), self.assertRaises(ValueError):
                rows = fixture()
                for row in rows[1:]:
                    row[column] = value
                read(rows)

    def test_invalid_shape_or_order(self):
        rows = fixture()
        for invalid in (rows[1:], rows[:-1], rows + rows[-1:], rows + [[]],
                        [rows[0][::-1]] + rows[1:], rows[:-1] + [rows[-1][:-1]]):
            with self.assertRaises(ValueError):
                read(invalid)
        for index in (4, 19, 55):
            with self.subTest(index=index), self.assertRaises(ValueError):
                rows = fixture()
                rows[index][4], rows[index+1][4] = rows[index+1][4], rows[index][4]
                read(rows)


if __name__ == "__main__":
    unittest.main()
