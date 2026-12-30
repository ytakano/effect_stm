import contextlib
import io
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from . import test_report
from .report import export, summarize
from .schedule import APPS, schedule
from .tables import NA, fmt, render, tabular


class Tables(unittest.TestCase):
    def test_rounding_missing_zero_and_tiny_values(self):
        self.assertEqual(fmt(""), NA)
        self.assertEqual(fmt(None), NA)
        self.assertEqual(fmt("0.0"), "0.00")
        self.assertEqual(fmt(0.0001), "$<0.01$")
        self.assertEqual(fmt("5000000", 1, 1e-6), "5.0")
        for invalid in (-1, "inf", "nan"):
            with self.assertRaisesRegex(ValueError, "invalid value"):
                fmt(invalid)
        with self.assertRaisesRegex(ValueError, "grouping"):
            tabular(["A", "B"], [["A", "B"]], bands=[(2, "values")])

    def test_full_grid_from_reports_and_no_mix_across_builds(self):
        with TemporaryDirectory() as td, contextlib.redirect_stdout(io.StringIO()):
            base = Path(td)
            records = {i: test_report.Reporting.observation(it)
                       for i, it in enumerate(schedule("study"))}
            for v in records.values():
                v["row"]["layout"] = dict(cells=12, reads=3, writes=1, groups=2, covered=4,
                                          reserved_bytes=96, active_bytes=80, active_reduction=1/6)
            tables = summarize(records, {}, "study")
            decision = dict(schedule="x", build="a", inputs={a: a for a in APPS})
            env = dict(stage="study", binary="a", revision="rev", schedule_sha256="x")
            tables.update({"environment.json": env, "decision.json": decision})
            export(tables, base/"study")
            counts = dict(prefetched_words=0, unlogged_reads=1, self_validations=0, attempts=2,
                          pf_per_attempt=0, ro_per_attempt=.5, read_hit_rate=None,
                          write_hit_rate=None, rechecked_versions=6, scans=3, read_registrations=1)
            diagnostic = {"diagnostics.csv": [it | counts for it in schedule("diagnostic")],
                          "environment.json": env | dict(stage="diagnostic", binary="b"),
                          "decision.json": decision}
            export(diagnostic, base/"diagnostic")
            out = render(base)
            self.assertEqual(len(out), 13)
            self.assertIn("TL2 到達率", out["one"])
            self.assertEqual(out["work"].count("SS (1)"), len(APPS))
            self.assertEqual(out["hits"].count("TL2 (7)"), len(APPS))
            self.assertIn("36/36", out["paired"])
            self.assertIn("16.67", out["versions"])
            self.assertIn("1.500", out["work"])
            self.assertIn(r"\cmidrule(lr){2-6}", out["speed"])
            diagnostic["environment.json"]["binary"] = "a"
            export(diagnostic, base/"diagnostic")
            with self.assertRaisesRegex(ValueError, "diagnostic build"):
                render(base)
