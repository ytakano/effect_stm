"""Tiny synthetic archives. No benchmark process or real run data."""
from collections import Counter
from contextlib import redirect_stdout
from io import StringIO
import math
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from . import archive, check_kmeans as ck, kmeans_checks as km, report
from .schedule import schedule
from .verify import COUNT_KEYS


def fixture(item):
    engine, p = item["engine"], item["workers"]
    diag = item["phase"] == "diagnostic"
    n = 5445506 - 3844*(7-p)
    workers = [dict.fromkeys(COUNT_KEYS, 0) for _ in range(p)]
    w = workers[0]
    w.update(requests=n, completed=n)
    if engine != "mutex":
        conflicts = (3 if engine.endswith("rlar") else 1) if p == 7 else 0
        w.update(attempts=n+conflicts, conflicts=conflicts, calls=n, max_calls=1)
    diagnostics = []
    if diag:
        ss = engine.startswith("ss")
        heads = dict(off=33, legacy=9, rlar=5, new=1)[km.VARIANTS[engine]]
        aggregate = {33: 9, 9: 3, 5: 2, 1: 1}[heads]
        locks = (65536*(1+heads)+21845+p)*62 + (15*heads+2)*61
        reads = (65536*34+21845+p)*62
        checked = (65536*math.comb(heads+1, 2)+60*p*math.comb(aggregate, 2))*62 if ss else reads
        updates = n-61*p*62
        clock = 0 if ss else updates
        d = dict.fromkeys(km.REASONS, 0)
        d.update(attempts=w["attempts"], conflict_read=w["conflicts"], validations=updates,
                 clock_cas_attempts=clock, cas_attempts=clock+locks, rechecked_versions=checked,
                 scans=checked+reads, read_registrations=reads+541*p*62, unlogged_reads=0,
                 prefetches=0, prefetched_words=0, read_only=0, single_reads=0, single_writes=0,
                 single_read_hints=0, single_write_hints=0)
        diagnostics = [d]+[dict.fromkeys(d, 0) for _ in range(p-1)]
    hist = dict(n=0, sum=0, min=None, max=None, bins=[])
    if item["mode"] == "tx":
        hist = dict(n=n, sum=513*n+1, min=513, max=514, bins=[[512, n-1], [513, 1]])
    details = dict(points=65536, clusters=15, iterations=62, units=4063232, success=4063232,
                   counts=km.FULL_COUNTS, changes=km.FULL_CHANGES, sse=304321.71960574697)
    row = dict(case=item, workers=workers, diagnostics=diagnostics, diagnostic_build=diag,
               status="complete", work_status="complete", elapsed_ns=100+item["rep"], hist=hist,
               input_sha256=km.FULL_INPUT, details=details, layout={},
               resident_vm_bytes=4096, control_stack_bytes=4096)
    return dict(item=item, row=row, session="test", utc="test", attempt=1, wall_ns=1000)


