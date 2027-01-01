import io
import math
import unittest
from decimal import Decimal
from importlib.util import find_spec
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch

from . import plot, plot_grouping
from .plot import (LABELS, boxes, draw, focus_axes, focus_boxes, focus_footer, panel_labels, panels,
                   scale, table)
from .schedule import APPS, FIGURES, NAMES, SCALING_FIGURES, mode


class VersionGrouping(unittest.TestCase):
    def test_failed_render_does_not_mix_the_old_and_new_figures(self):
        output = Path(self.enterContext(TemporaryDirectory()))
        (output/"figure1.pdf").write_bytes(b"original")

        def draw_one(f, data, decision, layout, path):
            path.write_bytes(b"new")
            if f == 3:
                raise ValueError("bad axes")

        with patch.object(plot, "draw", side_effect=draw_one), self.assertRaisesRegex(ValueError, "bad axes"):
            plot.render_all(None, {}, {}, output)
        self.assertEqual(list(output.iterdir()), [output/"figure1.pdf"])
        self.assertEqual((output/"figure1.pdf").read_bytes(), b"original")

    def test_publication_keeps_ordering_separate_from_original_plot_grid(self):
        selected = Mock()
        selected.main = {(f, a, e, p): dict(figure=str(f), app=a, engine=e, workers=str(p),
                                          mode=mode(f), complete="36", planned="36",
                                          incomplete="0", input_sha256=a, n="36", sum="108", p99="5",
                                          lower=1, q1=2, median=3, q3=4, upper=5)
                         for f, cases in (FIGURES | SCALING_FIGURES).items() for a in APPS for e, p in cases}
        selected.main[2, "kmeans", "dcotl", 7]["median"] = 4
        selected.main[3, "kmeans", "ss-rlar", 7] = {}
        selected.main[9, "kmeans", "ss", 7] = {}
        selected.observations = [{"figure": f, "phase": phase}
                                 for f in ("4", "5", "9") for phase in ("warm", "study")]
        data, decision = plot.publication_data(selected)
        self.assertIs(decision, selected.decision)
        self.assertEqual(len(data), 336)
        self.assertEqual(data.ordering["kmeans", "dcotl"], (0, 0, 0, -1))
        self.assertEqual(len(data.grouping), 32)
        self.assertEqual(data.observations, [{"figure": "5", "phase": "study"}])

    def setUp(self):
        self.rows = {}
        for app, count in zip(APPS, (1, 0, 0, 5, 4, 2, 3, 0), strict=True):
            for engine, _ in FIGURES[3]:
                enabled = engine in ("ss", "tl2")
                used = count if enabled else 0
                self.rows[app, engine] = dict(
                    planned="36", complete="36", incomplete="0", input_sha256=app, median="2000",
                    requested=str(enabled), cells="100", inferred_groups=str(count),
                    inferred_cells=str(2*count), groups=str(used), covered=str(2*used),
                    reserved_bytes="800", active_bytes=str(8*(100-used)), active_reduction=str(used/100))

    def test_rates_use_raw_off_medians_and_sort_by_active_word_savings(self):
        self.rows["bayes", "ss"]["median"] = "1751"
        self.rows["bayes", "tl2"]["median"] = "2249"
        self.rows["kmeans", "ss-all"]["median"] = "1393.5"
        self.rows["kmeans", "ss"]["median"] = "740.5"
        selected, axes = plot_grouping.grouping_data(self.rows)
        apps = ["kmeans", "labyrinth", "vacation", "ssca2", "bayes"]
        self.assertEqual([r.app for r in selected], apps)
        self.assertEqual([r.words for r in selected], [5, 4, 3, 2, 1])
        self.assertEqual(selected[0].ss, Decimal("65300")/Decimal("1393.5"))
        self.assertEqual(selected[-1].ss, Decimal("12.45"))
        self.assertEqual(selected[-1].tl2, Decimal("-12.45"))
        self.assertEqual([axis["metric"] for axis in axes],
                         ["active_version_words_reduction", "median_latency_reduction"])
        self.assertEqual([axis["ticks"] for axis in axes], [[0, 25, 50], [-20, 0, 20, 40, 60]])
        for axis in axes:
            self.assertEqual(axis["unit"], "%")
            self.assertEqual(axis["apps"], apps)
            self.assertEqual(axis["no_groups"], ["genome", "intruder", "yada"])
        self.assertIn("Genome, Intruder and Yada", plot_grouping.no_groups_note(axes[0]["no_groups"]))
        self.assertIn("Bayes had", plot_grouping.no_groups_note(["bayes"]))
        self.assertEqual(plot_grouping.no_groups_note([]), "")

    def test_decimal_labels_round_only_at_display_and_preserve_zero(self):
        for raw, expected in (("0", "0"), ("12.45", "+12.5"), ("-12.45", "−12.5"),
                              ("0.05", "+0.1"), ("-0.05", "−0.1")):
            self.assertEqual(plot_grouping.change_label(Decimal(raw)), expected)
        for raw in ("0.049", "-0.049"):
            with self.assertRaisesRegex(ValueError, "precision"):
                plot_grouping.change_label(Decimal(raw))
        self.assertEqual(plot_grouping.words_label(Decimal("3.125")), "3.13")
        self.assertEqual(plot_grouping.words_label(Decimal("0.001")), "<0.01")

    def test_reject_incomplete_mismatched_or_unusable_conditions(self):
        del_key = ("kmeans", "ss-all")
        with self.assertRaisesRegex(ValueError, "grid"):
            plot_grouping.grouping_data({k: v for k, v in self.rows.items() if k != del_key})
        for field, value in (("complete", "35"), ("planned", "35"), ("incomplete", "1"),
                             ("input_sha256", "other"), ("requested", "False"), ("cells", "99"),
                             ("inferred_groups", "2"), ("inferred_cells", "3"), ("groups", "0"),
                             ("covered", "3"), ("active_bytes", "800"), ("reserved_bytes", "792"),
                             ("active_reduction", "0.99"), ("median", ""), ("median", "0"),
                             ("median", "NaN")):
            key = ("bayes", "tl2")
            with self.subTest(field=field, value=value), self.assertRaises(ValueError):
                plot_grouping.grouping_data(self.rows | {key: self.rows[key] | {field: value}})
        self.rows["genome", "tl2-both"]["median"] = "2000.5"
        with self.assertRaisesRegex(ValueError, "without eligible groups"):
            plot_grouping.grouping_data(self.rows)

    def test_reject_labels_crossing_columns_or_figure_boundary(self):
        fig, ax, label = Mock(), Mock(), Mock()
        ax.texts = [label]
        ax.transData.transform.return_value = (207, 0)
        label.get_window_extent.return_value = Mock(x0=190, x1=215)
        label.get_position.return_value = (190, 45)
        fig.bbox.contains.return_value = True
        with self.assertRaisesRegex(ValueError, "clipped"):
            plot_grouping.check_labels(fig, ax, 224)
        label.get_position.return_value = (190, 234)  # Footer spans both columns.
        plot_grouping.check_labels(fig, ax, 224)
        fig.bbox.contains.return_value = False
        with self.assertRaisesRegex(ValueError, "clipped"):
            plot_grouping.check_labels(fig, ax, 224)

    @unittest.skipUnless(find_spec("matplotlib"), "requires Matplotlib text extents")
    def test_published_latency_extremes_fit_both_sides_of_zero(self):
        # Seven-worker pooled medians from the selected K-means and Labyrinth runs.
        for app, medians in (("kmeans", ("650.5", "1381.5", "1293.5", "1541.5")),
                             ("labyrinth", ("110.0", "90.0", "80.0", "70.0"))):
            for (engine, _), value in zip(FIGURES[3], medians, strict=True):
                self.rows[app, engine]["median"] = value
        selected, _ = plot_grouping.grouping_data(self.rows)
        self.assertEqual([plot_grouping.change_label(r.ss) for r in selected[:2]], ["+52.9", "−22.2"])
        output = io.BytesIO()
        axes = plot_grouping.draw_grouping(self.rows, output, plot.WIDTH_MM)
        self.assertEqual(axes[1]["ticks"][-1], 60)
        self.assertTrue(output.getvalue().startswith(b"%PDF"))

    @unittest.skipUnless(find_spec("matplotlib"), "requires Matplotlib text extents")
    def test_reject_overlapping_stm_and_latency_labels(self):
        # The bar fits, but its numeric label overlaps SS-STM within the right column.
        self.rows["bayes", "ss"]["median"] = "2700"
        output = io.BytesIO()
        with self.assertRaisesRegex(ValueError, r"overlapping figure 3 label: −35\.0"):
            plot_grouping.draw_grouping(self.rows, output, plot.WIDTH_MM)
        self.assertEqual(output.getvalue(), b"")

    def test_reject_negative_bar_reaching_stm_label_origin(self):
        # At −54% the endpoint is past the STM labels but still inside the column.
        self.rows["bayes", "ss"]["median"] = "3080"
        selected, axes = plot_grouping.grouping_data(self.rows)
        with patch.dict("sys.modules", {"matplotlib.patches": Mock()}):
            with self.assertRaisesRegex(ValueError, "latency bar out of range for bayes"):
                plot_grouping.draw_bars(Mock(), plot.WIDTH_MM*72/25.4, 224, selected, axes)


