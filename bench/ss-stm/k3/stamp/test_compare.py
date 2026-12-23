import csv
from io import StringIO
from statistics import median
import unittest

from compare import NEW, ROOT, compare, read_launch


class CompareTest(unittest.TestCase):
    def test_missing_duplicate_and_inconsistent_launches(self):
        with (ROOT / "new/intruder.csv").open() as f:
            rows = list(csv.DictReader(f))
        for invalid in [rows[:-1], rows + rows[-1:], [dict(rows[0], ms="nan"), *rows[1:]]]:
            with self.assertRaises(ValueError):
                read_launch(invalid, "intruder", [NEW], {})

    def test_sequential_equivalence(self):
        with (ROOT / "new/labyrinth1.csv").open() as f:
            rows = list(csv.DictReader(f))
        sequential = {}
        read_launch(rows, "labyrinth", [NEW], sequential)
        r = next(r for r in rows if r["workers"] == "1" and r["mode"] == "dense")
        r["length"] = str(int(r["length"]) + 1)
        with self.assertRaisesRegex(ValueError, "sequential routing mismatch"):
            read_launch(rows, "labyrinth", [NEW], sequential)

    def test_rates_and_direction(self):
        out = StringIO()
        compare(out)
        rows = list(csv.DictReader(StringIO(out.getvalue())))
        self.assertEqual(len(rows), 44)
        for r in rows:
            self.assertAlmostEqual(float(r["vs_double_k3"]),
                                   float(r[NEW]) / float(r["double-k3"]), delta=0.0001)
        for unit, count in [("routes", "routed"), ("requests", "requests")]:
            values = []
            for n in range(1, 4):
                with (ROOT / f"new/labyrinth{n}.csv").open() as f:
                    values.extend(int(r[count]) / float(r["ms"]) / 1000 for r in csv.DictReader(f)
                                  if r["round"] != "0" and r["workers"] == "8" and r["mode"] == "dense")
            self.assertEqual(len(values), 27)
            row = next(r for r in rows if r["case"] == "dense" and r["workers"] == "8"
                       and r["million_per_second"] == unit)
            self.assertAlmostEqual(float(row[NEW]), median(values), places=5)
