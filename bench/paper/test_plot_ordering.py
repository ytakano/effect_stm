import io
import unittest
from importlib.util import find_spec
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from . import plot, plot_ordering
from .schedule import APPS, mode


class Ordering(unittest.TestCase):
    def setUp(self):
        self.rows = {(f, a, e, 7): dict(
            figure=str(f), app=a, engine=e, workers="7", mode=mode(f), input_sha256=a,
            complete="36", planned="36", incomplete="0", n="36", sum="360", median="8", p99="20")
            for f in (1, 2) for a in APPS for e in ("ss", "mutex", "tl2", "dctl", "dcotl")}

    def test_independent_rankings_and_exact_ties(self):
        self.rows[1, "bayes", "ss", 7].update(median="8.0", sum="359", p99="20.000000000000001")
        self.rows[2, "bayes", "ss", 7]["median"] = "7.5"
        self.rows[1, "bayes", "tl2", 7].update(median="7", n="72", sum="718", p99="21")
        self.rows[2, "bayes", "tl2", 7]["median"] = "7"
        self.rows[2, "bayes", "ss", 1] = {}
        results = plot_ordering.comparisons(self.rows)
        self.assertEqual(len(results), 32)
        self.assertEqual(results["bayes", "mutex"], (0, -1, 1, -1))
        self.assertEqual(results["bayes", "tl2"], (1, 0, -1, 1))
        self.assertEqual(results["yada", "dcotl"], (0, 0, 0, 0))

    def test_mean_uses_exact_totals_even_if_floats_tie(self):
        self.rows[1, "ssca2", "dcotl", 7]["sum"] = str(10**16+1)
        self.rows[1, "ssca2", "ss", 7]["sum"] = str(10**16)
        self.assertEqual(plot_ordering.comparisons(self.rows)["ssca2", "dcotl"], (0, -1, 0, 0))

    def test_require_complete_matching_studies(self):
        key = 2, "genome", "dctl", 7
        for change in (dict(input_sha256="other"), dict(workers="5"), dict(mode="tx"),
                       dict(planned="35"), dict(complete="35"), dict(incomplete="1"),
                       dict(n="35"), dict(median="NaN"), dict(median="-1")):
            with self.subTest(change=change), self.assertRaises(ValueError):
                plot_ordering.comparisons(self.rows | {key: self.rows[key] | change})
        del self.rows[key]
        with self.assertRaisesRegex(ValueError, "missing"):
            plot_ordering.comparisons(self.rows)

    @unittest.skipUnless(find_spec("matplotlib"), "requires Matplotlib")
    def test_framed_markers_and_figure_cleanup(self):
        import matplotlib.pyplot as plt

        results = plot_ordering.comparisons(self.rows)
        results["genome", "mutex"] = (1, -1, -1, -1)
        results["kmeans", "mutex"] = (1, 1, -1, 1)
        results["ssca2", "dcotl"] = (-1, -1, 0, 1)
        output = io.BytesIO()
        before = plt.get_fignums()
        with patch.object(plot_ordering, "draw_grid", wraps=plot_ordering.draw_grid) as grid:
            plot_ordering.draw_ordering(results, output, plot.WIDTH_MM)
        self.assertTrue(output.getvalue().startswith(b"%PDF"))
        self.assertEqual(plt.get_fignums(), before)
        ax = grid.call_args.args[0]
        labels = {t.get_text(): t.get_position() for t in ax.texts}
        marks = [(line.get_xydata()[0], line.get_marker()) for line in ax.lines if line.get_marker() in ("o", "s")]
        marks.extend((t.get_position(), "=") for t in ax.texts if t.get_text() == "=")
        frames = [p.get_bbox() for p in ax.patches if p.get_facecolor()[-1] == 0]
        self.assertEqual(len(frames), 3)
        for app, name, expected in (("Genome", "Mutex", "sooo"), ("K-means", "Mutex", "ssos"),
                                    ("SSCA2", "DCOTL", "oo=s")):
            frame, = [b for b in frames if b.contains(labels["vs "+name][0], labels[app][1])]
            cells = sorted((x, m) for (x, y), m in marks if frame.contains(x, y))
            self.assertEqual("".join(m for _, m in cells), expected)
        with patch("matplotlib.figure.Figure.savefig", side_effect=OSError), self.assertRaises(OSError):
            plot_ordering.draw_ordering(results, output, plot.WIDTH_MM)
        self.assertEqual(plt.get_fignums(), before)

    def test_publication_render_stages_the_extra_figure_with_numbered_figures(self):
        output = Path(self.enterContext(TemporaryDirectory()))
        data = plot.Summary()
        with patch.object(plot, "draw", return_value=[]), patch.object(plot_ordering, "draw_ordering") as draw:
            plot.render_all(data, {}, {}, output)
            draw.assert_not_called()
            original = (output/"axes.json").read_bytes()
            data.ordering = plot_ordering.comparisons(self.rows)
            draw.side_effect = lambda results, path, width: path.write_bytes(b"ordering")
            plot.render_all(data, {}, {}, output)
            self.assertNotEqual(draw.call_args.args[1].parent, output)
            self.assertEqual((output/"ordering.pdf").read_bytes(), b"ordering")
            self.assertEqual((output/"axes.json").read_bytes(), original)
