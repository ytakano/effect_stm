"""Exercise the single-release diagnostic with synthetic STAMP results."""
import csv
import os
from subprocess import CompletedProcess
import unittest
from unittest.mock import patch

from bench.stamp import runner as r
from ..records import decode, encode, file_hash, seal, unseal
from . import test_quick, within as w


class Within(unittest.TestCase):
    def setUp(self):
        fixture = self.fixture = test_quick.Screening()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        self.root, self.directory = fixture.root, fixture.directory
        self.binary = self.root/"bin/prefetch/stm-bench"
        path = self.binary.with_name("build.json")
        info = unseal(decode(path.read_bytes()))
        info["features"] = w.build.FEATURES["prefetch"]
        path.write_text(encode(seal(info)))
        self.enterContext(patch.object(w.subprocess, "run", side_effect=self.child))

    def child(self, args, *, env, input, pass_fds, **kwargs):
        self.assertTrue(pass_fds and pass_fds == r.PASS_FDS)
        self.assertEqual(args[:2], [self.binary, "stamp"])
        request = decode(input)
        side = request["cases"][0]["pair"]["side"]
        on = side == "right"
        self.assertEqual(env["EFFECT_STM_DIAGNOSTIC_LOOP"], "on" if on else "off")
        [row] = self.fixture.invoke(args[-1], request, binary=self.binary)
        row["details"]["diagnostic_loop"] = on
        if args[-1] == "diagnose":
            counters = row["details"]["reserve"]
            counters.update(dict.fromkeys(w.LOOP, int(on)), revalidate_calls=1)
        elif not on:
            row["rate"] = row["latency"]["all"]["p99"] = 100
            row["counts"].update(success=48, limits=0)
        return CompletedProcess(args, 0, r.packed([row]))

    def test_run_and_replay(self):
        before = os.getenv("EFFECT_STM_DIAGNOSTIC_LOOP")
        w.run(self.root, self.directory)
        self.assertEqual(os.getenv("EFFECT_STM_DIAGNOSTIC_LOOP"), before)
        calls = self.fixture.calls
        self.assertEqual((calls["diagnose"], calls["probe"], calls["group"]), (2, 48, 48))
        with (self.directory/"pairs.csv").open() as stream:
            rows = list(csv.DictReader(stream))
        self.assertEqual(len(rows), 24)
        for i, row in enumerate(rows):
            self.assertEqual((row["app"], row["input"], row["workers"], row["stamp_ms"]),
                             (("labyrinth", "1", "7", "150"), ("labyrinth", "0", "3", "150"),
                              ("kmeans", "0", "3", "2000"))[min(i//6, 2)])
            order = ("right", "left") if i % 2 else ("left", "right")
            self.assertEqual((row["first"], row["p99_first"]), order)
            self.assertEqual([float(row[k]) for k in w.quick.METRICS], [1.2, .9, 1/64, 1/128])
            self.assertEqual((row["left_p99_ns"], row["right_p99_ns"]), ("100", "90"))
        with (self.directory/"reserve.csv").open() as stream:
            self.assertEqual([row["prefetched"] for row in csv.DictReader(stream)], ["0", "1"])
        manifest = unseal(decode((self.directory/"within.json").read_bytes()))
        self.assertEqual(manifest["complete"], file_hash(self.directory/"complete.gz"))
        self.assertEqual(manifest["outputs"]["pairs.csv"], file_hash(self.directory/"pairs.csv"))
        calls.clear()
        self.fixture.snapshot.side_effect = AssertionError("live replay")
        w.process(self.root, self.directory)
        self.assertEqual(calls, {"identity": 1, "verify": 49})
        (self.directory/"pairs.csv").write_text("changed")
        with self.assertRaisesRegex(ValueError, "changed diagnostic"):
            w.process(self.root, self.directory)

    def test_invalid_evidence(self):
        w.run(self.root, self.directory)
        raw = self.directory
        path = raw/"reserve.gz"
        record = r.read(path)
        for side, key, value, reason in [(0, "diagnostic_loop", 0, "diagnostic_loop"),
                                         (1, "diagnostic_loop", False, "diagnostic_loop"),
                                         (0, "build_prefetch", False, "read setting"),
                                         (0, "predictions", 1, "loop activity"),
                                         (1, "loop_extensions", 0, "loop activity")]:
            with self.subTest(side=side, key=key):
                details = record["rows"][side]["details"]
                with patch.dict(details["reserve"] if key in w.LOOP else details, {key: value}):
                    r.seal(path, record)
                receipt = w.quick.receipt(raw)
                del receipt["within.json"]
                r.seal(raw/"complete.gz", receipt)
                with self.assertRaisesRegex(ValueError, reason):
                    w.process(self.root, self.directory)
        r.seal(path, record)
        with self.assertRaisesRegex(ValueError, "changed diagnostic"):
            w.process(self.root, self.directory)

    def test_binary_changed_during_child(self):
        def replace(*args, **kwargs):
            child = self.child(*args, **kwargs)
            self.binary.write_text("changed")
            return child

        with patch.object(w.subprocess, "run", side_effect=replace), self.assertRaisesRegex(ValueError, "binary"):
            w.run(self.root, self.directory)
        self.assertTrue((self.directory/"failed.gz").exists())
        self.assertFalse((self.directory/"within.json").exists())
        with self.assertRaises(FileExistsError):
            w.run(self.root, self.directory)

    def test_missing_manifest_and_changed_source(self):
        self.directory.mkdir()
        with self.assertRaisesRegex(ValueError, "incomplete diagnostic"):
            w.process(self.root, self.directory)
        (self.root/"source.tar.gz").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "source"):
            w.process(self.root, self.directory)
