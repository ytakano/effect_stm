"""Offline fixtures for the STAMP transaction-mutex comparison."""

from collections import Counter
from copy import deepcopy
import csv
import gzip
from itertools import pairwise, permutations
import os
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import call, patch

from ..optimization.test_environment import PROBES, SETTINGS, snapshot
from . import stamp_mutex as m
from .test_observe import BUILD, ROOT, WIDE, stamp_record


def clock_error(case):
    return ('Error: Case {{ app: "{app}", variant: {variant}, workers: {workers}, '
            'engine: "{engine}", mode: "{mode}", series: "{series}", seed: {seed}, pair: None }}'
            '\n\nCaused by:\n    '.format(**case) + WIDE + "\n")


def verifier(command, groups=None, **kwargs):
    if command == "preflight":
        return PROBES
    if groups[0]["rows"][-1].get("fault"):
        raise m.runner.MeasurementError("verify exited 1 Error: " + WIDE + "\n", [])


def sample(case, arm, start):
    details = dict(input_sha256="b"*64, units_per_round=m.observe.UNITS[case["app"]][case["variant"]])
    if arm != "mutex":
        details = dict(stamp_record()["data"][0]["details"], **details)
        details.update(trial=arm, effective_trial=arm, reuse="off" if arm == "ordered" else "matched",
                       reset_calls=m.paired.RESETS["ss"][case["app"]])
    workers, traces = [], []
    for i in range(case["workers"]):
        c = dict.fromkeys(m.COUNTERS, 0)
        units = (details["units_per_round"] + i) // case["workers"]
        c.update(units=units, success=units-int(case["app"] == "labyrinth"),
                 calls=120, attempts=0 if arm == "mutex" else 120)
        if i == 0:
            c.update(rounds=1, round_ns=80_000_000, reset_ns=10_000_000)
        workers.append(dict(counts=c, elapsed_ns=100_000_000, finish_ns=m.PROBE_NS,
                            diagnostic=None, drained_calls=0))
        traces.append(dict(cpu=2*(i+1), batch=[start, start+m.PROBE_NS]))
    totals = {k: sum(w["counts"][k] for w in workers) for k in m.COUNTERS}
    timed = case["mode"] == "all"
    empty = dict(n=0, p50=None, p95=None, p99=None, max=None, mean=None)
    stats = dict(n=totals["calls"], p50=31, p95=63, p99=71, max=101, mean=38.) if timed else empty
    latency = dict(all=stats.copy(), committed=stats.copy(), reply=empty.copy())
    return dict(case=case.copy(), counts=totals, workers=workers, traces=traces, details=details,
                sources=["hpet", "hpet"], rate=totals["units"]*10, success_rate=totals["success"]*10,
                latency=latency)


def fixture(jobs, arm, start=0):
    rows = [sample(c, arm, start + m.PROBE_NS*i) for i, c in enumerate(jobs)]
    return dict(start=start, end=start+m.PROBE_NS*len(jobs), code=0, error="", data=rows)


