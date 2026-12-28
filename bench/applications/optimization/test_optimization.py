"""Synthetic fixtures for the optimization schedule, archival checks and decisions."""
from copy import deepcopy
import math
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from ..local import matrix
from ..local.test_local import trial
from ..records import decode, encode
from . import control, paired, stats


def block():
    _, chosen = next((n, p) for n, p in paired.schedule("reread", 12) if p["stage"] == "full")
    rows = []
    for i, job in enumerate(chosen["jobs"]):
        row = trial(dict(chosen, metadata=dict(ss_variant=job["variant"])), i)
        rows.append(row)
    seq = trial(dict(chosen, metadata=dict(ss_variant="baseline")), 0)["data"]
    seq.update(paired.reference_spec(chosen))
    reference = dict(code=0, error="", stdout=encode(seq))
    return chosen, [reference] + rows


class Schedule(unittest.TestCase):
    def test_frozen_conditions_and_extension(self):
        full = dict(paired.schedule("index", 24))
        prefix = dict(paired.schedule("index", 12))
        self.assertEqual(len(full), 24*(1+22+22))
        self.assertEqual({name: full[name] for name in prefix}, prefix)
        for stage, expected in [("full", 510), ("diagnostic", 266), ("short", 24)]:
            def positions(rep):
                result = {}
                for plan in full.values():
                    if plan["stage"] != stage or plan["rep"] != rep:
                        continue
                    jobs = plan["jobs"]
                    for first, second in zip(jobs[::2], jobs[1::2], strict=True):
                        self.assertEqual(first["spec"], second["spec"])
                        self.assertEqual({first["variant"], second["variant"]}, {"baseline", "index"})
                        key = encode({k: v for k, v in first["spec"].items() if not k.endswith("seed")})
                        self.assertNotIn(key, result)
                        result[key] = first["side"]
                return result
            left, right = positions(0), positions(1)
            self.assertEqual(len(left), expected)
            self.assertEqual(left.keys(), right.keys())
            self.assertTrue(all(left[key] != right[key] for key in left))

    def test_prepare_preserves_original_matrix(self):
        for stage in paired.PREPARE:
            for case in matrix.CASES:
                selected = [j["spec"] for _, p in paired.schedule("prepare", 12)
                            if p["stage"] == stage and p["case"] == case
                            for j in p["jobs"] if j["variant"] == "baseline"]
                self.assertEqual(selected, [j["spec"] for j in matrix.jobs(case, stage)])

    def test_control_balance_and_repetition_integrity(self):
        for position in range(6):
            self.assertEqual(set(v for _, v in list(control.schedule())[position::6]), set(control.CONFIGS))
        self.assertEqual(len(set(control.dimensions())), 135)
        with self.assertRaisesRegex(ValueError, "different repetition counts"):
            control.validate([dict(engine="ss-stm-64", capacity=1024, writes=0, pattern="linear",
                             words=8, passes=1, reread=False, index="none", groups=8, validations=8,
                             validation_entries=28, scanned_entries=28, fast_rereads=0, slot_entries=0,
                             group_entries=0, sum=36, reps=1, empty_reps=100_000)], "baseline")


