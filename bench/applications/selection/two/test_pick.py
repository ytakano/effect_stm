"""Tests with simulated timings and the isolated combination model."""
from collections import defaultdict
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, main
from unittest.mock import patch

from bench.applications.records import encode
from bench.stamp import schedule

if __package__:
    from . import pick
else:
    import pick


class Pick(TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        # The live tree no longer has the old standalone 2a Cargo option.
        self.enterContext(patch.dict(schedule.READ_OPTIONS, compact=("position", "compact")))

    def test_mixed_checksum_and_counts(self):
        cells = list(range(1, 65))
        checksum = 0
        for name in ("duplicate", "ascending") * 2:
            keys = pick.updates.keys(name)
            checksum += sum(cells[k] for k in keys)
            for k in keys:
                checksum += cells[k]
                cells[k] += 1
        for side, rule in zip(pick.SIDES, ("ordered", "compact"), strict=True):
            dup = pick.updates.model("duplicate", rule)
            asc = pick.updates.model("ascending", "ordered")
            mixed = pick.expected("mixed", side, True)
            self.assertEqual(mixed["checksum"], checksum)
            self.assertEqual(mixed["requests"], 4)
            self.assertEqual(mixed["cas_attempts"], 192)
            for key, value in dup.items():
                self.assertEqual(mixed[key], 2*(value + asc[key]))
            self.assertEqual(mixed["prefetched"], 0)
            self.assertFalse(mixed["loop_prefetch"])

    def test_reject_wrong_policy_and_measurement(self):
        path = self.root/"trace"
        for diagnostic, key, value in ((True, "pick", 1), (True, "link", 32),
                                       (True, "prefetched", 1), (False, "elapsed_ns", 0),
                                       (False, "checksum", 1)):
            rows = [pick.expected(case, "pick", diagnostic) for case in pick.CASES]
            if not diagnostic:
                for row in rows:
                    row.update(elapsed_ns=123)
            rows[3][key] = value
            path.write_text("\n".join(map(encode, rows)))
            with self.assertRaises(ValueError):
                pick.read(path, "pick", diagnostic)

    def test_order_and_paired_median(self):
        jobs = list(pick.order(12))
        self.assertEqual([v for _, v, _ in jobs[:6]], ["ordered", "pick"]*2 + ["pick", "ordered"])
        self.assertEqual(len(set(name for _, _, name in jobs)), 26)
        data = {}
        for rep, side, _ in jobs:
            data[rep, side] = [pick.expected(case, side, rep == 0) for case in pick.CASES]
            if rep:
                for row in data[rep, side]:
                    row["elapsed_ns"] = rep**2 if side == "ordered" else rep
        tables = defaultdict(list)
        pick.summary(data, 12, tables)
        self.assertEqual(len(tables["pairs"]), 12*len(pick.CASES))
        for row in tables["medians"]:
            self.assertEqual((row["speed_lo"], row["speed"], row["speed_hi"]), (3, 6.5, 10))
            self.assertNotEqual(row["speed"], row["left_ns"]/row["right_ns"])

    def test_preflight_rejects_modified_probe_or_release(self):
        run = self.root/"run"
        self.enterContext(patch.object(pick, "source", return_value="source"))
        release = self.enterContext(patch.object(pick, "release", return_value={"binary": "abc"}))
        binding = pick.preflight(run, True)
        self.assertEqual(pick.preflight(run), binding)
        release.return_value = {"binary": "def"}
        with self.assertRaisesRegex(ValueError, "changed release"):
            pick.preflight(run)
        (run/"pick.rs").write_text(pick.render()+"\n")
        with self.assertRaisesRegex(ValueError, "changed probe"):
            pick.preflight(run)

    def test_root_rejects_hidden_repeat_and_links(self):
        run = self.root/"run"
        run.mkdir()
        for name in ("ordered", "pick", "ordered.jsonl", "pick.jsonl", "preflight.json", "pick.rs"):
            (run/name).touch()
        self.assertEqual(pick.plan(run, "collect"), (6,))
        (run/"6").mkdir()
        self.assertEqual(pick.plan(run, "collect", True), (6, 12))
        self.assertEqual(pick.plan(run, "export"), (6,))
        (run/"12").mkdir()
        self.assertEqual(pick.plan(run, "export"), (6, 12))
        (run/"12").rename(run/"old-12")
        for stage in ("export", "collect"):
            with self.assertRaisesRegex(ValueError, "unexpected measurement root"):
                pick.plan(run, stage, stage == "collect")
        (run/"old-12").rename(self.root/"archive")
        (run/"12").symlink_to(self.root/"archive")
        with self.assertRaisesRegex(ValueError, "linked measurement"):
            pick.plan(run, "export")
        (run/"12").unlink()
        (run/"pick").rename(self.root/"binary")
        (run/"pick").symlink_to(self.root/"binary")
        with self.assertRaisesRegex(ValueError, "linked measurement"):
            pick.plan(run, "collect", True)

    def test_receipt_binds_files_and_preflight(self):
        def run(args, stdout, **kwargs):
            diag = args[-1] == "diag"
            side = args[3].name
            for case in pick.CASES:
                row = pick.expected(case, side, diag)
                if not diag:
                    row["elapsed_ns"] = 100
                stdout.write((encode(row)+"\n").encode())

        windows = [dict(ok=True, errors=[], clocksource="hpet", utc=f"2026-12-25T12:{minute:02}:00Z")
                   for minute in (0, 3, 2, 4)]
        self.enterContext(patch.object(pick.controls, "environment", side_effect=windows))
        self.enterContext(patch.object(pick, "preflight", return_value="id"))
        self.enterContext(patch.object(pick.subprocess, "run", side_effect=run))
        pick.block(self.root, 6, "id", True)
        with self.assertRaisesRegex(ValueError, "overlapping"):
            pick.block(self.root, 12, "id", True)
        with self.assertRaisesRegex(ValueError, "changed measurement"):
            pick.block(self.root, 6, "other")
        path = self.root/"6/1-ordered.jsonl"
        path.write_bytes(path.read_bytes().replace(b'"elapsed_ns":100', b'"elapsed_ns":101'))
        with self.assertRaisesRegex(ValueError, "changed measurement"):
            pick.block(self.root, 6, "id")


if __name__ == "__main__":
    main()