class Comparison(unittest.TestCase):
    def test_schedule_balances_positions_and_adjacent_pairs(self):
        self.assertEqual(len(m.APPS), 32)
        self.assertEqual(set(m.APPS), {(app, v, n) for app in ("intruder", "kmeans", "labyrinth", "vacation")
                                      for v in (0, 1) for n in (1, 3, 5, 7)})
        for offset, mode in enumerate(("none", "all")):
            groups = list(m.plans(12))[offset::2]
            self.assertEqual(len(groups), 12)
            for i, group in enumerate(groups):
                self.assertEqual({(s["seed"], s["mode"]) for s in group["specs"]}, {(i+1, mode)})
                self.assertEqual([(s["app"], s["variant"], s["workers"]) for s in group["specs"]],
                                 list(m.APPS[i*32//12:] + m.APPS[:i*32//12]))
            for orders in zip(*(iter(g["order"] for g in groups),)*4):
                self.assertTrue(all(set(p) == set(m.ARMS) for p in zip(*orders)))
                self.assertEqual(Counter(p for order in orders for p in pairwise(order)),
                                 Counter(permutations(m.ARMS, 2)))

    def test_mutex_omits_trial_and_shares_executable(self):
        child = CompletedProcess([], 0, b"[]", b"")
        for arm in m.ARMS:
            jobs = m.cases(next(m.plans(4))["specs"], arm)
            with (self.subTest(arm=arm), patch.dict(os.environ, EFFECT_STM_TRIAL="stale"),
                  patch.object(m.subprocess, "run", return_value=child) as launch,
                  patch.object(m.runner, "PASS_FDS", (8,))):
                m.launch(ROOT, jobs, arm, PROBES)
                self.assertEqual(launch.call_args.args[0], [ROOT/"bin/ordered/stm-bench", "stamp", "probe"])
                kw = launch.call_args.kwargs
                self.assertEqual(kw["pass_fds"], (8,))
                self.assertEqual(m.decode(kw["input"]), dict(probes=PROBES, cases=jobs))
                self.assertEqual({c["engine"] for c in jobs}, {"mutex" if arm == "mutex" else "ss"})
                if arm == "mutex":
                    self.assertNotIn("EFFECT_STM_TRIAL", kw["env"])
                else:
                    self.assertEqual(kw["env"]["EFFECT_STM_TRIAL"], arm)

    def test_malformed_mutex_evidence_never_retried(self):
        jobs = m.cases(next(m.plans(4))["specs"][:1], "mutex")
        raw = dict(fixture(jobs, "mutex"), code=1, error=clock_error(jobs[0]))
        self.assertTrue(m.check_batch(raw, jobs, "mutex", BUILD, {}))
        for change in (lambda r: r["case"].update(engine="global"),
                       lambda r: r["details"].update(trial="ordered"),
                       lambda r: r["details"].update(backend="ss"),
                       lambda r: r["workers"][0]["counts"].update(attempts=1),
                       lambda r: r["workers"][0]["counts"].update(conflicts=1),
                       lambda r: r["workers"][0]["counts"].update(retried=1),
                       lambda r: r["traces"][0].update(cpu=14),
                       lambda r: r["sources"].pop(),
                       lambda r: r["counts"].update(round_ns=0),
                       lambda r: r.update(rate=1),
                       lambda r: r.update(success_rate=0),
                       lambda r: r["latency"]["all"].update(n=3)):
            changed = deepcopy(raw)
            change(changed["data"][0])
            with self.assertRaises(ValueError):
                m.check_batch(changed, jobs, "mutex", BUILD, {})
        for change in (dict(error="other error\n"+raw["error"]), dict(data=[]),
                       dict(error=clock_error(dict(jobs[0], seed=42))), dict(error="Error: "+WIDE)):
            with self.assertRaises(ValueError):
                m.check_batch(dict(raw, **change), jobs, "mutex", BUILD, {})

    def test_matching_inputs_and_trial_with_rejected_prefix(self):
        specs = next(m.plans(4))["specs"][:3]
        jobs = m.cases(specs, "ordered")
        raw = dict(fixture(jobs, "ordered"), code=1, error=clock_error(jobs[-1]))
        raw["data"][-1]["fault"] = True
        seen = {}
        with patch.object(m.runner, "invoke", side_effect=verifier) as replay:
            self.assertTrue(m.check_batch(raw, jobs, "ordered", BUILD, seen, ROOT, PROBES))
            self.assertEqual(replay.call_args_list, [
                call("verify", [dict(cases=jobs[s], rows=raw["data"][s], probes=PROBES)],
                     binary=ROOT/"bin/ordered/stm-bench") for s in (slice(None, -1), slice(-1, None))])
        for error in (None, m.runner.MeasurementError("verify exited 1 Error: invalid worker totals", [])):
            with patch.object(m.runner, "invoke", side_effect=[None, error]), self.assertRaises(ValueError):
                m.check_batch(raw, jobs, "ordered", BUILD, seen, ROOT, PROBES)
        with self.assertRaises(ValueError):
            m.check_batch(raw, jobs, "matched", BUILD, seen)
        jobs = m.cases([dict(s, mode="all") for s in specs], "mutex")
        raw = fixture(jobs, "mutex")
        raw["data"][1]["details"].update(input_sha256="c"*64)
        with self.assertRaisesRegex(ValueError, "different STAMP input"):
            m.check_batch(raw, jobs, "mutex", BUILD, seen)

    def test_completed_rounds_and_worker_denominators(self):
        jobs = m.cases(next(m.plans(4))["specs"], "ordered")
        row = fixture(jobs, "ordered")["data"][0]
        self.assertEqual(m.metrics(row), dict(rate=640, success_rate=570, success_fraction=57/64,
                                              limit_fraction=0, reset_fraction=.1, round_rate=800))
        row["counts"].update(rounds=0, round_ns=0)
        self.assertIsNone(m.metrics(row)["round_rate"])
        stats = m.paired_stats("round_rate", [(None, 3), (1, None), (1, 4)])
        self.assertEqual((stats["n"], stats["median"], stats["low"], stats["high"]), (1, 4, None, None))
        self.assertIsNone(m.paired_stats("success_rate", [(0, 5)])["median"])
        self.assertEqual(m.paired_stats("limit_fraction", [(None, .1)])["stm"], .1)

    def test_checkpoint_bounds_and_retry_accounting(self):
        jobs = m.cases(next(m.plans(4))["specs"], "ordered")

        def check(job, **changes):
            row = sample(job, "ordered", 0)
            row["workers"][0]["counts"].update(changes)
            row["counts"].update({k: sum(w["counts"][k] for w in row["workers"]) for k in changes})
            m.check_row(row, "ordered", BUILD, {})

        check(jobs[0], rounds=2)
        check(jobs[1], rounds=0, round_ns=0, reset_ns=0)
        check(jobs[0], limits=1, retried=2, attempts=128, conflicts=9)
        check(jobs[0], limits=1, retried=2, attempts=134, conflicts=15)
        for job, changes in (
                (jobs[0], dict(rounds=3)),
                (jobs[1], dict(rounds=2)),
                (jobs[0], dict(rounds=2, round_ns=1)),
                (jobs[0], dict(limits=1, retried=2, attempts=127, conflicts=8)),
                (jobs[0], dict(limits=1, retried=2, attempts=135, conflicts=16)),
                (jobs[1], dict(retried=1, attempts=121, conflicts=1)),
                (jobs[1], dict(success=1)),
                (jobs[2], dict(success=1))):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                check(job, **changes)

    def test_latency_coverage_order_and_histogram_edges(self):
        plan = list(m.plans(4))[1]
        case = m.cases(plan["specs"], "mutex")[0]
        for name, change in (("all", dict(p99=70)), ("all", dict(p95=72)),
                             ("committed", dict(n=2)), ("committed", dict(max=66)),
                             ("reply", dict(mean=0)), ("reply", dict(n=1))):
            row = sample(case, "mutex", 0)
            row["latency"][name].update(change)
            with self.subTest(name=name, change=change), self.assertRaises(ValueError):
                m.check_row(row, "mutex", BUILD, {})
        row = sample(case, "mutex", 0)
        row["latency"]["all"].update(p99=70, max=70)
        m.check_row(row, "mutex", BUILD, {})
        row["workers"][0]["diagnostic"] = {}
        with self.assertRaises(ValueError):
            m.check_row(row, "mutex", BUILD, {})

    def test_external_study_uses_shared_lock(self):
        lock = m.runner.MEASUREMENT_LOCK
        with (patch.dict(os.environ, {"STM_STUDY_ROOT": str(ROOT)}, clear=True),
              patch("sys.argv", ["stamp_mutex", "collect", "out", "--release", "normal"]),
              patch.object(m.runner, "MEASUREMENT_LOCK", lock),
              patch.object(m.runner, "measurement_lock") as guard,
              patch.object(os, "sched_getaffinity", return_value={0}),
              patch.object(m, "process") as process, patch("builtins.print")):
            m.main()
            guard.assert_called_once()
            process.assert_called_once()
            self.assertEqual(m.runner.MEASUREMENT_LOCK, ROOT.resolve()/lock)

    def test_same_block_ratios_win_direction_and_order_statistics(self):
        pairs = [(i, i*(13-i)) for i in range(1, 13)]
        stats = m.paired_stats("rate", pairs)
        self.assertEqual((stats["median"], stats["low"], stats["high"], stats["wins"]), (6.5, 3, 10, 11))
        self.assertNotEqual(stats["median"], stats["stm"]/stats["mutex"])
        self.assertEqual(m.paired_stats("p99", pairs)["wins"], 0)
        self.assertEqual(m.paired_stats("reset_fraction", [(.5, .25)])["median"], -.25)

    def test_collect_retry_replay_portable_and_tamper(self):
        with TemporaryDirectory() as tmp:
            directory = Path(tmp)/"out"
            launches = []

            def launch(root, jobs, arm, probes):
                raw = fixture(jobs, arm, len(launches)*m.PROBE_NS*len(jobs))
                launches.append(arm)
                if len(launches) == 2:
                    raw.update(code=1, error=clock_error(jobs[1]))
                    raw["data"] = raw["data"][:2]
                    raw["data"][-1]["fault"] = True
                return raw

            info = dict(build=dict(BUILD, binary_sha256="e"*64))
            with (patch.object(m, "checked", return_value=info),
                  patch.object(m, "snapshot", return_value=snapshot(0, SETTINGS)),
                  patch.object(m, "launch", side_effect=launch),
                  patch.object(m.release, "verify_binary"),
                  patch.object(m.runner, "invoke", side_effect=verifier),
                  patch("builtins.print")):
                csv_bytes = m.process(directory, ROOT/"normal", ROOT, 4)
                self.assertEqual(m.process(directory, ROOT/"normal", ROOT), csv_bytes)
            self.assertEqual(launches[:2], launches[2:4])
            self.assertEqual(len(launches), 34)
            self.assertEqual(m.process(directory, None, None), csv_bytes)
            self.assertEqual(len(list(csv.DictReader(csv_bytes.decode().splitlines()))), 32*3*7)
            path = directory/"portable.json.gz"
            self.assertEqual(m.verified_summary(path), csv_bytes)
            data = m.unseal(m.decode(gzip.decompress(path.read_bytes())))
            self.assertEqual(data["environment"]["boot"], m.digest(SETTINGS["boot"]))
            data["records"][0]["raw"]["data"][0]["rate"] *= 2
            path.write_bytes(gzip.compress(m.encode(m.seal(data)).encode()))
            with self.assertRaisesRegex(ValueError, "worker rate"):
                m.verified_summary(path)
            with self.assertRaisesRegex(ValueError, "changed or incomplete"):
                m.process(directory, None, None)