class Archive(unittest.TestCase):
    def test_duplicate_drop_swap_wrong_binary_wrong_trace_and_overlap(self):
        plan, valid = block()
        self.assertEqual(len(valid), 51)

        def load(rows):
            records = iter(rows)
            return paired.walk(None, plan, lambda _: next(records), 0, False)
        self.assertEqual(len(load(valid)[0]), 50)
        for fault in ("duplicate", "missing", "swap", "binary", "trace", "overlap", "reference"):
            rows = deepcopy(valid)
            if fault == "duplicate":
                rows[2] = rows[1]
            elif fault == "missing":
                rows.pop(1)
            elif fault == "swap":
                rows[1], rows[2] = rows[2], rows[1]
            elif fault == "binary":
                rows[2]["data"]["ss_variant"] = "index"
            elif fault == "trace":
                rows[3]["data"]["trace_hash"] = "0"*64
            elif fault == "reference":
                ref = decode(rows[0]["stdout"])
                ref["state_hash"] = "0"*64
                rows[0]["stdout"] = encode(ref)
            else:
                rows[3]["metrics"] = rows[2]["metrics"]
            with self.subTest(change=fault), self.assertRaises(ValueError):
                load(rows)

    def test_partial_and_unsealed_blocks_cannot_be_published(self):
        plan, valid = block()
        env = dict(ok=True, errors=[], clocksource="hpet")
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)/"trial.jsonl"
            header = dict(plan=plan["checksum"], manifest="tag", before=env, start=5)
            path.write_text("".join(encode(r)+"\n" for r in [header, *valid]))
            read = lambda **opts: paired.replay_block(None, path, plan, "tag", env, **opts)
            self.assertIsNone(read(partial=True))
            with self.assertRaises(ValueError):
                read()
            with path.open("a") as out:
                out.write(encode(dict(after=env, end=10**8, retries=0, checksum="wrong"))+"\n")
            with self.assertRaisesRegex(ValueError, "closing evidence"):
                read()

    def test_fatal_marker_on_verification_failure(self):
        plan, valid = block()
        env = dict(ok=True, errors=[], clocksource="hpet")
        with tempfile.TemporaryDirectory() as tmp, patch.object(paired, "environment", return_value=env), \
                patch.object(paired, "reference", return_value=valid[0]), \
                patch.object(paired, "run_row", return_value=valid[2]):
            directory = Path(tmp)/"local/reread"
            directory.mkdir(parents=True)
            path = directory/"group.jsonl"
            with self.assertRaises(ValueError):
                paired.collect_block(Path(tmp), path, plan, "tag", env, 1)
            self.assertFalse(path.exists())
            with self.assertRaisesRegex(ValueError, "correctness failure"):
                paired.manifest(Path(tmp), "reread")

    def test_clock_failure_retries_both_sides_only(self):
        plan = dict(stage="short", jobs=[{}, {}, {}, {}], comparison="aa")
        seen = []
        def check_row(_plan, i, _row, _evidence, _ref):
            seen.append(i)
            return len(seen) != 2, 10*len(seen), 10*len(seen)+5
        with patch.object(paired, "checked", check_row):
            rows, retries, _ = paired.walk(None, plan, lambda i: (i, len(seen)), 0, False)
        self.assertEqual(seen, [0, 1, 0, 1, 2, 3])
        self.assertEqual(rows, [(0, 2), (1, 3), (2, 4), (3, 5)])
        self.assertEqual(retries, 1)
        _, plan = next(paired.schedule("aa", 12))
        failed = dict(data={}, code=1, job=plan["jobs"][0], id=plan["checksum"]+":0")
        self.assertFalse(paired.check_short(plan, 0, dict(failed, error="Error: short setup: uncheckable: wide")))
        with self.assertRaises(ValueError):
            paired.check_short(plan, 0, dict(failed, error="worker panic"))


class Decision(unittest.TestCase):
    def test_median_rank_coverage_and_missing_values(self):
        for n, k in [(12, 3), (24, 7)]:
            data = list(range(n, 0, -1))
            summary = stats.interval(data, n)
            self.assertEqual((summary["low"], summary["high"]), (k, n+1-k))
            self.assertEqual(summary["median"], (n+1)/2)
            self.assertEqual(summary["q1"], 1+(n-1)/4)
            self.assertGreaterEqual(1-2*sum(math.comb(n, j) for j in range(k))/2**n, .95)
            data[0] = None
            self.assertIsNone(stats.interval(data, n)["low"])
        self.assertIsNone(stats.ratio(1, 0))
        with self.assertRaises(ValueError):
            stats.interval([2]*11, 12)

    def test_precision_is_per_condition_and_boundaries_are_inclusive(self):
        row = dict(suite="stamp", app="labyrinth", input=1, workers=7, method="ss",
                   speed_low=.97, speed_high=1, p99_low=1, p99_high=1.05,
                   success_low=-.01, success_high=.01, limit_low=0, limit_high=.01)
        self.assertTrue(stats.precision(row))
        def state(aa=row, ab=row, present=True):
            return stats.decide(aa, ab, "reread", present)["decision"]
        self.assertEqual(state(), "reject")
        self.assertEqual(state(aa=dict(row, p99_high=1.051)), "hold")
        self.assertEqual(state(ab=dict(row, speed_high=1.05)), "hold")
        passing = dict(row, speed_low=1.05, speed_high=1.2)
        self.assertEqual(state(ab=passing), "pass")
        self.assertEqual(state(ab=passing, present=False), "hold")
        self.assertEqual(state(ab=dict(passing, limit_low=.012, limit_high=.02)), "reject")
        self.assertEqual(stats.decide(row, row, "index")["role"], "regression")
        self.assertEqual(stats.combine(["hold", "reject"]), "reject")
        self.assertEqual(stats.combine([]), "hold")


