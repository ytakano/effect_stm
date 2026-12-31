import math
import unittest
from unittest.mock import Mock

from .plot import LABELS, boxes, panel_labels, panels, scale
from .schedule import APPS, FIGURES, NAMES, mode


class Axes(unittest.TestCase):
    def test_single_panel_medians_stay_in_ns_on_a_microsecond_axis(self):
        raw = [[0, 10, 100.26+i, 200, 500] for i in range(len(LABELS[1]))]
        raw[5] = [10, 500, 1200, 3000, 5000]
        raw[6] = None
        unit, factor, _ = scale(raw[5][-1])
        self.assertEqual(unit, "µs")
        title, labels = panel_labels(1, ["intruder"], "intruder", raw, dict(median_labels=True))
        self.assertEqual(title, "Intruder (medians below in ns)")
        self.assertEqual(labels, ["GL\n100.3", "TL2\n101.3", "NOrec\n102.3", "DCTL\n103.3",
                                  "DCOTL\n104.3", "2PLSF\n1200.0", "MV\nNA", "SS\n107.3",
                                  "Mutex\n108.3"])
        ax = Mock()
        scaled = [[x/factor for x in v] if v else None for v in raw]
        boxes(ax, 1, scaled, 90, labels)
        ax.set_xticks.assert_called_once_with(range(9), labels, rotation=0)
        ax.text.assert_not_called()
        self.assertEqual(ax.bxp.call_args_list[5].args[0][0]["whishi"], 5)

    def test_median_labels_require_explicit_opt_in_and_a_single_app_in_figure_one(self):
        for f, row, opts in ((1, ["intruder"], {}), (1, ["intruder"], dict(median_labels=False)),
                             (1, APPS[:4], dict(median_labels=True)),
                             (1, APPS[4:], dict(median_labels=True)),
                             (3, ["intruder"], dict(median_labels=True))):
            with self.subTest(figure=f, row=row, opts=opts):
                raw = [None]*len(LABELS[f])
                title, labels = panel_labels(f, row, row[0], raw, opts)
                self.assertEqual((title, labels), (NAMES[row[0]], None))
                ax = Mock()
                boxes(ax, f, raw, 60, labels)
                ax.set_xticks.assert_called_once_with(range(len(raw)), LABELS[f], rotation=60)
                self.assertEqual(ax.text.call_count, len(raw))

    def test_four_to_six_linear_ticks_cover_tail(self):
        for exp in range(-1, 14):
            for mantissa in (1, 1.00001, 1.7, 2, 2.49, 4.5, 7, 9.999):
                peak = mantissa*10**exp
                unit, factor, ticks = scale(peak)
                self.assertTrue(4 <= len(ticks) <= 6)
                self.assertAlmostEqual(ticks[0], 0)
                self.assertGreaterEqual(ticks[-1]*factor, peak)
                delta = ticks[1]
                normalized = delta/10**math.floor(math.log10(delta))
                self.assertTrue(any(math.isclose(normalized, x) for x in (1, 2, 2.5, 5, 10)))
        with self.assertRaisesRegex(ValueError, "clipping"):
            scale(500, dict(unit="ns", intervals=4, step=100))

    def test_layout_and_variant_order(self):
        layout = {"panels": {m: {"rows": [APPS[:4], APPS[4:]]} for m in ("task", "tx")}}
        for f in FIGURES:
            self.assertEqual(panels(layout, {}, f), [APPS[:4], APPS[4:]])
            if f != 2:
                self.assertEqual(len(FIGURES[f]), len(LABELS[f]))
            rows = [APPS[:3], APPS[3:6], APPS[6:]]
            self.assertEqual(panels(layout, {mode(f): rows}, f), rows)
            with self.assertRaises(ValueError):
                panels(layout, {mode(f): rows[:-1]}, f)
