"""Offline checks for the matched-ro timing and PMU follow-up."""
from collections import Counter, defaultdict
import csv
import gzip
from itertools import pairwise, permutations
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from ..first_read.test_observe import BUILD, WIDE, short_record
from ..first_read.test_pmu import CSV
from ..first_read.test_short_mutex import sample as seven
from . import cost as c


def sample(label, start=0):
    arm, work, b = label["arm"], label["work"], label["block"]
    special = arm == "matched-ro"
    counted = label["mode"] == "pmu"
    elapsed = 997 if counted else b if special else b*b
    raw = short_record()
    row = raw["data"]
    row.update(work=work, trial=arm, effective_trial=arm, elapsed_ns=elapsed,
               reuse="matched" if arm.startswith("matched") else "off")
    if work == "private-inc":
        row["final_values"] = [c.observe.CALLS] + [0]*1023
    worker, = row["records"]
    worker.update(start=start, end=start+elapsed, trace=dict(cpu=2, batch=[start, start+elapsed]))
    raw.update(start=start, end=start+elapsed, sources=["hpet"]*2)
    if label["workers"] == 7:
        raw = seven(work, arm, start, elapsed)
    if counted:
        cycles = (20 if special else 25)*c.observe.CALLS*label["workers"]
        raw.update(error=c.pmu.BARRIERS if label["workers"] == 1 else "", perf=CSV.replace("4618461", str(cycles)))
    return raw


