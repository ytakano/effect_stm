"""Check pairing, quartiles and the two scales of the direct comparison."""
from importlib.util import find_spec
from itertools import product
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

    @unittest.skipUnless(find_spec("matplotlib"), "requires Matplotlib")
    def test_outlier_visible_without_compressing_quartiles(self):
        from matplotlib.figure import Figure

        rows = {}
        for mode, backend, workers in product(plot.MODES, plot.BACKENDS, (1, 7)):
            key = backend, workers, mode, "new", backend+"-rlar"
            rows[key] = plot.Contrast([1.0]*24, 1, 1, 1, 0)
        values = [.13]+[.99]*6+[1.01]*10+[1.03]*7
        rows["tl2", 7, "task", "new", "tl2-rlar"] = plot.Contrast(values, .99, 1.01, 1.03, 17)
        fig = Figure(figsize=(11.8, 5.6))
        plot.head_to_head(fig, rows)
        full, detail = fig.axes
        for ax in fig.axes:
            self.assertEqual(ax.get_xscale(), "linear")
            self.assertEqual(len(ax.collections), 8)
            self.assertTrue(any(list(line.get_xdata()) == [1, 1] for line in ax.lines))
        self.assertLess(full.get_xlim()[0], .13)
        self.assertGreater(full.get_xlim()[1], 1.03)
        for points, c in zip(full.collections, rows.values(), strict=True):
            self.assertEqual(list(points.get_offsets()[:, 0]), c.values)
        low, high = detail.get_xlim()
        self.assertTrue(.9 < low < .99 < 1.03 < high < 1.1)
        self.assertIn([.99, 1.03], [list(line.get_xdata()) for line in detail.lines])
        self.assertEqual(detail.collections[-1].get_offsets()[0, 0], 1.01)
        self.assertTrue({"1.010", "17 / 24"} <= {label.get_text() for label in fig.texts})