class CrossCheck(unittest.TestCase):
    def test_clipped_bucket_midpoints_and_exact_mean(self):
        # Extremes at 513 and 1026 clip [512,513] and [1024,1027].
        parts = [ck.Samples(Counter({512: 1, 513: 1}), 1027, 513, 514),
                 ck.Samples(Counter({768: 2}), 2052, 1026, 1026)]
        d = ck.distribution(parts, "tx")
        self.assertEqual(d["mean"], 3079/4)
        self.assertEqual(d["q1"], 514.125)
        self.assertEqual(d["median"], (514.5+1025)/2)
        self.assertEqual(d["p95"], 1025)
        self.assertEqual(d["p99"], 1025)

    def test_pair_directions_denominators_and_unmatched_rounds(self):
        def example(ns, conflicts):
            return ck.Round(ck.Samples(Counter([ns]), ns, ns, ns), ns,
                            dict(completed=10, attempts=10+conflicts, conflicts=conflicts))
        left = {1: example(10, 4), 2: example(20, 0), 3: example(8, 2), 4: example(500, 100)}
        right = {1: example(20, 1), 2: example(10, 0), 3: example(8, 6), 5: example(500, 100)}
        pair = ck.comparison(left, right, "task", True)
        self.assertEqual(pair["paired_completions"], 30)
        self.assertEqual([pair[k] for k in ("fewer", "tied", "more")], [1, 1, 1])
        self.assertEqual(pair["ratio_q1"], .75)
        self.assertEqual(pair["ratio_q3"], 1.5)
        self.assertEqual(pair["conflicts_target_over_reference_pairs"], 2)
        self.assertEqual(pair["conflicts_target_over_reference_q1"], .9375)
        self.assertEqual(pair["attempts_target_over_reference_pairs"], 3)
        self.assertEqual(pair["reference_conflict_rate"], 6/36)
        self.assertEqual(pair["target_attempts_per_completion"], 37/30)
        self.assertEqual(pair["conflict_reduction"], -1/6)
        zero = ck.comparison({2: left[2]}, {2: right[2]}, "task", True)
        self.assertEqual(zero["tied"], 1)
        self.assertIsNone(zero["conflict_reduction"])
        self.assertIsNone(zero["conflicts_target_over_reference_median"])
        self.assertEqual(zero["attempts_target_over_reference_median"], 1)
        unmatched = ck.comparison({1: left[1]}, {2: right[2]}, "task", True)
        self.assertEqual(unmatched["paired_completions"], 0)
        self.assertIsNone(unmatched["speedup"])
        self.assertIsNone(unmatched["target_conflict_rate"])

    def test_large_counts_and_interpolated_tail(self):
        # Only two bins, with p99 straddling their boundary.
        n = 10**10
        part = ck.Samples(Counter({1: 99*n//100, 101: n//100}), 2*n, 1, 101)
        d = ck.distribution([part], "tx")
        self.assertEqual((d["median"], d["p95"], d["p99"], d["p999"]), (1, 1, 2, 101))
        self.assertEqual(d["outliers"], n//100)
        self.assertEqual(d["mean"], 2)

    def campaign(self, stage):
        base = Path(self.enterContext(TemporaryDirectory()))
        output = base/"publication"/stage
        plan = schedule(stage, kmeans=True)
        if stage == "study":
            # Keep all warm-ups and repetitions for just the two paired arms.
            variants = [("ss-rlar", 7), ("ss", 7)]
            plan = [i for i in plan if i["figure"] == 9 and (i["engine"], i["workers"]) in variants]
            self.enterContext(patch.object(ck, "schedule", return_value=plan))
            self.enterContext(patch.object(ck, "contrasts", return_value=[
                (9, "ss", 7, "rlar_over_vg", "ss-rlar", 7)]))
            self.enterContext(patch.object(report, "KMEANS_FIGURES", {9: variants}))
            self.enterContext(patch.object(report, "contrasts", side_effect=lambda f, e, p, *, kmeans, scaling:
                              [("rlar_over_vg", "ss-rlar", p)] if e == "ss" else []))
        manifest = dict(stage=stage, plan=plan, kmeans=True, format=2)
        archive.save(base/stage/"manifest.gz", manifest)
        series = archive.sha(archive.packed(manifest))
        records, rejected = {}, {}
        for i, item in enumerate(plan):
            rec = fixture(item)
            rec.update(ordinal=i+len(rejected), series=series)
            if stage == "study":
                if i == 0:
                    bad = dict(rec["row"], status="environment", clock_error="inconsistent: skew")
                    archive.record_round(base/stage, rec | dict(row=bad))
                    rejected[i] = [bad["clock_error"]]
                    rec.update(ordinal=i+1, attempt=2)
                if i in (1, 6):
                    rec["row"].update(status="timeout", work_status="timeout")
            archive.record_round(base/stage, rec)
            records[i] = rec
        tables = report.summarize(records, rejected, stage, kmeans=True)
        tables["environment.json"] = dict(kmeans=True, manifest_sha256=series, stage=stage)
        self.enterContext(redirect_stdout(StringIO()))
        report.export(tables, output)
        with patch.object(archive, "pooled", side_effect=AssertionError), \
                patch.object(report, "summarize", side_effect=AssertionError):
            ck.check(stage, base, output)
        return base, output, tables

    def test_pilot_all_contrasts_and_corrupt_quantile(self):
        base, output, tables = self.campaign("pilot")
        tables["summary.csv"][0]["p99"] += 1
        report.export(tables, output)
        with self.assertRaisesRegex(ValueError, "p99"):
            ck.check("pilot", base, output)

    def test_study_warmups_retake_timeout_and_corrupt_denominator(self):
        base, output, tables = self.campaign("study")
        pair, = tables["comparisons.csv"]
        self.assertEqual(pair["pairs"], 35)
        pair["paired_completions"] += 1
        report.export(tables, output)
        with self.assertRaisesRegex(ValueError, "paired_completions"):
            ck.check("study", base, output)

    def test_diagnostic_corrupt_lock_total_and_moved_worker_conflict(self):
        base, output, tables = self.campaign("diagnostic")
        tables["diagnostics.csv"][0]["lock_cas_attempts"] += 1
        report.export(tables, output)
        with self.assertRaisesRegex(ValueError, "lock_cas_attempts"):
            ck.check("diagnostic", base, output)
        row = fixture(schedule("diagnostic", kmeans=True)[0])["row"]
        row["diagnostics"][0]["conflict_read"] -= 1
        row["diagnostics"][1]["conflict_read"] += 1
        with self.assertRaisesRegex(ValueError, "worker conflict reasons"):
            ck.diagnostic(row, ck.tally(row["workers"]))