class Cost(unittest.TestCase):
    def test_balance(self):
        groups = defaultdict(list)
        for plan in c.plans():
            groups[plan["layout"], plan["work"], plan["workers"]].append(plan)
        self.assertEqual(len(groups), 9)
        for plans in groups.values():
            self.assertEqual(Counter(p["passes"][0] for p in plans), {"timing": 6, "pmu": 6})
            orders = [p["order"] for p in plans]
            for column in zip(*orders, strict=True):
                self.assertEqual(Counter(column), dict.fromkeys(c.ARMS, 3))
            adjacent = Counter(pair for order in orders for pair in pairwise(order))
            self.assertEqual(adjacent, dict.fromkeys(permutations(c.ARMS, 2), 3))

    def test_check_rejects_mixed_passes_and_bad_trials(self):
        label = dict(mode="pmu", arm="ordered", work="read8", workers=1, block=1)
        spec = dict(work="read8", suite="short", mode="none", workers=1, engine="ss")
        raw = sample(label)
        with self.assertRaisesRegex(ValueError, "pass"):
            c.check(c.observe, None, spec, "ordered", BUILD, raw)
        with self.assertRaisesRegex(ValueError, "trial"):
            c.check(c.pmu, None, spec, "matched", BUILD, raw)
        for field, value in (("perf", CSV.replace("100.00", "99.99")), ("error", ""), ("sources", ["tsc"]*2)):
            with self.subTest(field=field), self.assertRaises(ValueError):
                c.check(c.pmu, None, spec, "ordered", BUILD, dict(raw, **{field: value}))
        with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 0, b"ok\n", b"")) as run:
            result = c.check(c.pmu, Path("layout17"), spec, "ordered", BUILD, raw)
            self.assertEqual(result["cycles"], 25)
            self.assertEqual(run.call_args.args[0], [Path("layout17")/c.BINARY, "verify"])
            raw.update(code=1, error=c.pmu.BARRIERS + f"Error: {WIDE}\n")
            with self.assertRaisesRegex(ValueError, "did not replay"):
                c.check(c.pmu, Path("layout17"), spec, "ordered", BUILD, raw)
            run.return_value = subprocess.CompletedProcess([], 1, b"", f"Error: {WIDE}\n".encode())
            with self.assertRaises(c.observe.ClockError):
                c.check(c.pmu, Path("layout17"), spec, "ordered", BUILD, raw)
        raw["data"]["final_values"][0] = 1
        with self.assertRaisesRegex(ValueError, "final state"):
            c.check(c.pmu, None, spec, "ordered", BUILD, raw)

    def test_process_counts_exclude_perf_messages_from_clock_diagnostics(self):
        spec = dict(work="private-inc", suite="short", mode="none", workers=7, engine="ss")
        root = Path("layout43")
        error = f"Error: {WIDE}\n"

        def launch(cmd, **kwargs):
            self.assertEqual(cmd[-7:], ["--", root/c.BINARY, "short", "private-inc", "7", "ss", "none"])
            self.assertIn("{cycles:u,instructions:u,branches:u,branch-misses:u,cache-misses:u}:D", cmd)
            self.assertEqual(kwargs["env"]["EFFECT_STM_TRIAL"], "ordered")
            self.assertNotIn("FIRST_PERF_DIR", kwargs["env"])
            Path(cmd[cmd.index("-o")+1]).write_text(CSV)
            data = seven("private-inc", "ordered", 10, 50)["data"]
            return subprocess.CompletedProcess(cmd, 1, c.runner.packed(data), error.encode())

        with (patch.object(subprocess, "run", side_effect=launch),
              patch.object(c.time, "clock_gettime_ns", side_effect=[1, 100])):
            raw = c.process_pmu(root, spec, "ordered")
            raw["sources"] = ["hpet"]*2
            self.assertEqual(raw["error"], error)
            with self.assertRaises(c.observe.ClockError):
                c.check(c.pmu, None, spec, "ordered", BUILD, raw)
            raw["data"]["records"][-1]["attempts"] += 1
            with self.assertRaisesRegex(ValueError, "worker counts"):
                c.check(c.pmu, None, spec, "ordered", BUILD, raw)

    def test_whole_block_retry_paired_costs_and_portable_replay(self):
        build, samples = c.original(), []

        def exchange(label, location, driver, spec):
            raw = sample(label, len(samples)*1000)
            if len(samples) == 5:
                raw.update(code=1, error=c.pmu.BARRIERS + f"Error: {WIDE}\n")
            samples.append(dict(id=label, sha256="a"*64, raw=raw))
            return raw

        summary, intervals = c.walk(build, exchange)
        self.assertEqual(len(intervals), 870)
        for i in range(6):
            self.assertEqual(samples[i+6]["id"], dict(samples[i]["id"], retry=1))
        rows = list(csv.DictReader(summary.decode().splitlines()))
        self.assertEqual(len(rows), 216)
        for row in rows:
            scope = "wall" if row["metric"] == "rate" else "process" if row["workers"] == "7" else "worker-loop"
            self.assertEqual(row["scope"], scope)
            if row["right"] == "matched-ro":
                if row["metric"] == "rate":
                    self.assertEqual(float(row["ratio"]), 6.5)
                    self.assertEqual(float(row["ratio_low"]), 3)
                    self.assertEqual(row["wins"], "11")
                if row["metric"] == "cycles":
                    self.assertEqual(float(row["ratio"]), 0.8)
                    self.assertEqual(float(row["delta"]), -5)
                    self.assertEqual(row["wins"], "12")
            if row["metric"] == "cache-misses":
                self.assertEqual(row["ratio"], "")
                self.assertEqual(row["wins"], "0")
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        env = dict(comparison="matched-ro-cost", suite="short", processes=len(samples), pairs=12,
                   clocksource="hpet", worker_cpus=c.environment.hx90.WORKERS, boot="a"*64)
        data = dict(build=build, samples=samples, schedule=c.digest(list(c.plans())), perf="perf version test",
                    before="a"*64, after="b"*64, controller="c"*64, environment=env)
        path = directory/"samples.json.gz"
        (directory/"comparisons.csv").write_bytes(summary)

        def verify():
            path.write_bytes(gzip.compress(c.runner.packed(c.seal(data)), compresslevel=1))
            c.verify(directory)

        verify()
        for field, value in (("layout", "layout17"), ("binary", "b"*64), ("retry", 1)):
            with patch.dict(samples[0]["id"], {field: value}), self.assertRaisesRegex(ValueError, "wrong sample"):
                verify()
        (directory/"comparisons.csv").write_bytes(summary[:-1])
        with self.assertRaisesRegex(ValueError, "summary"):
            verify()
