"""Regression tests for comparison statistics independent of the measurement hosts."""
import csv
from fractions import Fraction as F
import json
from pathlib import Path
import tempfile
import unittest

if __package__:
    from . import comparison_stats as stats
else:
    import comparison_stats as stats


def group(**options):
    return dict(candidate="tl2", bits=32, workload="churn", mode="throughput",
                workers=2, sync="parallel", seed=1, labels="AB") | options


def data():
    return dict(requests=10, successes=8, elapsed_ns=100, latency_ns=[],
                terminals={"success": 8, "retry_limit": 1, "would_block": 1},
                extra=dict(memory=dict(shared_bytes=128, scratch_bytes=64, peak_shared_bytes=168),
                           attempts=10, conflicts=1))


def records(g):
    return [dict(label=label, spec=dict(attempts=limit), data=data())
            for label in g["labels"] for limit in (1, 8)]


class Stats(unittest.TestCase):
    def test_compact_percentiles_and_tables_match_full_rows(self):
        for workload in ("churn", "grow", "cancel"):
            g = group(workload=workload, mode="latency")
            raw = records(g)
            for i, row in enumerate(raw):
                d = row["data"]
                samples = [2**63 + i, 9, 3, 1, 10, 7, 10, 0]
                d["latency_ns"] = samples
                if workload in stats.STAGES:
                    d["extra"]["stages_ns"] = dict.fromkeys(stats.STAGES[workload], samples)
                    d["extra"]["stages_ns"]["prepare"] = [0] * len(samples)
            compact = json.loads(json.dumps(stats.compact_rows(g, raw)))
            self.assertNotIn("latency_ns", compact[0]["data"])
            self.assertNotIn("stages_ns", compact[0]["data"]["extra"])
            self.assertIn("latency_ns", raw[0]["data"])
            expected = stats.group_metrics(g, raw, True)
            self.assertEqual(expected[1, "A", "p99_ns"], F(93 * 2**63 + 70, 100))
            self.assertEqual(stats.group_metrics(g, compact, True), expected)
            before, _ = self.summary([(0, g, raw, None)])
            after, _ = self.summary([(0, g, compact, None)])
            for path in before.iterdir():
                self.assertEqual(path.read_bytes(), (after / path.name).read_bytes())

    def test_compact_latency_distinguishes_missing_and_zero(self):
        for samples, p99 in [([], None), ([0], 0), ([0, 1], F(99, 100)), ([1] * 101, 1)]:
            summary = stats.latency_summary(samples)
            stats.validate_latency_summary(dict(latency_summary=summary), len(samples))
            self.assertEqual(stats.p99_ns(summary), p99)
        for count, total, scaled in [(0, 0, 0), (1, 5, 499), (2, -1, 0), (2, 1, 101),
                                     (2, 10, None), (False, 0, None), (2, 10, True)]:
            summary = dict(count=count, total_ns=total, p99_x100=scaled)
            with self.assertRaisesRegex(ValueError, "latency summary"):
                stats.validate_latency_summary(dict(latency_summary=summary), count)
        with self.assertRaisesRegex(ValueError, "latency summary"):
            stats.validate_latency_summary(dict(latency_summary=stats.latency_summary([1])), 2)

    def summary(self, source, profile="smoke", groups=None):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        out = Path(tmp.name) / "out"
        m = dict(options=dict(profile=profile, suite="segment"),
                 exclusions=["a predeclared exclusion"], thresholds=stats.THRESHOLDS)
        if groups is not None:
            m["groups"] = groups
        stats.summarize(m, source, out)
        with (out/"summary.csv").open() as f:
            return out, list(csv.DictReader(f))

    def test_all_missing_and_partial_corruption_are_visible(self):
        g = group()
        other = group(sync="handoff", labels="ABCD")
        bad = records(other)
        del bad[-1]["data"]["extra"]["memory"]["shared_bytes"]
        out, summary = self.summary([(0, g, None, "missing"), (1, g | {"seed": 2}, None, "checksum"),
                                     (2, other, bad, None), (3, other | {"seed": 2}, records(other), None)])
        rates = {(r["sync"], r["attempts"]): r for r in summary
                 if r["side"] == "B/A" and r["metric"] == "commits_s_ratio"}
        for limit in ("1", "8"):
            missing = rates["parallel", limit]
            self.assertEqual((missing["n"], missing["missing"], missing["median"]), ("0", "2", "NA"))
            good = rates["handoff", limit]
            self.assertEqual((good["n"], good["missing"], good["median"]), ("1", "1", "1"))
        self.assertEqual({r["screen"] for r in summary}, {"descriptive"})
        self.assertEqual(len(json.loads((out/"exclusions.json").read_text())["invalid_groups"]), 3)
        report = (out/"report.md").read_text()
        self.assertIn("|parallel|2|0|2|", report)
        self.assertIn("|handoff|2|1|1|", report)
        self.assertIn("採否を判定しない", report)

    def test_terminal_and_segment_counters(self):
        d = data()
        spi = dict(read_slots=4, write_slots=2, head_accesses=3, head_conflicts=1,
                   free_accesses=2, free_conflicts=0)
        backend = dict(cas_attempts=3, validations=2, scanned_entries=6)
        d["extra"]["diagnostics"] = [
            dict(spi=spi, backend=backend),
            dict(spi=spi | dict(head_conflicts=0, free_conflicts=1), backend=backend)]
        d["extra"].update(attempts=11, conflicts=2)
        row = stats.observations(group(mode="diagnostic"), d)
        self.assertEqual((row["attempts_total"], row["conflicts"], row["attempts_per_request"]),
                         (11, 2, F(11, 10)))
        self.assertEqual((row["head_conflicts"], row["free_conflicts"], row["cas_attempts"]),
                         (1, 1, 6))
        self.assertEqual((row["terminal_retry_limit"], row["terminal_would_block"]), (1, 1))
        self.assertNotIn("commits_s", row)
        d["extra"]["diagnostics"].pop()
        with self.assertRaises(ValueError):
            stats.observations(group(mode="diagnostic"), d)

    def test_per_operation_denominators_and_paired_attempt_delta(self):
        g = group()
        rows = records(g)
        for row in rows:
            d = row["data"]
            d["extra"]["operations"] = {
                "push": {"success": {"count": 3}, "would_block": {"count": 1}},
                "pop": {"success": {"count": 5}, "retry_limit": {"count": 1}},
            }
            if row["spec"]["attempts"] == 8:
                d["successes"] += 1
                d["terminals"].update(success=9, retry_limit=0)
                d["extra"]["operations"]["pop"] = {"success": {"count": 6}}
        values = stats.group_metrics(g, rows, True)
        self.assertEqual(values[1, "A", "op_push_success_pct"], 75)
        self.assertEqual(values[1, "B", "op_pop_commits_s"], 50_000_000)
        self.assertEqual(values[1, "A", "terminal_would_block_pct"], 10)
        self.assertEqual(values["8-1", "B", "success_pct_delta"], 10)
        self.assertNotIn(("8-1", "B", "p99_ns_delta"), values)

    def test_ordering_workers_and_per_operation_native_counters(self):
        d = data()
        counts = dict.fromkeys(stats.COUNTS, 0) | dict(read_slots=10, conflicts=[0, 1, 0, 0, 0])
        native = dict(cas_attempts=2, validations=3, scanned_entries=10)
        w = dict(attempts=6, conflicts=1, diagnostics=[counts, {"enqueue": native, "dequeue": native}])
        d["extra"] = dict(layout={"store": {"bytes": 32}, "scratch": {"bytes": 8}}, workers=[w, w])
        g = group(workload="ring", mode="diagnostic")
        row = stats.observations(g, d)
        self.assertEqual((row["attempts_total"], row["conflicts_read"], row["read_slots"]), (12, 2, 20))
        self.assertEqual((row["cas_attempts"], row["validations"], row["scanned_entries"]), (8, 12, 40))
        native["cas_attempts"] = None
        self.assertIsNone(stats.observations(g, d)["cas_attempts"])

    def test_operation_latency_and_growth_stages(self):
        d = data()
        d["latency_ns"] = [10] * 8
        d["extra"]["operations"] = {"push": {"success": dict(count=3, p50_ns=4, p95_ns=5,
                                                              p99_ns=5.5, max_ns=6)}}
        row = stats.observations(group(mode="latency"), d)
        self.assertEqual((row["op_push_success_count"], row["op_push_success_p99_ns"]), (3, 5.5))
        self.assertNotIn("op_pop_would_block_p99_ns", row)
        d["extra"]["stages_ns"] = dict(prepare=[1, 3], cancel=[10, 20])
        row = stats.observations(group(mode="latency", workload="cancel"), d)
        self.assertEqual((row["prepare_count"], row["cancel_p99_ns"]), (2, F(199, 10)))
        self.assertNotIn("publish_p99_ns", row)

    def test_full_screen_and_missing_seed(self):
        def source():
            for seed in range(1, 13):
                g = group(sync="handoff", labels="ABCD", seed=seed)
                yield seed, g, records(g), None
        _, summary = self.summary(source(), "full")
        rates = [r for r in summary if r["side"] == "C/A" and r["metric"] == "commits_s_ratio"]
        self.assertEqual([(r["n"], r["screen"]) for r in rates], [("12", "fail")]*2)
        groups = [g for _, g, _, _ in source()]
        _, partial = self.summary([(i, g, records(g), None) for i, g in enumerate(groups[:-1])],
                                  "full", groups)
        rate = next(r for r in partial if r["side"] == "C/A" and r["metric"] == "commits_s_ratio")
        self.assertEqual((rate["n"], rate["missing"], rate["screen"]), ("11", "1", "hold"))
        for workload in ("mixed", "sum", "read8", "list8"):
            self.assertEqual(stats.screen("C/A", "commits_s_ratio", "throughput",
                                          F(97, 100), 1, workload), "pass")
        self.assertEqual(stats.screen("D/B", "p99_ns_ratio", "latency", 1, F(105, 100)), "pass")
        self.assertEqual(stats.screen("D/B", "shared_bytes_ratio", "throughput", 1, F(110, 100)), "pass")
        self.assertEqual(stats.screen("D/B", "success_pct_delta", "throughput", -1, 0), "pass")
        self.assertEqual(stats.screen("C/A", "commits_s_ratio", "throughput", None, None), "hold")


if __name__ == "__main__":
    unittest.main()
