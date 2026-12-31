import io
import math
import unittest
from unittest.mock import Mock, patch

from . import plot
from .plot import (LABELS, boxes, draw, focus_axes, focus_boxes, focus_footer, panel_labels, panels,
                   scale, table)
from .schedule import APPS, FIGURES, NAMES, mode


class Axes(unittest.TestCase):
    def test_focus_axes_use_twice_the_pilot_median_in_layout_order(self):
        apps = ["bayes", "labyrinth", "yada", "genome", "ssca2", "vacation", "kmeans", "intruder"]
        rows = [apps[:3], apps[3:5], apps[5:7], apps[7:]]
        medians = dict(zip(apps, [70, 90, 100, 120, 190, 351, 1433.5, 281], strict=True))
        decision = {"panels": {"tx": {"medians": medians, "rows": [APPS[:4], APPS[4:]]}}}
        layout = {"tx": rows, "figures": {"1": {"focus": True}}}
        with patch.object(plot, "draw_focus") as render:
            draw(1, {}, decision, layout, "output")
            render.assert_called_once_with({}, rows, decision, "output")
        axes = focus_axes(rows, decision)
        self.assertEqual([a["apps"] for a in axes], [[app] for app in apps])
        self.assertTrue(all(a["unit"] == "ns" for a in axes))
        self.assertEqual([a["ticks"][-1] for a in axes], [150, 200, 200, 250, 400, 750, 3000, 600])
        self.assertEqual(axes[2]["ticks"], [0, 50, 100, 150, 200])
        medians["bayes"] = 50
        self.assertEqual(focus_axes(rows, decision)[0]["ticks"], [0, 25, 50, 75, 100])
        medians["bayes"] = math.nextafter(50, math.inf)
        self.assertEqual(focus_axes(rows, decision)[0]["ticks"][-1], 125)
        for invalid in (0, -1, math.inf, math.nan):
            medians["bayes"] = invalid
            with self.assertRaisesRegex(ValueError, "axis target"):
                focus_axes(rows, decision)

    def test_focus_preserves_quartiles_and_marks_only_strict_overflow(self):
        entries = [[0, 20, 123456.75, 130000, 150000], [0, 30, 100, 100, 100],
                   [0, 30, 100, 100, 101], [0, 30, 50, 101, 100], None,
                   [0, 30, 50, 100, 100], [0, 30, 101.0, 150, 200]]
        ax = Mock()
        focus_boxes(ax, entries, 100)
        self.assertEqual([(c.args[0], c.args[2]) for c in ax.text.call_args_list],
                         [(0, "123456.75"), (4, "NA"), (6, "101")])
        self.assertEqual([(c.args[0], c.kwargs["marker"], c.kwargs.get("mfc"))
                          for c in ax.plot.call_args_list],
                         [(0, "^", None), (2, "^", "white"), (3, "^", "white"), (6, "^", None)])
        self.assertEqual([c.kwargs["positions"] for c in ax.bxp.call_args_list], [[1], [2], [3], [5]])
        self.assertEqual(ax.bxp.call_args_list[1].args[0][0]["whishi"], 101)
        self.assertEqual(ax.bxp.call_args_list[2].args[0][0]["q3"], 101)

    def test_focus_footer_uses_published_counts_including_zero_completions(self):
        csv = io.StringIO()
        csv.write("figure,app,engine,workers,mode,complete,planned,lower,q1,median,q3,upper\n")
        for f, cases in FIGURES.items():
            for app in APPS:
                for e, p in cases:
                    done = {("bayes", "gl"): 0, ("bayes", "ss"): 9}.get((app, e), 12)
                    csv.write(f"{f},{app},{e},{p},{mode(f)},{done},12,1,2,3,4,5\n")
        csv.seek(0)
        path = Mock()
        path.open.return_value = csv
        data = table(path)
        self.assertIsNone(data[1, "bayes", "gl", 7])
        self.assertEqual(focus_footer(data.runs),
                         "7 workers     ·     Bayes completed 0/12 runs for GL and 9/12 for SS. "
                         "All other cases completed 12/12.")
        data.runs["yada", "tl2"] = (10, 12)
        self.assertIn("847/864 planned runs completed", focus_footer(data.runs))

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
