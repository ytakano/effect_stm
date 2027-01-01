import io
import unittest
from decimal import Decimal
from importlib.util import find_spec
from unittest.mock import Mock, patch

from . import plot, plot_specialization as spec
from .schedule import APPS, FIGURES


class Specialization(unittest.TestCase):
    def setUp(self):
        self.inputs = {a: a+"-input" for a in APPS}
        self.rows = {}
        bases = {(6, "ss"): "130.5", (7, "ss"): "100.5", (6, "tl2"): "170", (7, "tl2"): "120"}
        for f in (6, 7):
            for a in APPS:
                for e, p in FIGURES[f]:
                    stm, variant = e.split("-")
                    self.rows[f, a, e, p] = dict(
                        figure=str(f), app=a, engine=e, workers=str(p), mode="tx", planned="36",
                        complete="36", incomplete="0", input_sha256=self.inputs[a], groups="0",
                        requested="False", id="ss-stm-64" if stm == "ss" else "tl2-bounded-64",
                        pf=str(variant in ("pf", "all")), ro=str(variant in ("ro", "both", "all")),
                        rw=str(variant in ("rw", "both", "all")), median=bases[f, stm])
        self.rows[7, "kmeans", "ss-all", 1]["median"] = "79.5"
        self.rows[7, "kmeans", "ss-both", 1]["median"] = "89.5"
        self.rows[7, "kmeans", "tl2-both", 1]["median"] = "140"
        self.rows[6, "kmeans", "tl2-both", 7]["median"] = "160"

    def test_pooled_savings_use_the_same_stm_and_worker_count(self):
        values = spec.savings(7, self.rows, self.inputs)
        self.assertEqual(len(values), 120)
        self.assertEqual(values["kmeans", 1, "ss-all"], (Decimal("100.5"), 21))
        self.assertEqual(values["kmeans", 1, "ss-both"], (Decimal("100.5"), 11))
        self.assertEqual(values["kmeans", 7, "ss-all"], (Decimal("130.5"), 0))
        self.assertEqual(values["kmeans", 1, "tl2-both"], (120, -20))
        self.assertEqual(values["kmeans", 7, "tl2-both"], (170, 10))
        self.assertEqual([spec.signed(n) for n in (-20, 0, 10)], ["−20", "0", "+10"])
        self.assertEqual([spec.base_label(Decimal(v)) for v in ("70", "120.0", "130.50", "1401.5")],
                         ["70", "120", "130.5", "1401.5"])

    def test_require_complete_conditions_even_for_unplotted_variants(self):
        key = (6, "yada", "ss-pf", 7)
        for change in (dict(planned="35"), dict(complete="35"), dict(incomplete="1"),
                       dict(input_sha256="other"), dict(mode="task"), dict(workers="1"),
                       dict(id="tl2-bounded-64"), dict(pf="False"), dict(requested="True"),
                       dict(median=""), dict(median="0"), dict(median="-1"), dict(median="NaN"),
                       dict(median="Infinity"), dict(median="120"), dict(median="160.5")):
            with self.subTest(change=change), self.assertRaises(ValueError):
                spec.savings(7, self.rows | {key: self.rows[key] | change}, self.inputs)
        del self.rows[key]
        for f in (6, 7):
            with self.assertRaisesRegex(ValueError, "grid"):
                spec.savings(f, self.rows, self.inputs)

    def test_reject_unprintable_base_before_formatting_and_keep_half_nanoseconds(self):
        for value in ("1e-99999999", "10000", "9999.75", "70.000000000000000001"):
            rows = {k: r | dict(median=value) if k[1] == "bayes" else r for k, r in self.rows.items()}
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, "Base label"):
                spec.savings(7, rows, self.inputs)
        rows = {k: r | dict(median="9999.5000") if k[1] == "bayes" else r for k, r in self.rows.items()}
        self.assertEqual(spec.base_label(spec.savings(7, rows, self.inputs)["bayes", 1, "ss-all"].base),
                         "9999.5")

    def test_only_kmeans_at_one_worker_can_differ_between_all_and_both(self):
        for key, value in (((6, "bayes", "ss-both", 7), "120.5"),
                           ((7, "bayes", "ss-all", 1), "90.5"),
                           ((7, "kmeans", "ss-both", 1), "90.5"),
                           ((7, "kmeans", "ss-all", 1), "89.5")):
            with self.subTest(key=key), self.assertRaises(ValueError):
                spec.savings(7, self.rows | {key: self.rows[key] | dict(median=value)}, self.inputs)

    def test_comparison_marks_both_worker_counts_and_labels_the_extra_nanosecond(self):
        values = spec.savings(7, self.rows, self.inputs)
        chart = Mock(width=480)
        spec.comparison(chart, values)
        marks = [c.args for c in chart.mark.call_args_list if c.args[1] > 63]
        self.assertEqual(len(marks), 32)
        self.assertEqual(marks[0][:2], marks[1][:2])
        self.assertEqual([m[2] for m in marks], [1, 7]*16)
        self.assertEqual([m[3] for m in marks[22:24]], [spec.RED, spec.BLUE])
        self.assertEqual(sum(c.args[2] == "+21" for c in chart.text.call_args_list), 1)

    def test_specialization_layout_routes_summary_only_when_requested(self):
        data = plot.Summary()
        data.specialization = self.rows
        decision = dict(inputs=self.inputs, panels={"tx": dict(rows=[APPS])})
        for f in (6, 7):
            with patch.object(spec, "draw_specialization") as render:
                plot.draw(f, data, decision, {"figures": {str(f): {"specialization": True}}}, "out")
                render.assert_called_once_with(f, self.rows, self.inputs, "out", plot.WIDTH_MM)

    @unittest.skipUnless(find_spec("matplotlib"), "requires Matplotlib")
    def test_render_axes_and_reject_overlapping_labels(self):
        for f in (6, 7):
            output = io.BytesIO()
            axes = spec.draw_specialization(f, self.rows, self.inputs, output, plot.WIDTH_MM)
            self.assertTrue(output.getvalue().startswith(b"%PDF"))
            self.assertEqual(axes[0]["ticks"], [-20, -10, 0, 10, 20])
            self.assertEqual(axes[0]["workers"], [7] if f == 6 else [1, 7])
            self.assertEqual(axes[0]["unit"], "ns")
        output = io.BytesIO()
        with patch.dict(spec.HEADINGS, {"ro": "Overlapping heading"}):
            with self.assertRaisesRegex(ValueError, "overlapping"):
                spec.draw_specialization(6, self.rows, self.inputs, output, plot.WIDTH_MM)
        self.assertFalse(output.getvalue())
