import math
import unittest

from .plot import LABELS, panels, scale
from .schedule import APPS, FIGURES, mode


class Axes(unittest.TestCase):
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
