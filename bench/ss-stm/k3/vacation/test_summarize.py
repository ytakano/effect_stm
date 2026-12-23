import csv
from io import StringIO
from itertools import product
import unittest

from summarize import CELL_MODES, MODES, MULTI_MODES, REQUESTS, SPANS, WORKERS, load, summarize


def fixture(modes=MODES, target="conflict"):
    rows = ["round,workers,span,name,requests,ns,conflicts,grouped,reissues\n"]
    for i, p, s, name in product(range(13), WORKERS, SPANS, modes):
        ns = 1000 if name == target and i else 2000
        rows.append(f"{i},{p},{s},{name},{REQUESTS},{ns},0,0,0\n")
    return rows


class SummaryTest(unittest.TestCase):
    def test_multi_cell_paired_with_previous_multi_key(self):
        rows = fixture(CELL_MODES, "cell-multi")
        with self.assertRaises(ValueError):
            load(rows, MULTI_MODES)
        out = StringIO()
        summarize([load(rows, CELL_MODES)], csv.writer(out), cell=True)
        out.seek(0)
        results = {row["mode"]: row for row in csv.DictReader(out)}
        self.assertEqual(float(results["multi"]["paired_cell_multi_over_mode"]), 2)
        self.assertEqual(int(results["multi"]["cell_multi_wins"]), 12)
        self.assertEqual(results["cell-multi"]["cell_multi_wins"], "NA")
        for mode in ("tracked-direct", "cell-direct"):
            bad = [r.replace(",0,0,0\n", ",1,1,0\n") if f",4,1,{mode}," in r else r for r in rows]
            with self.assertRaises(ValueError):
                load(bad, CELL_MODES)

    def test_multi_key_targets_and_inputs_are_distinct(self):
        rows = [line.replace("tracked-car", "multi") for line in fixture()]
        with self.assertRaises(ValueError):
            load(rows)
        with self.assertRaises(ValueError):
            load(fixture(), MULTI_MODES)
        out = StringIO()
        summarize([load(rows, MULTI_MODES)], csv.writer(out), multi=True)
        out.seek(0)
        results = {row["mode"]: row for row in csv.DictReader(out)}
        self.assertEqual(float(results["conflict"]["paired_multi_over_mode"]), 0.5)
        self.assertEqual(int(results["conflict"]["multi_wins"]), 0)
        self.assertEqual(results["multi"]["multi_wins"], "NA")

    def test_matched_rounds_across_launches(self):
        runs = load(fixture())
        out = StringIO()
        summarize([runs, runs], csv.writer(out))
        out.seek(0)
        result = next(csv.DictReader(out))
        self.assertEqual(result["mode"], "direct")
        self.assertEqual(float(result["paired_conflict_over_mode"]), 2)
        self.assertEqual(int(result["conflict_wins"]), 24)
        self.assertEqual(int(result["pairs"]), 24)

    def test_reject_incomplete_or_inconsistent_runs(self):
        rows = fixture()
        for invalid in [rows[:-1], rows + rows[-1:], rows[:-1] + [rows[-1][:-2] + "1\n"]]:
            with self.assertRaises(ValueError):
                load(invalid)
