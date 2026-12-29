"""Exercise the fixed schedule and counter replay without running the benchmark."""
from collections import Counter, defaultdict
import csv
import gzip
from itertools import pairwise, permutations
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from . import short_mutex as s
from .test_observe import BUILD, WIDE


def sample(work, arm, start, elapsed):
    mutex = arm == "mutex"
    trial = None if mutex else arm
    limited = 100_000 if not mutex and work == "hot-inc" else 0
    done = s.observe.CALLS - limited
    records = [dict(cpu=cpu, done=done, attempts=0 if mutex else done+8*limited, conflicts=8*limited,
                    start=start, end=start+elapsed, trace=dict(cpu=cpu, batch=[start, start+elapsed]))
               for cpu in s.observe.CPUS]
    values = list(range(1024)) if work == "read8" else [0]*1024
    if work == "hot-inc":
        values[0] = done*7
    if work == "private-inc":
        for i in range(7):
            values[i*16] = done
    data = dict(BUILD, trial=trial, effective_trial=trial, work=work, workers=7,
                engine="mutex" if mutex else "ss-stm-64", build_reuse="off",
                reuse="matched" if arm.startswith("matched") else "off",
                effective_reread=False, effective_ordered=not mutex, latency=False, p99_ns=None,
                calls=1_400_000, done=done*7, elapsed_ns=elapsed, records=records, final_values=values)
    return dict(start=start, end=start+elapsed, sources=["hpet", "hpet"], code=0, error="", data=data)


class ShortMutex(unittest.TestCase):
    def test_clock_change_rejects_a_sample_and_trial_flags_are_explicit(self):
        with patch.dict(s.os.environ, EFFECT_STM_TRIAL="matched", FIRST_PERF_DIR="wrong"):
            for arm in (None, "mutex", "ordered"):
                env = s.child_env(arm)
                self.assertNotIn("FIRST_PERF_DIR", env)
                self.assertEqual(env.get("EFFECT_STM_TRIAL"), "ordered" if arm == "ordered" else None)
        raw = sample("read8", "ordered", 0, 10)
        raw["sources"][1] = "tsc"
        with self.assertRaisesRegex(ValueError, "clocksource"):
            s.check(raw, "read8", "ordered", BUILD)

    def test_orders_balance_each_position_and_neighbor(self):
        groups = defaultdict(list)
        for plan in s.plans():
            groups[plan["layout"], plan["work"]].append(plan["order"])
        self.assertEqual(len(groups), 9)
        for orders in groups.values():
            for column in zip(*orders, strict=True):
                self.assertEqual(Counter(column), dict.fromkeys(s.ARMS, 3))
            adjacent = Counter(pair for order in orders for pair in pairwise(order))
            self.assertEqual(adjacent, dict.fromkeys(permutations(s.ARMS, 2), 3))

    def test_reject_wrong_trial_attempts_final_state_and_nonoverlap(self):
        for work, arm, field, value in (
            ("hot-inc", "mutex", "trial", "ordered"), ("hot-inc", "matched", "effective_trial", "ordered"),
            ("read8", "mutex", "attempts", 1), ("read8", "ordered", "conflicts", 1),
            ("hot-inc", "matched", "attempts", 899999), ("hot-inc", "matched", "elapsed_ns", 100),
            ("private-inc", "mutex", "final_values", [0]*1024),
        ):
            raw = sample(work, arm, 0, 10)
            row = raw["data"]
            (row if field in row else row["records"][0])[field] = value
            with self.subTest(work=work, arm=arm, field=field), self.assertRaises(ValueError):
                s.check(raw, work, arm, BUILD)
        raw = sample("hot-inc", "mutex", 0, 10)
        raw["data"]["elapsed_ns"] = raw["end"] = 20
        raw["data"]["records"][0].update(start=10, end=20, trace=dict(cpu=2, batch=[10, 20]))
        with self.assertRaisesRegex(ValueError, "overlap"):
            s.check(raw, "hot-inc", "mutex", BUILD)

    def test_clock_retry_replaces_the_whole_block_and_verifies_portable_pairs(self):
        plans, samples = list(s.plans()), []
        libs = {k: str(i)*64 for i, k in enumerate(s.EXTERNS)}
        outputs = {k: str(i)*64 for i, k in enumerate(s.design.LAYOUTS)}
        build = dict(base=BUILD, source="a"*64, patch=s.file_hash(s.HERE/"short_mutex.patch"),
                     linker=s.file_hash(s.HERE/"link.py"), libraries=libs,
                     link=dict(inputs=list(libs.values()), outputs=outputs))

        def exchange(i, retry, arm, work, binary):
            b = plans[i]["block"]
            elapsed = b*b if arm == "mutex" else b
            raw = sample(work, arm, len(samples)*1000, elapsed)
            if i == retry == 0:
                if arm == plans[0]["order"][1]:
                    raw.update(code=1, error=f"Error: {WIDE}\n")
                else:
                    raw = sample(work, arm, 0, 999)
            samples.append(dict(id=[i, retry, arm], raw=raw, sha256="a"*64))
            return raw

        table, intervals = s.walk(build, exchange)
        self.assertEqual(len(intervals), 434)
        rows = list(csv.DictReader(table.decode().splitlines()))
        self.assertEqual(len(rows), 45)
        for row in rows:
            if row["left"] == "mutex":
                factor = .5 if row["work"] == "hot-inc" else 1
                self.assertEqual(float(row["speed"]), 6.5*factor)
                self.assertEqual(float(row["speed_low"]), 3*factor)
                self.assertEqual(float(row["success_delta"]), factor-1)
                self.assertEqual(row["limit_delta"], "")
                self.assertEqual(row["left_conflict_fraction"], "")
            else:
                self.assertEqual(float(row["speed"]), 1)
                self.assertEqual(float(row["limit_delta"]), 0)
            if row["work"] == "hot-inc":
                self.assertEqual(float(row["right_conflict_fraction"]), 8/9)
                self.assertEqual(row["right_conflict_blocks"], "12")
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        env = dict(comparison="short-mutex", suite="short", processes=434, pairs=12,
                   clocksource="hpet", worker_cpus=s.environment.hx90.WORKERS, boot="a"*64)
        data = dict(build=build, samples=samples, schedule=s.digest(plans), controller="a"*64, environment=env)
        path = directory/"samples.json.gz"
        path.write_bytes(gzip.compress(s.runner.packed(s.seal(data))))
        (directory/"comparisons.csv").write_bytes(table)
        s.verify(directory)
        del samples[0]
        path.write_bytes(gzip.compress(s.runner.packed(s.seal(data))))
        with self.assertRaisesRegex(ValueError, "wrong sample"):
            s.verify(directory)
