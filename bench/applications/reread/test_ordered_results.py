"""Synthetic replay only. No benchmark or build is launched."""
from datetime import UTC, datetime, timedelta
from itertools import count
import unittest
from unittest.mock import patch

from ..records import decode, encode, seal, unseal
from . import ordered_results as results, quick, test_quick


class OrderedResults(unittest.TestCase):
    def release(self):
        fixture = test_quick.Screening()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        (fixture.root/"probes").mkdir()
        (fixture.root/"probes/orders.csv").write_text("synthetic\n")
        return fixture

    def test_preflight_only_records_both_successes_on_fresh_inputs(self):
        root = self.release().root
        receipt = root/"preflight.json"
        smoke = self.enterContext(patch.object(results.paired, "smoke"))
        with self.assertRaisesRegex(ValueError, "pin preflight"):
            results.preflight(root)
        smoke.assert_not_called()
        self.enterContext(patch.object(results.os, "sched_getaffinity", return_value=set(results.CPUS)))
        smoke.side_effect = [None, ValueError("second failed")]
        with self.assertRaisesRegex(ValueError, "second failed"):
            results.preflight(root)
        self.assertFalse(receipt.exists())
        self.assertFalse(results.runner.PASS_FDS)
        smoke.side_effect = None
        results.preflight(root)
        saved = unseal(decode(receipt.read_bytes()))
        self.assertEqual(saved["checks_per_side"], 100)
        for call, side, name in zip(smoke.call_args_list[-2:], results.SIDES, ("baseline", "ordered")):
            self.assertEqual(call.args, (root/"bin"/name/"stm-bench", saved["binding"]["builds"][side]))
        with self.assertRaisesRegex(ValueError, "fresh"):
            results.preflight(root)
        (root/"probes/orders.csv").write_text("changed\n")
        with self.assertRaisesRegex(ValueError, "changed preflight"):
            results.export(root, root/"out")

    def test_paired_efficiency_and_incomplete_rounds(self):
        samples = []
        for i, (left, right) in enumerate(zip([1, 1, 1, 2, 4, 4], [2, 2, 3, 3, 4, 4])):
            for n, rate in [(1, left), (3, right)]:
                samples.append(dict(phase="initial", comparison="ordered", stage="scaling",
                                    suite="stamp", app="labyrinth", input=1, method="ss", workers=n,
                                    pair=i+1, first=results.SIDES[i % 2], speed=1, p99=1, success=0, limit=0,
                                    left_rate=rate, right_rate=n, left_complete_rate=rate if i else None,
                                    right_complete_rate=None))
        # Median of [2, 2, 3, 1.5, 1, 1] differs from the ratio of medians (3/1.5).
        results.scale_pairs(samples)
        _, row = results.summarize(samples, detailed=True)
        self.assertEqual(row["left_speedup"], 1.75)
        self.assertAlmostEqual(row["efficiency_delta_pp"], 100*(1-1.75/3))
        self.assertEqual(row["left_complete_speedup_n"], 5)
        self.assertIsNone(row["complete_efficiency_delta_pp"])
        self.assertEqual(row["complete_efficiency_delta_pp_n"], 0)
        with self.assertRaisesRegex(ValueError, "missing one-worker"):
            results.scale_pairs(samples[1:])
        samples[0]["first"] = "right"
        with self.assertRaisesRegex(ValueError, "reordered"):
            list(results.summarize(samples))

    def test_selection_uses_both_comparisons_and_excludes_diagnostic_workers(self):
        def row(comparison, key, speed=1, p99=1, success=0, limit=0):
            values = dict(zip(results.stats.KEY, key))
            values.update(stage="scaling" if key in quick.conditions("scaling") else "guard",
                          comparison=comparison, speed=speed, p99=p99, success=success, limit=limit)
            return dict(values, outside=results.outside(values))

        short = ("short", "read8", None, "ss-grouped", 1)
        stamp = ("stamp", "kmeans", 0, "ss", 3)
        cases = [row("aa", short, p99=1.06), row("ordered", stamp, success=-.011),
                 row("ordered", results.PRIMARY, speed=1.049),
                 row("aa", (*results.PRIMARY[:-1], 3), speed=.9)]
        self.assertEqual(results.selections(cases), {"guard": sorted(map(results.selector, [short, stamp])),
                                                      "scaling": [results.selector(results.PRIMARY)]})
        self.assertFalse(row("ordered", results.PRIMARY, 1.05, 1.05, -.01, .01)["outside"])
        self.assertFalse(row("aa", results.PRIMARY, .97)["outside"])
        self.assertFalse(row("ordered", short, limit=.5)["outside"])

    def test_stamp_success_speed_uses_pairs_and_omits_zero_denominators(self):
        records = []
        for i, (left, right) in enumerate(zip([0, 1, 1, 2, 4, 4], [2, 2, 3, 3, 4, 4])):
            record = dict(phase="initial", comparison="ordered", stage="guard", suite="stamp",
                          app="labyrinth", input=0, method="ss", workers=3, pair=i+1,
                          first=results.SIDES[i % 2], speed=2, p99=.5, success=(right/2-left)/8, limit=0)
            plain, timed = {}, {}
            for side, rate, success in (("left", 8, left), ("right", 16, right)):
                plain[side] = dict(rate=rate, success_rate=success, counts=dict(units=rate, success=success),
                                   latency=dict(all=dict(n=0)))
                timed[side] = dict(counts=dict(calls=3), latency=dict(all=dict(n=3, p99=800//rate)))
            index = results.stats.identity(record), i+1
            order = results.SIDES if i % 2 == 0 else results.SIDES[::-1]
            modes = {(*index, "none"): {s: plain[s] for s in order},
                     (*index, "all"): {s: timed[s] for s in reversed(order)}}
            stamp, detail = results.stamp_pair(record, modes)
            self.assertIsNone(detail)
            records.append(stamp)
        [row] = results.summarize(records, detailed=True)
        # Five defined ratios [2, 3, 1.5, 1, 1] have median 1.5, while 3/1.5 is 2.
        self.assertEqual((row["success_speed_n"], row["success_speed"]), (5, 1.5))
        self.assertEqual((row["success_fraction_ratio_n"], row["success_fraction_ratio"]), (5, .75))
        self.assertEqual((row["left_call_p99_ns"], row["right_call_p99_ns"]), (100, 50))

    def test_full_initial_and_independent_recheck(self):
        fixture = self.release()
        root = fixture.root
        with patch.object(results.os, "sched_getaffinity", return_value=set(results.CPUS)), \
                patch.object(results.paired, "smoke"):
            results.preflight(root)
        start = datetime.now(UTC)
        times = count()
        fixture.snapshot.side_effect = lambda: dict(fixture.env, utc=(start+timedelta(seconds=next(times))).isoformat())
        env = fixture.snapshot()
        micro = root/"micro"
        micro.mkdir()
        binding = results.trial.binding(root, "ordered")
        (micro/"complete.json").write_text(encode(seal(dict(binding=binding, pairs=6))))
        (micro/"environment.json").write_text(encode(seal(dict(before=env, after=env))))
        (micro/"loops.csv").write_text("variant,pairs\nordered,6\n")
        verify = self.enterContext(patch.object(results.trial, "verify"))
        self.enterContext(patch.object(results, "print"))

        def invoke(*args, **kwargs):
            rows = fixture.invoke(*args, **kwargs)
            if args[0] == "probe":
                [r] = rows
                r["rate"] = 100
                r["success_rate"] = 100*r["counts"]["success"]/64
                r["counts"].update(attempts=130, conflicts=2, rounds=1, round_ns=100)
                r["latency"]["all"].update(mean=30, p50=20, p95=50)
            return rows

        self.enterContext(patch.object(quick.r, "invoke", side_effect=invoke))
        for stage in results.STAGES:
            for comparison in ("aa", "ordered"):
                quick.run(root, root/"quick"/f"{stage}-{comparison}", stage=stage,
                          comparison=comparison, pairs=6, long=False, only=None)
        results.export(root, root/"initial", initial=True)
        verify.assert_called_once_with(root, micro)
        self.assertEqual(len(results.rows(root/"initial/pairs.csv")), 180)
        for comparison in ("aa", "ordered"):
            quick.run(root, root/"quick"/("check-scaling-"+comparison), stage="scaling",
                      comparison=comparison, pairs=12, long=False, only=[results.selector(results.PRIMARY)])
        results.export(root, root/"final")
        rows = results.rows(root/"final/scaling.csv")
        self.assertEqual(len(rows), 10)
        self.assertEqual([r["left_speedup"] for r in rows if r["phase"] == "check"], ["", ""])
        self.assertEqual(len(results.rows(root/"final/pairs.csv")), 204)
        stamps = results.rows(root/"final/stamp.csv")
        medians = [r for r in results.rows(root/"final/medians.csv") if r["suite"] == "stamp"]
        self.assertEqual(len(stamps), 22)
        self.assertEqual([{k: r[k] for k in medians[0]} for r in stamps], medians)
        for r in stamps:
            self.assertEqual(float(r["left_success_fraction"]), .75)
            self.assertEqual(float(r["left_success_rate"]), 75)
            self.assertEqual(r["success_speed_n"], r["pairs"])
        with self.assertRaisesRegex(ValueError, "subset"):
            results.block(root, root/"quick/check-scaling-aa", "check", "scaling", "aa",
                          ["stamp:labyrinth:1:ss:1"], {})
        with self.assertRaisesRegex(ValueError, "overlapping"):
            results.block(root, root/"quick/check-scaling-aa", "check", "scaling", "aa",
                          [results.selector(results.PRIMARY)], {}, previous_raw=fixture.tick())
