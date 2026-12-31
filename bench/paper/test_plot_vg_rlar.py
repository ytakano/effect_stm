"""Check pairing and quartiles independently of Matplotlib."""
import unittest

from . import plot_vg_rlar as plot
from . import vg_rlar as vg
from .test_vg_rlar import record


class Ratios(unittest.TestCase):
    def test_quartiles_use_the_repetition_number(self):
        def changed(item):
            r = record(item)
            if item["mode"] == "task" and item["phase"] == "measure":
                rep = item["rep"]
                if item["variant"] == "rlar":
                    r["row"]["elapsed_ns"] = rep**2
                elif item["variant"] == "new":
                    r["row"]["elapsed_ns"] = rep
            return r

        tables = vg.summarize(map(changed, vg.schedule()))
        obs = tables["observations.csv.gz"]
        comparisons = tables["comparisons.csv"]
        ratios = plot.paired(reversed(obs), comparisons)
        c = plot.contrast(ratios, "ss", 7, "task", "new", "rlar")
        self.assertEqual(c.values, list(range(1, 25)))
        self.assertEqual((c.q1, c.median, c.q3, c.faster), (6.75, 12.5, 18.25, 23))
        with self.assertRaisesRegex(ValueError, "bad observation"):
            plot.paired(obs+[obs[96]], comparisons)
        comparisons[-1]["ratio_q3"] += .01
        with self.assertRaisesRegex(ValueError, "paired summary"):
            plot.paired(obs, comparisons)
