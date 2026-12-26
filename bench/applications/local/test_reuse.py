"""Exercise the routing follow-up using only synthetic rows in a temporary directory."""
from collections import defaultdict
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from ..records import decode, digest, encode, file_hash, seal
from . import archive, reuse, runner
from .matrix import CPUS, HASHES


def outcome(spec):
    n, rounds = spec["workers"], spec["rounds"]
    size = rounds * 256
    data = dict(**spec, status="ok", invariants=True, backend_id=spec["method"],
                version_mode="NA", identity=False, groups=0, group_words=0, fallback=None,
                init_ns=100, process_ns=5000, kernel_ns=4500, generation_ns=100, post_ns=500,
                initial_cost=10000, final_cost=10000-rounds, gain=rounds, changes=rounds,
                costs=list(range(10000, 9999-rounds, -1)), requests=size, committed=size,
                rejected=size-rounds, attempts=size, conflicts=0, batches=rounds,
                worker_jobs=[rounds*(256*(i+1)//n-256*i//n) for i in range(n)],
                retry_limits=0, capacity_failures=0)
    for name in HASHES:
        data[name] = digest([name, spec["seed"], 0 if name == "input_hash" else rounds])
    if spec["method"] == "direct":
        data.update(context_bytes=0, store_bytes=512*(12*spec["width"]+8)+256**2*4)
    return data


def trial(plan, i, fd):
    job = plan["jobs"][i]
    start = (i+1)*10000
    metrics = dict(wall_ns=6000, cpu_us=3, rss_kib=100, codes=[0],
                   start_raw_ns=start, end_raw_ns=start+6000)
    return dict(id=f'{plan["checksum"]}:{i}', job=job, status="ok", source=["hpet", "hpet"],
                data=outcome(job["spec"]), metrics=metrics)


class Schedule(unittest.TestCase):
    def test_fixed_inputs_rotated_pairs_and_counts(self):
        for stage, seeds in (("pilot", (4919, 4931)), ("full", (5003, 5009, 5011, 5021, 5023, 5039))):
            series = reuse.jobs(stage)
            self.assertEqual(len(series), 40*5*len(seeds))
            groups = defaultdict(list)
            for i, job in enumerate(series):
                rep, position = divmod(i//5, 40)
                base, offset = divmod(position, 4)
                index = base*4 + (3-offset if rep % 2 else offset)
                self.assertEqual((job["rep"], job["index"]), (rep, index))
                s = job["spec"]
                self.assertEqual((s["seed"], s["initial_seed"]), (seeds[rep], 100000+seeds[rep]))
                self.assertEqual((s["shape"], s["width"], s["rounds"]),
                                 (("tight", "loose")[index//20], (8,16,32,64,128)[index//4%5],
                                  (16,64,256,1024)[index%4]))
                self.assertEqual(s["cpus"], CPUS[:s["workers"]])
                self.assertFalse(s["verify"] or s["diagnostic"])
                groups[index, rep].append((s["method"], s["workers"]))
            base = [("seq", 1), ("direct", 1), ("direct", 3), ("direct", 5), ("direct", 7)]
            for (index, rep), group in groups.items():
                start = (index + rep//2) % 5
                order = base[start:]+base[:start]
                self.assertEqual(group, order[::-1] if rep % 2 else order)


class Replay(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.base = Path(directory.name)
        self.env = dict(ok=True, errors=[], clocksource="hpet")
        self.binding = dict(audit=seal({"verified": True}))
        self.main = self.base/"demo-full/routing/checks/final.json"
        self.main.parent.mkdir(parents=True)
        self.main.write_text("main")
        metadata = dict(environment=self.env, binding=self.binding, timer="hpet", latency="rdtscp", memory="rss")
        self.original = dict(case="routing", stage="full", metadata=metadata)
        self.enterContext(patch.object(archive, "read", return_value=(self.original, [])))
        self.enterContext(patch.object(runner, "ROOT", self.base))
        self.enterContext(patch.object(runner, "binding", return_value=self.binding))
        self.enterContext(patch.object(runner, "environment", return_value=self.env))
        self.enterContext(patch.object(runner, "measure", side_effect=trial))
        self.enterContext(patch.object(reuse, "instances", return_value=[next(reuse.instances("routing", "full"))]))
        self.enterContext(patch("os.sched_getaffinity", return_value={0}))
        self.enterContext(patch("shutil.disk_usage", return_value=type("Usage", (), {"free": 4 << 30})))
        self.pilot = reuse.location("demo", "pilot")
        self.full = reuse.location("demo", "full")
        self.references = []

        def independent(spec, **kwargs):
            self.assertEqual((spec["verify"], spec["method"], spec["workers"]), (True, "seq", 1))
            self.references.append(spec)
            return encode(outcome(spec))

        self.enterContext(patch.object(runner, "argv", side_effect=lambda spec: spec))
        self.enterContext(patch.object(runner.subprocess, "check_output", side_effect=independent))

    def test_full_requires_complete_pilot_and_frozen_source(self):
        with self.assertRaises(FileNotFoundError):
            reuse.collect(self.full, "full", 1)
        pilot, rows = reuse.collect(self.pilot, "pilot", 1)
        self.assertEqual([s["rounds"] for s in self.references],
                         [16, 64, 256, 1024, 1024, 256, 64, 16])
        self.assertEqual(pilot["metadata"]["main_final"], file_hash(self.main))
        self.assertEqual(pilot["metadata"]["reuse_sha256"], file_hash(reuse.__file__))
        plan, full = reuse.collect(self.full, "full", 1)
        self.assertEqual(len(self.references), 8+24)
        self.assertEqual(len(full), 120)
        self.assertEqual(plan["metadata"]["prior"]["estimate"], archive.projection("routing", rows))
        self.assertEqual(reuse.read(self.full), (plan, full))
        with patch.object(runner, "measure", side_effect=AssertionError):
            self.assertEqual(reuse.collect(self.full, "full", 1), (plan, full))
        with patch.object(reuse, "__file__", __file__), self.assertRaises(ValueError):
            reuse.collect(self.pilot, "pilot", 1)
        self.main.write_text("changed")
        with self.assertRaises(ValueError):
            reuse.read(self.full)

    def test_changed_live_host_build_and_approval(self):
        for name, value in [("binding", {}), ("environment", dict(self.env, boot="other"))]:
            with patch.object(runner, name, return_value=value), self.assertRaises(ValueError):
                reuse.collect(self.pilot, "pilot", 1)
        receipt = self.base/"demo-validation/approved/audit.json"
        receipt.parent.mkdir(parents=True)
        runner.save(receipt, seal({}))
        with self.assertRaisesRegex(ValueError, "wrong approved build"):
            reuse.collect(self.pilot, "pilot", 1)
        self.assertFalse(self.pilot.exists())

    def test_recovery_keeps_interrupted_block_and_rechecks_closed_rows(self):
        def interrupt(plan, i, fd):
            if i == 3:
                raise KeyboardInterrupt
            return trial(plan, i, fd)

        with patch.object(runner, "measure", side_effect=interrupt), self.assertRaises(KeyboardInterrupt):
            reuse.collect(self.pilot, "pilot", 1)
        path = self.pilot/"runs.jsonl"
        original = path.read_bytes()
        with self.assertRaises(OSError):
            reuse.read(self.pilot)
        _, rows = reuse.collect(self.pilot, "pilot", 1)
        self.assertEqual(len(rows), 40)
        interrupted, = (self.pilot/"checks").glob("interrupted-*.jsonl")
        self.assertEqual(interrupted.read_bytes(), original)
        path.write_bytes(path.read_bytes()+original)
        with self.assertRaises(ValueError):
            reuse.read(self.pilot)

    def test_oracle_rejects_different_prefix_or_initial_state(self):
        plan, _ = reuse.collect(self.pilot, "pilot", 1)
        refs = archive.check_reference(self.pilot, plan)
        reuse.prefixes(list(reversed(plan["jobs"])), refs)
        for key in ("1-0", "1-1"):
            # The last cost of the 64-round result only overlaps the longer runs.
            wrong_end = refs[key]["costs"][:-1] + [0]
            for bad in (dict(input_hash="d"*64), dict(costs=wrong_end)):
                with self.subTest(key=key, field=next(iter(bad))), self.assertRaises(ValueError):
                    reuse.prefixes(plan["jobs"], {**refs, key: dict(refs[key], **bad)})
        path = self.pilot/"checks/reference.json"
        path.write_text(encode(decode(path.read_text())))
        with self.assertRaises(ValueError):
            reuse.read(self.pilot)
