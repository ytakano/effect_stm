"""Full-size comparison, including corruption and partial-completion cases."""
from contextlib import redirect_stdout
from copy import deepcopy
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from . import kmeans_checks as km, report, verify, vg_rlar, test_report
from .schedule import schedule
from .test_vg_rlar import record


def sample(engine, p=7, phase="diagnostic"):
    item = next(i for i in vg_rlar.schedule() if i["engine"] == engine and i["workers"] == p
                and i["phase"] == phase and i["mode"] == "task")
    row = record(item)["row"]
    for d in row["diagnostics"]:
        d.update(dict.fromkeys(km.REASONS, 0))
    if row["versions"]["groups"]:
        marker = {"rlar": "Rlar", "legacy": "Legacy", "new": ""}[item["variant"]]
        row["layout"]["backend"] = f"Engine<module::kmeans::tx::__{marker}VersionGroups, ()>"
    return row


def check(row):
    return verify.validate(row, row["case"], row["diagnostic_build"], kmeans=True)


class KMeans(unittest.TestCase):
    def test_full_input_requires_every_iteration_and_the_right_number_of_claims(self):
        row = sample("ss-rlar", phase="measure")
        row["case"]["smoke"] = False
        row.update(input_sha256=km.FULL_INPUT, traces=[{}], control_ticks=[0, 1])
        row["details"].update(points=65536, units=4063232, success=4063232, iterations=62,
                              counts=km.FULL_COUNTS, changes=km.FULL_CHANGES, sse=304321.71960574697)
        w = row["workers"][0]
        for field in ("completed", "requests", "calls", "attempts"):
            w[field] += 5445506 - 5644
        self.assertEqual(check(row)["completed"], 5445506)
        for changes in (dict(input_sha256=km.INPUT), dict(details=row["details"] | {"sse": 304321}),
                        dict(details=row["details"] | {"changes": [65536]+[0]*61}),
                        dict(layout=row["layout"] | {"backend": "::kmeans::tx::__VersionGroups,"})):
            with self.subTest(fields=changes.keys()), self.assertRaises(ValueError):
                check(row | changes)
        for field in ("completed", "requests", "calls", "attempts"):
            w[field] -= 1
        with self.assertRaisesRegex(ValueError, "requests"):
            check(row)

    def test_per_worker_reasons_and_clock_reservations(self):
        for engine in km.VARIANTS.keys() - {"single", "multi"}:
            row = sample(engine)
            w, d = row["workers"][0], row["diagnostics"][0]
            w["attempts"] += 1
            w["conflicts"] += 1
            d["attempts"] += 1
            d["conflict_read"] = 1
            self.assertEqual(check(row)["conflicts"], 1)
            for reason in ("conflict_begin", "conflict_clock", "conflict_validation"):
                if reason == "conflict_validation" and engine.startswith("ss"):
                    continue
                damaged = deepcopy(row)
                damaged["diagnostics"][0].update({"conflict_read": 0, reason: 1})
                with self.subTest(engine=engine, reason=reason), self.assertRaises(ValueError):
                    check(damaged)
            d["conflict_read"] = 0
            row["diagnostics"][1]["conflict_read"] = 1
            with self.assertRaisesRegex(ValueError, "conflict reasons"):
                check(row)
            alone = sample(engine, 1)
            check(alone)
            alone["workers"][0]["attempts"] += 1
            alone["workers"][0]["conflicts"] += 1
            alone["diagnostics"][0]["attempts"] += 1
            alone["diagnostics"][0]["conflict_read"] += 1
            with self.assertRaisesRegex(ValueError, "uncontended"):
                check(alone)

    def test_no_unmatched_denominators_or_infinite_ratios(self):
        def data(n, work=100):
            return dict(workers=[dict(completed=work, conflicts=n, attempts=n+work)])
        a = {1: data(8), 2: data(0), 4: data(2), 5: data(900)}
        b = {1: data(6), 2: data(0), 4: data(1), 7: data(3000)}
        r = report.paired_conflicts(a, b)
        self.assertEqual((r["fewer"], r["tied"], r["more"]), (2, 1, 0))
        self.assertEqual((r["paired_completions"], r["reference_attempts"], r["target_attempts"]),
                         (300, 310, 307))
        self.assertEqual(r["reference_conflict_rate"], 10/310)
        self.assertEqual(r["target_attempts_per_completion"], 307/300)
        self.assertEqual(r["conflict_reduction"], .3)
        self.assertEqual(r["conflicts_target_over_reference_pairs"], 2)
        self.assertEqual(r["conflicts_target_over_reference_median"], .625)
        self.assertEqual(r["attempts_target_over_reference_pairs"], 3)
        self.assertIsNone(report.paired_conflicts({1: data(0)}, {1: data(0)})["conflict_reduction"])
        with self.assertRaisesRegex(ValueError, "different K-means work"):
            report.paired_conflicts(a, {1: data(0, 10)})

    def test_new_summary_has_isolated_tx_task_and_worker_pairs(self):
        records = {i: test_report.Reporting.observation(item)
                   for i, item in enumerate(schedule("study", kmeans=True))}
        tables = report.summarize(records, {}, "study", kmeans=True)
        self.assertEqual(len(tables["summary.csv"]), 55)
        rows = [r for r in tables["comparisons.csv"] if r["contrast"] == "rlar_over_vg"]
        self.assertEqual({(r["engine"], r["reference"], r["workers"], r["mode"]) for r in rows},
                         {(e, e+"-rlar", p, m) for e in ("ss", "tl2") for p in (1, 7)
                          for m in ("tx", "task")})
        for r in rows:
            self.assertEqual((r["pairs"], r["paired_completions"]), (36, 72))

    def test_reject_overwriting_a_different_series_before_writing_any_files(self):
        with TemporaryDirectory() as directory, redirect_stdout(StringIO()):
            root = Path(directory)
            original = dict(stage="study", manifest_sha256="a"*64)
            old = {"summary.csv": [dict(value=3)], "environment.json": original}
            saved = report.export(old, root)
            for delta in (dict(kmeans=True), dict(stage="pilot"), dict(manifest_sha256="b"*64)):
                with self.assertRaisesRegex(ValueError, "different measurement series"):
                    report.export({"summary.csv": [], "environment.json": original | delta}, root)
                self.assertEqual(saved, report.export(old, root, check=True))
