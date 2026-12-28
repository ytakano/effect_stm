"""Offline input, model and release checks for the duplicate-position sweep."""
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, main
from unittest.mock import patch

from bench.applications.records import encode
from bench.stamp import schedule
if __package__:
    from . import sensitivity as sweep
else:
    import sensitivity as sweep


class Sensitivity(TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        self.enterContext(patch.dict(schedule.READ_OPTIONS, compact=("position", "compact")))

    def test_positions_and_attempt_counts(self):
        self.assertEqual(len(sweep.CASES), 16)
        for case, keys in sweep.CASES.items():
            m = len(keys)
            first = [i for i, k in enumerate(keys) if k in keys[:i]]
            if case.startswith("repeat-"):
                i = int(case.split("-")[-1])
                self.assertEqual(first, [i])
                self.assertEqual(keys[i], i-1)
                self.assertEqual(keys[i+1:], list(range(i+1, m)))
            elif case.startswith("ascending-"):
                self.assertEqual(keys, list(range(m)))
            else:
                self.assertEqual(len(first), 32)
            for side in sweep.pick.SIDES:
                row = sweep.expected(case, side, True)
                self.assertEqual(row["cas_attempts"], len(set(keys)))
                self.assertEqual(row["prefetched"], 0)
                self.assertEqual(row["requests"], 1)
                self.assertEqual(row["m"], m)
                self.assertEqual(row["link"] == len(set(keys)), not first or side == "ordered")
                self.assertEqual(row["checksum"], sum(2*(k+1) for k in keys)+len(first))
        self.assertEqual(sweep.CASES["halves-64"], list(range(32))*2)
        self.assertEqual(sweep.CASES["adjacent-64"], [k for k in range(32) for _ in range(2)])
        self.assertEqual(sweep.CASES["interleaved-64"][:8], [0, 1, 0, 1, 2, 3, 2, 3])

    def test_late_duplicate_changes_only_pending_and_link_work(self):
        for m in (8, 16, 64):
            name = f"repeat-{m}-at-{m-1}"
            left, right = (sweep.expected(name, s, True) for s in sweep.pick.SIDES)
            for key in ("rereads", "revalidate", "position_hits", "slot", "cas_attempts"):
                self.assertEqual(left[key], right[key])
            for key in ("link", "pending"):
                self.assertLess(left[key], right[key])
            early = f"repeat-{m}-at-1"
            self.assertGreater(sweep.expected(early, "ordered", True)["revalidate"],
                               sweep.expected(early, "pick", True)["revalidate"])

    def test_release_and_trace_binding(self):
        probe = sweep.driver(self.root/"base")
        run = self.root/"new"
        parent = self.enterContext(patch.object(sweep.pick, "preflight", return_value="base-hash"))
        cmd = ["rustc", "--extern", "stm=file", "base.rs", "-o", "old"]
        self.enterContext(patch.object(sweep.pick, "release", return_value=dict(rustc=cmd, libs={})))

        run_command = sweep.subprocess.run

        def launch(args, **kwargs):
            if args[0] == "rustfmt":
                return run_command(args, **kwargs)
            if args[0] == "rustc":
                self.assertEqual(args[:-3], cmd[:-3])
                Path(args[-1]).write_bytes(b"exe")
            else:
                for case in sweep.CASES:
                    row = sweep.expected(case, args[0].name, True)
                    kwargs["stdout"].write((encode(row)+"\n").encode())

        self.enterContext(patch.object(sweep.subprocess, "run", side_effect=launch))
        self.assertEqual(probe.preflight(run, True), probe.preflight(run))
        self.assertFalse((self.root/"base").exists())
        parent.return_value = "other"
        with self.assertRaisesRegex(ValueError, "changed release"):
            probe.preflight(run)
        parent.return_value = "base-hash"
        path = run/"pick.jsonl"
        lines = path.read_bytes().splitlines(keepends=True)
        lines[1], lines[2] = lines[2], lines[1]
        path.write_bytes(b"".join(lines))
        with self.assertRaisesRegex(ValueError, "unexpected pick trace"):
            probe.preflight(run)


if __name__ == "__main__":
    main()
