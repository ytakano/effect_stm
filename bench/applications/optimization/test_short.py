"""Exercise the independent short ledger without running any benchmark."""
import fcntl
import itertools
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from ..records import decode, file_hash, seal, unseal
from ..runner import save
from . import build, paired, short


class ShortLedger(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (self.root/"source.json").touch()
        self.env = dict(ok=True, clocksource="hpet", errors=[], boot="test")
        self.tick = itertools.count(1).__next__
        self.enterContext(patch.object(build, "freeze"))
        self.enterContext(patch.object(build, "binaries", return_value={"test": True}))
        for module in (short, paired):
            self.enterContext(patch.object(module, "environment", return_value=self.env))
        self.enterContext(patch.object(paired, "now", self.tick))
        self.enterContext(patch.object(short, "print"))
        self.clocks = self.enterContext(patch.object(paired, "verify_clocks"))
        self.run_row = self.enterContext(patch.object(paired, "run_row", side_effect=self.row))

    def row(self, root, plan, i, fd):
        self.assertEqual((root, plan["stage"], fd), (self.root, "short", 7))
        job = plan["jobs"][i]
        spec = job["spec"]
        n, calls = spec["workers"], paired.CALLS
        start, end = self.tick(), self.tick()
        records = [dict(cpu=cpu, done=calls, attempts=calls, conflicts=0, start=start, end=end)
                   for cpu in paired.matrix.CPUS[:n]]
        values = list(range(1024)) if spec["work"] == "read8" else [0]*1024
        if spec["work"] != "read8":
            for worker in range(n):
                values[0 if spec["work"] == "hot-inc" else worker*16] += calls
        variant = job["variant"]
        reread, index = paired.matrix.SS_VARIANTS["baseline" if variant in paired.READ_FEATURES else variant]
        latency = spec["mode"] == "all"
        data = dict(work=spec["work"], engine=paired.ENGINES[spec["engine"]], workers=n,
                    calls=n*calls, done=n*calls, records=records, reread=reread, index=index,
                    **{key: key == variant for key in paired.READ_FEATURES},
                    elapsed_ns=end-start, final_values=values, latency=latency, p99_ns=1 if latency else None)
        return dict(job=job, id=f'{plan["checksum"]}:{i}', code=0, error="", data=data, start=start, end=end)

    def old_sample(self):
        directory = self.root/"local/aa"
        (self.root/"local/prepare").mkdir(parents=True)
        (self.root/"local/prepare/complete.json").touch()
        tag, settings = paired.manifest(self.root, "aa", True)
        for name, plan in short.schedule("aa", 12):
            paired.collect_block(self.root, directory/(name+".jsonl"), plan, tag, settings, 7)
        # The excluded files are deliberately absent. Only their receipt entries remain.
        files = {name+".jsonl": "0"*64 for name, _ in paired.schedule("aa", 12)}
        files.update(short.hashes(directory, "aa", 12))
        save(directory/"complete-12.json", seal(dict(manifest=tag, pairs=12, blocks=files)))
        self.run_row.reset_mock()
        self.clocks.reset_mock()
        return directory

    def test_exact_import_is_independent_after_registration(self):
        old = self.old_sample()
        before = {p.name: file_hash(p) for p in old.iterdir()}
        with self.assertRaisesRegex(ValueError, "--import-prefix"):
            short.measure(self.root, "aa", 12, 7)
        short.measure(self.root, "aa", 12, 7, True)
        self.run_row.assert_not_called()
        self.assertGreaterEqual(self.clocks.call_count, 12)
        self.assertEqual(before, {p.name: file_hash(p) for p in old.iterdir()})
        directory = self.root/"short/aa"
        proof = unseal(decode((directory/"complete-12.json").read_bytes()))
        self.assertEqual(proof["prefix"]["receipt"], before["complete-12.json"])
        self.assertEqual(proof["blocks"], {k: v for k, v in before.items() if k.endswith(".jsonl")})
        (self.root/"local").rename(self.root/"original")
        short.measure(self.root, "aa", 24, 7)
        self.assertEqual(self.run_row.call_count, 12*48)
        for pairs in (12, 24):
            self.assertEqual(sum(len(r) for _, r, _ in short.replay(self.root, "aa", pairs)), pairs*48)
        (directory/"short-00.jsonl").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "changed imported prefix"):
            list(short.replay(self.root, "aa", 24))

    def test_bad_original_clock_or_digest_cannot_be_imported(self):
        old = self.old_sample()
        self.clocks.side_effect = ValueError("clock")
        with self.assertRaisesRegex(ValueError, "clock"):
            short.measure(self.root, "aa", 12, 7, True)
        (old/"short-01.jsonl").write_bytes(b"truncated")
        with self.assertRaisesRegex(ValueError, "original short sample"):
            short.measure(self.root, "aa", 12, 7, True)
        self.assertFalse((self.root/"short").exists())
        self.run_row.assert_not_called()

    def test_fresh_aa_extension_and_independent_candidates(self):
        with self.assertRaisesRegex(ValueError, "initial 12"):
            short.measure(self.root, "aa", 24, 7)
        for case, pairs in (("aa", 12), ("aa", 24), ("reread", 24), ("index", 12)):
            short.measure(self.root, case, pairs, 7)
            tag, settings = short.manifest(self.root, case)
            self.assertEqual(settings, self.env)
            plans = [p for p, _, _ in short.replay(self.root, case, pairs)]
            self.assertEqual(plans, [p for _, p in itertools.islice(paired.schedule(case, pairs), pairs)])
            directory = self.root/"short"/case
            self.assertEqual(tag, decode((directory/"manifest.json").read_bytes())["checksum"])
        self.assertFalse((self.root/"local").exists())
        self.assertEqual(self.run_row.call_count, 60*48)
        (self.root/"short/aa/complete-12.json").write_text("{}")
        with self.assertRaisesRegex(ValueError, "checksum"):
            list(short.replay(self.root, "aa", 24))

    def test_resume_preserves_interrupted_data_and_rejects_extra_blocks(self):
        def interrupt(root, plan, i, fd):
            if plan["rep"] == 1 and i == 1:
                raise KeyboardInterrupt
            return self.row(root, plan, i, fd)
        self.run_row.side_effect = interrupt
        with self.assertRaises(KeyboardInterrupt):
            short.measure(self.root, "aa", 12, 7)
        directory = self.root/"short/aa"
        partial = (directory/"short-01.pending").read_bytes()
        self.run_row.side_effect = self.row
        self.run_row.reset_mock()
        short.measure(self.root, "aa", 12, 7)
        self.assertEqual(self.run_row.call_count, 11*48)
        self.assertEqual([p.read_bytes() for p in directory.glob("*.raw")], [partial])
        (directory/"unexpected.jsonl").touch()
        with self.assertRaisesRegex(ValueError, "extra"):
            list(short.replay(self.root, "aa", 12))

    def test_fatal_stops_every_comparison_and_import_is_restricted(self):
        for case, pairs in (("aa", 24), ("index", 12), ("reread", 12)):
            with self.assertRaisesRegex(ValueError, "only import"):
                short.measure(self.root, case, pairs, 7, True)
        self.run_row.side_effect = ValueError("transaction failed")
        with self.assertRaisesRegex(ValueError, "transaction failed"):
            short.measure(self.root, "aa", 12, 7)
        with self.assertRaisesRegex(ValueError, "correctness failure"):
            short.measure(self.root, "index", 12, 7)
        self.assertEqual(self.run_row.call_count, 1)

    def test_full_cli_only_accepts_comparisons_with_manifests(self):
        with patch.object(short, "replay", return_value=[]) as replay:
            for name in ("aa", "reread", "index", "selective", "position", "prefetch"):
                with self.subTest(name=name), patch("sys.argv", ["short", "verify", str(self.root), name]):
                    short.main()
                    replay.assert_called_with(self.root, name, 12)
            replay.reset_mock()
            with patch("sys.argv", ["short", "verify", str(self.root), "ordered"]), patch("sys.stderr"):
                with self.assertRaises(SystemExit) as exc:
                    short.main()
                self.assertEqual(exc.exception.code, 2)
            replay.assert_not_called()

    def test_controller_and_shared_lock_are_required(self):
        with patch.object(short, "ROOT", self.root), patch.object(short, "measure") as measure, \
                patch("sys.argv", ["short", "run", str(self.root), "aa"]), \
                patch.object(short.os, "sched_getaffinity", return_value={0, 2}) as affinity:
            with self.assertRaisesRegex(ValueError, "CPU 0"):
                short.main()
            affinity.return_value = {0}
            with (self.root/".measurement.lock").open("a") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                with self.assertRaises(BlockingIOError):
                    short.main()
            measure.assert_not_called()