class Aggregation(unittest.TestCase):
    def test_stamp_modes_remain_separate_and_ordered(self):
        from bench.stamp import schedule, test_schedule
        from . import aggregate
        cases = schedule.paired_groups("index", 12)
        batches = []
        for group in cases:
            values = []
            for item in group:
                right = item["pair"]["side"] == "right"
                rate = (100 if right else 50) if item["mode"] == "none" else 1
                trial = test_schedule.row(engine=item["engine"], rate=rate,
                                          mode=item["mode"], p99=80 if right else 100)
                trial["case"] = item
                trial["details"].update(input_sha256="1"*64, units_per_round=8, reset_calls=3,
                                        backend=item["engine"], version_groups=0, grouped_words=0)
                trial["counts"]["success"] = 29 if right else 30
                if item["mode"] == "none":
                    trial["counts"].update(round_ns=200 if right else 300, reset_ns=30 if right else 60,
                                           calls=80 if right else 64)
                    trial["details"]["reroutes"] = 4 if right else 8
                values.append(trial)
            batches.append(values)
        text = schedule.paired_csv(cases, batches)
        rows, inputs = aggregate.stamp_series(text, "index", 12)
        self.assertEqual(len(rows), 48)
        self.assertEqual(len(inputs), 96)
        self.assertEqual(sum(stats.primary(r, "index") for r in rows), 1)
        for row in rows:
            self.assertEqual(row["speed_median"], 2)
            self.assertEqual(row["p99_median"], .8)
            self.assertAlmostEqual(row["success_median"], -.025)
            self.assertEqual(row["right_latency_calls"], 64)
            self.assertEqual(row["completed_speed_median"], 1.5)
            self.assertEqual(row["reset_ratio_low"], .5)
            self.assertEqual(row["left_calls_per_unit"], 1.6)
            self.assertEqual(row["right_calls_per_unit"], 2)
            self.assertEqual(row["calls_per_unit_ratio_median"], 1.25)
            self.assertEqual(row["right_reroutes_per_unit"], .1)
            self.assertEqual(row["reroutes_per_unit_ratio_high"], .5)
        with self.assertRaises(ValueError):
            aggregate.stamp_series(text, "aa", 12)
        with self.assertRaises(ValueError):
            aggregate.stamp_series(text+text.splitlines()[-1], "index", 12)

    def test_microbenchmarks_use_completed_requests_and_separate_latency(self):
        from collections import defaultdict
        from . import aggregate
        groups = defaultdict(lambda: defaultdict(dict))
        for rep in range(12):
            rows = []
            for latency in (False, True):
                for side in (("left", "right") if rep % 2 == 0 else ("right", "left")):
                    spec = dict(work="hot-inc", engine="ss", workers=7)
                    done = 80 if side == "right" else 50
                    data = dict(latency=latency, done=done, calls=100, elapsed_ns=100,
                                p99_ns=10 if side == "right" else 20,
                                records=[dict(attempts=100, conflicts=100-done)])
                    rows.append(dict(job=dict(side=side, spec=spec), data=data))
            aggregate.shorts(groups, rows, rep)
        [row] = aggregate.summarize(groups, {}, "index", 12)
        self.assertEqual(row["speed_median"], 1.6)
        self.assertEqual(row["p99_median"], .5)
        self.assertEqual(row["right_limits"], 20)
        self.assertEqual(row["left_latency_calls"], 100)

    def test_missing_diagnostic_path_holds_primary_condition(self):
        from . import aggregate
        row = dict(suite="stamp", app="labyrinth", input=1, workers=7, method="ss-grouped")
        evidence = {k: 1 for k in ("slot_filtered", "group_filtered", "slot_hints", "group_hints")}
        diag = {"right": {"ss-grouped": {"reserve": evidence}}}
        self.assertTrue(aggregate.usable(row, "index", diag))
        evidence["group_hints"] = 0
        self.assertFalse(aggregate.usable(row, "index", diag))

    def test_supplement_replaces_only_the_first_half_and_cannot_change_verdict(self):
        from . import aggregate, environment
        original = [dict(zip(stats.KEY, key), pairs=24, speed_low=1, speed_high=1,
                         p99_low=1, p99_high=1, success_low=0, success_high=0, limit_low=0, limit_high=0)
                    for key in stats.STAMP]
        before = deepcopy(original)
        changed = [dict(row, speed_low=.5) for row in original]
        calls = []

        def replay(data, candidate, pairs):
            calls.append((data, candidate, pairs))
            return deepcopy(original if data.startswith("first") else changed), {"work": 1}

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            stage = root/"stamp/quiet"
            stage.mkdir(parents=True)
            (stage/"manifest.gz").write_bytes(b"repeat")
            result = "repeat\n", {}, {"run_id": "separate"}, None
            with patch.object(aggregate, "checked_stamp", return_value=result), \
                    patch.object(aggregate, "stamp_series", side_effect=replay), \
                    patch.object(environment, "inspect_stamp", return_value=([dict(comparison="aa")], [(0, 1)])):
                args = root, "first\nsecond\n", "first\n", {}, "initial", original
                rows, snapshots, intervals = aggregate.sensitivity(*args)
                self.assertEqual(calls, [("repeat\nsecond\n", "aa", 24), ("first\nsecond\n", "aa", 24)])
                self.assertTrue(all(r["original_accurate"] and not r["accurate"] for r in rows))
                self.assertEqual((snapshots, intervals), ([{"comparison": "quiet"}], [(0, 1)]))
                self.assertEqual(original, before)
                with self.assertRaises(ValueError):
                    aggregate.sensitivity(*args[:-2], "separate", original)
                (stage/"completion-24.gz").touch()
                with self.assertRaises(ValueError):
                    aggregate.sensitivity(*args)

    def test_stop_on_precision_and_integer_fraction_bound(self):
        row = dict(comparison="aa", pairs=12, suite="stamp", speed_low=.97, speed_high=1.0,
                   p99_low=.95, p99_high=1.05, success_low=-.01, success_high=0,
                   limit_low=0, limit_high=.01)
        initial = [dict(row, **dict(zip(stats.KEY, key))) for key in sorted(stats.CONDITIONS)]
        self.assertEqual(len(initial), 60)
        self.assertEqual(stats.required_pairs(initial), 12)
        self.assertEqual(stats.required_pairs(initial[:-1]+[dict(initial[-1], success_low=-.0101)]), 24)
        for invalid in (initial[:-1], initial[:-1]+initial[:1], initial+[dict(row, suite="local")]):
            with self.assertRaises(ValueError):
                stats.required_pairs(invalid)
        self.assertEqual(stats.fraction_delta(dict(n=98, d=100), dict(n=99, d=100), "n", "d"), -.01)
        self.assertIsNone(stats.fraction_delta(dict(n=0, d=0), dict(n=99, d=100), "n", "d"))

    def test_resource_target_and_missing_conditions(self):
        from . import aggregate, resources
        all_rows, footprints, programs = [], [], []
        for candidate in aggregate.CANDIDATES:
            for key in stats.CONDITIONS:
                row = dict(zip(stats.KEY, key))
                primary = stats.primary(row, candidate)
                all_rows.append(dict(row, comparison=candidate, decision="pass",
                                     role="primary" if primary else "regression"))
            footprints += [dict(variant=candidate, scratch_bytes_ratio=1.1,
                                touched_bytes_ratio=1.0, store_bytes_ratio=1.0)]*8
            programs += [dict(variant=candidate, program=name, text_bytes_ratio=1.101 if candidate == "index" else 1.1)
                         for name in resources.CODE]
        a, b = aggregate.final_verdict(all_rows, footprints, programs)
        self.assertEqual((a["decision"], b["decision"]), ("pass", "hold"))
        self.assertEqual((a["passed"], b["passed"]), (60, 60))
        with self.assertRaises(ValueError):
            list(aggregate.final_verdict(all_rows[:-1], footprints, programs))
