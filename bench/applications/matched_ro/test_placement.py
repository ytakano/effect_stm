"""Offline pairing, replay and denominator checks for the private-cell study."""
from collections import defaultdict
import csv
import gzip
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from ..first_read.test_short_mutex import BUILD, WIDE, sample
from . import placement as p


RELEASE = {"original": {"base": BUILD}}


def rows(body):
    return list(csv.DictReader(body.decode().splitlines()))


class Placement(unittest.TestCase):
    def test_failed_launch_keeps_partial_record_and_closing_snapshot(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        name = next(p.plans())["layout"]
        binary = p.layout.binary(root, name)
        binary.parent.mkdir()
        binary.write_bytes(b"fixture")
        build = dict(RELEASE, layouts={name: {"sha256": p.file_hash(binary)}})
        snapshot = dict(ok=True, errors=[], clocksource="hpet")
        out = root/"out"

        def launch(exe, work, arm, raw):
            self.assertEqual((exe, work, arm), (binary, "private-inc", "ordered"))
            raw["start"] = 123
            raise TimeoutError("test timeout")

        with (patch.object(p.layout, "identity", return_value=build, create=True),
              patch.object(p, "snapshot", return_value=snapshot),
              patch.object(p.os, "sched_getaffinity", return_value={0}),
              patch.dict(p.os.environ, {}, clear=True),
              patch.object(p.short, "launch", side_effect=launch),
              self.assertRaises(TimeoutError)):
            p.collect(out, root)
        record = p.runner.read(out/"sample-0000.gz")
        self.assertEqual(record["id"], [1, name, 0, "ordered"])
        self.assertIn("test timeout", record["failure"])
        self.assertEqual(record["raw"], {"start": 123})
        self.assertEqual(p.runner.read(out/"after.gz"), snapshot)
        self.assertFalse((out/"samples.json.gz").exists())

    def test_mirror_blocks_and_arm_balance(self):
        blocks, first = defaultdict(list), defaultdict(list)
        for plan in p.plans():
            name = plan["layout"]
            blocks[plan["block"]].append((name, plan["order"]))
            first[name].append(plan["order"][0])
            self.assertEqual(plan["position"], len(blocks[plan["block"]]))
            self.assertCountEqual(plan["order"], p.layout.ARMS)
        self.assertEqual(len(blocks), 12)
        self.assertEqual(len(first), 23)
        for order in first.values():
            self.assertEqual(order.count("ordered"), 6)
        for b in range(1, 13, 2):
            self.assertCountEqual([name for name, _ in blocks[b]], p.layout.DESIGN)
            self.assertEqual(blocks[b+1], [(name, order[::-1]) for name, order in reversed(blocks[b])])
        self.assertEqual(len({order[0][0] for order in blocks.values()}), 12)

    def test_clock_rejection_is_not_a_license_to_hide_wrong_results(self):
        def exchange(label, binary):
            raw = sample(p.WORK, label[-1], 0, 100)
            raw.update(code=1, error=f"Error: {WIDE}\n")
            raw["data"]["final_values"][16] = 0
            return raw
        with self.assertRaisesRegex(ValueError, "final state"):
            p.walk(RELEASE, exchange)

    def test_retry_has_a_bound_and_requires_disjoint_intervals(self):
        def exchange(label, binary):
            start = label[2] if disjoint else 0
            return dict(start=start, end=start+1, code=1, sources=["hpet", "hpet"], data=None,
                        error="Error: short setup: uncheckable: wide calibration bracket\n")
        disjoint = False
        with self.assertRaisesRegex(ValueError, "process order"):
            p.walk(RELEASE, exchange)
        disjoint = True
        with self.assertRaisesRegex(RuntimeError, "persistent clock"):
            p.walk(RELEASE, exchange)

    def test_pairs_retries_times_contrasts_and_portable_replay(self):
        samples = []

        def exchange(label, binary):
            block, name, retry, arm = label
            elapsed = 10 * (block**2 if arm == "ordered" else block)
            if name == "17-run":
                elapsed *= 2
            raw = sample(p.WORK, arm, len(samples)*10000, elapsed)
            if len(samples) == 0:
                raw = sample(p.WORK, arm, 0, 9999)
            elif len(samples) == 1:
                raw.update(code=1, error=f"Error: {WIDE}\n")
            elif arm == "ordered":
                # Wall time stays unchanged, four workers start later.
                for i, worker in enumerate(raw["data"]["records"][:4]):
                    worker["start"] += elapsed * (6 if i == 0 else 5) // 10
                    worker["trace"]["batch"][0] = worker["start"]
            samples.append(dict(id=label, raw=raw, sha256="b"*64))
            return raw

        outputs, intervals = p.walk(RELEASE, exchange)
        self.assertEqual(len(intervals), 554)
        self.assertEqual(samples[0]["id"][3], samples[2]["id"][3])
        blocks = rows(outputs["blocks.csv"])
        self.assertEqual(len(blocks), 276)
        self.assertEqual(blocks[0]["retry"], "1")
        self.assertEqual(blocks[0]["ordered_ns"], "10")
        self.assertEqual(blocks[0]["ordered_worker_ns"], "5")
        self.assertEqual(float(blocks[0]["ordered_rate"]), 1_400_000*1e9/10)
        self.assertEqual(float(blocks[0]["ordered_worker_rate"]), 200_000*1e9/5)
        summary = rows(outputs["comparisons.csv"])
        self.assertEqual(len(summary), 23)
        for row in summary:
            self.assertEqual([float(row[k]) for k in ("speed", "speed_low", "speed_high", "speed_wins")],
                             [6.5, 3, 10, 11])
            self.assertEqual(float(row["worker_speed"]), 3.25)
            self.assertAlmostEqual(float(row["cpu2_speed"]), 2.6)
            self.assertEqual(float(row["cpu14_speed"]), 6.5)
        contrasts = rows(outputs["contrasts.csv"])
        self.assertEqual(len(contrasts), 10)
        for row in contrasts:
            self.assertEqual(float(row["speed"]), .5 if row["layout"] == "17-run" else 1)
            self.assertEqual(row["speed_wins"], "0")

        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        env = dict(comparison=p.STUDY, suite="short", processes=554, pairs=12, windows=1,
                   clocksource="hpet", worker_cpus=p.environment.hx90.WORKERS, boot="c"*64,
                   pswpin=0, pswpout=0, worker_device_irqs=0, worker_other_irqs=0, worker_softirqs=0)
        data = dict(build=RELEASE, samples=samples, schedule=p.digest(list(p.plans())), controller="d"*64,
                    environment=env, before="e"*64, after="f"*64)

        def save():
            (directory/"samples.json.gz").write_bytes(gzip.compress(p.runner.packed(p.seal(data))))
        save()
        for name, body in outputs.items():
            (directory/name).write_bytes(body)
        with patch.object(p.layout, "check_build", create=True) as check:
            p.verify(directory)
            check.assert_called_once_with(RELEASE)
            (directory/"blocks.csv").write_bytes(b"")
            with self.assertRaisesRegex(ValueError, "different blocks"):
                p.verify(directory)
            samples[0]["id"][1] = "43-base"
            save()
            with self.assertRaisesRegex(ValueError, "wrong sample"):
                p.verify(directory)