class Axes(unittest.TestCase):
    def test_focus_axes_use_twice_the_pilot_median_in_layout_order(self):
        apps = ["bayes", "labyrinth", "yada", "genome", "ssca2", "vacation", "kmeans", "intruder"]
        rows = [apps[:3], apps[3:5], apps[5:7], apps[7:]]
        medians = dict(zip(apps, [70, 90, 100, 120, 190, 351, 1433.5, 281], strict=True))
        decision = {"panels": {"tx": {"medians": medians, "rows": [APPS[:4], APPS[4:]]}}}
        layout = {"tx": rows, "figures": {"1": {"focus": True}}}
        with patch.object(plot, "draw_focus") as render:
            draw(1, {}, decision, layout, "output")
            render.assert_called_once_with(1, {}, rows, decision, {"focus": True}, "output")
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

    def test_focus_limits_override_only_the_named_app(self):
        decision = {"panels": {"tx": {"medians": dict.fromkeys(APPS, 100)}}}
        for apps in (APPS, APPS[::-1]):
            rows = [apps[:4], apps[4:]]
            expected = focus_axes(rows, decision)
            expected[apps.index("yada")]["ticks"] = [0, 100, 200, 300, 400, 500]
            self.assertEqual(focus_axes(rows, decision, {"yada": 500}), expected)
        for limits in ({"ydaa": 500}, {"yada": True}, {"yada": "500"}, {"yada": 0}):
            with self.subTest(limits=limits), self.assertRaises(ValueError):
                focus_axes(rows, decision, limits)

    def test_completion_uses_figure_one_order_with_or_without_layout_override(self):
        pilot = [APPS[:4], APPS[4:]]
        override = [APPS[3:], APPS[:3]]
        decision = {"panels": {"tx": {"rows": pilot}, "task": {"rows": [APPS[::-1]]}}}
        figures = {"1": {"focus": True}, "2": {"match_figure1": True}}
        for layout, rows in (({}, pilot), ({"tx": override}, override)):
            for f in (1, 2):
                with patch.object(plot, "draw_focus") as render:
                    draw(f, {}, decision, layout | {"figures": figures}, "output")
                    render.assert_called_once_with(f, {}, rows, decision, figures[str(f)], "output")

    @unittest.skipUnless(find_spec("matplotlib"), "requires Matplotlib")
    def test_completion_panels_cover_each_apps_largest_q3_in_ms(self):
        apps = APPS[::-1]
        decision = {"panels": {"tx": {"rows": [apps[:3], apps[3:]]}, "task": {"rows": [APPS]}}}
        data = self.read_summary()
        for i, app in enumerate(apps):
            engine, workers = FIGURES[2][i]
            data[2, app, engine, workers] = [0, 250000, 500000, 2**i*10**6, 10**10]
        with patch.object(plot, "lines", wraps=plot.lines) as lines:
            axes = draw(2, data, decision, {"figures": {"2": {"match_figure1": True}}}, io.BytesIO())
        self.assertEqual([a["apps"] for a in axes], [[app] for app in apps])
        self.assertEqual([a["ticks"][-1] for a in axes], [1.25, 2.5, 5, 10, 20, 40, 75, 150])
        positions = [call.args[0].get_position() for call in lines.call_args_list]
        self.assertLess(positions[0].x1, positions[1].x0)
        for i, (axis, call) in enumerate(zip(axes, lines.call_args_list, strict=True)):
            ax, entries = call.args
            self.assertEqual(positions[i].x0, positions[i % 2].x0)
            self.assertEqual(positions[i].y0, positions[i // 2 * 2].y0)
            if i >= 2:
                self.assertLess(positions[i].y1, positions[i-2].y0)
            self.assertEqual(axis["unit"], "ms")
            self.assertEqual(entries[i][1:4], [.25, .5, 2**i])
            self.assertEqual(ax.get_ylim(), (0, axis["ticks"][-1]))
            self.assertEqual([v.get_text() for v in ax.get_yticklabels()],
                             [f"{x:g}" for x in axis["ticks"]])
            self.assertEqual(ax.get_xlabel(), "Workers")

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

    def read_summary(self):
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
        return table(path)

    def test_grouping_plot_receives_raw_summary_rows(self):
        data = self.read_summary()
        self.assertEqual(data.grouping["bayes", "ss"]["median"], "3")
        decision = {"panels": {"tx": {"rows": [APPS[:4], APPS[4:]]}}}
        with patch.object(plot_grouping, "draw_grouping") as render:
            draw(3, data, decision, {"figures": {"3": {"version_grouping": True}}}, "output")
            render.assert_called_once_with(data.grouping, "output", plot.WIDTH_MM)

    def test_focus_footer_uses_published_counts_including_zero_completions(self):
        data = self.read_summary()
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
