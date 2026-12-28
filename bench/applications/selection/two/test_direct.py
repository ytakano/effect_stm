"""Run with the pinned combination source as the working directory and PYTHONPATH."""
from collections import defaultdict
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, main, skipUnless
from unittest.mock import patch

from bench.applications.records import encode, file_hash
from bench.stamp import schedule
if __package__:
    from . import direct
else:
    import direct


class Direct(TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        self.run = self.root/"new"

    def test_preflight_binds_three_smoke_checks_to_release(self):
        source = self.root/"release"
        source.mkdir()
        meta = source/"comparison.json"
        meta.write_text("original")
        self.enterContext(patch.object(direct.export, "verify_source"))
        self.enterContext(patch.object(direct.screen, "manifest"))
        self.enterContext(patch.object(direct.runner, "MEASUREMENT_LOCK", self.root/"lock"))
        self.enterContext(patch.object(direct.paired, "identity", return_value={}))
        smoke = self.enterContext(patch.object(direct.paired, "smoke"))
        smoke.side_effect = ValueError("smoke failed")
        with self.assertRaisesRegex(ValueError, "smoke failed"):
            direct.preflight(source, self.root/"failed", True)
        self.assertFalse((self.root/"failed/preflight.gz").exists())
        smoke.reset_mock(side_effect=True)
        direct.preflight(source, self.run, True)
        direct.preflight(source, self.run, False)
        self.assertEqual([call.args[0].parent.name for call in smoke.call_args_list],
                         ["ordered", "compact", "compact-ordered"])
        another = self.root/"second"/self.run.name
        direct.preflight(source, another, True)
        self.assertNotEqual(direct.runner.read(self.run/"preflight.gz")["id"],
                            direct.runner.read(another/"preflight.gz")["id"])
        meta.write_text("different")
        with self.assertRaisesRegex(ValueError, "changed preflight"):
            direct.preflight(source, self.run, False)

    def test_cli_rejects_output_under_original_or_measurement(self):
        source = self.root/"release"
        check = self.enterContext(patch.object(direct, "preflight"))
        for destination in (source, source/"updates"):
            with patch.object(direct.sys, "argv", ["direct", str(source), str(destination), "main"]):
                with self.assertRaisesRegex(ValueError, "separate"):
                    direct.main()
        check.assert_not_called()
        self.enterContext(patch.object(direct.runner, "MEASUREMENT_LOCK", self.root/"lock"))
        for out in (source/"tables", self.run/"tables", self.root):
            argv = ["direct", str(source), str(self.run), "export", "--out", str(out)]
            with patch.object(direct.sys, "argv", argv), self.assertRaisesRegex(ValueError, "fresh"):
                direct.main()

    def setup_run(self):
        (self.run/"receipts").mkdir(parents=True)
        (self.run/"preflight.gz").write_text("run id")
        self.sha = file_hash(self.run/"preflight.gz")

    def stage(self, stage, n):
        for suite, right, path in direct.blocks(self.run, stage, n):
            path.mkdir(parents=True)
            for name in direct.expected_files(suite, right, n) - {"complete.gz"}:
                (path/name).write_text(path.name)
            files = direct.quick.receipt(path)
            direct.runner.seal(path/"complete.gz", files if suite == "quick" else dict(files=files))
        direct.runner.seal(direct.receipt_path(self.run, stage, n),
                           direct.stage_record(self.run, stage, n, self.sha))

    def test_reject_incomplete_initial_or_repeat(self):
        self.setup_run()
        with self.assertRaisesRegex(ValueError, "incomplete"):
            direct.collect_stage(self.root, self.run, "main", 6, self.sha)
        self.stage("synthetic", 6)
        with self.assertRaisesRegex(ValueError, "incomplete"):
            direct.collect_stage(self.root, self.run, "synthetic", 12, self.sha)
        self.stage("main", 6)
        self.assertEqual(len(direct.schedule(self.run)[0]), 6)
        self.stage("synthetic", 12)
        self.assertEqual([n for *_, n in direct.schedule(self.run)[0]], [6]*6+[12]*4)
        self.stage("main", 12)
        self.assertEqual(direct.schedule(self.run)[1], direct.STAGES)
        direct.receipt_path(self.run, "synthetic", 12).unlink()
        with self.assertRaisesRegex(ValueError, "incomplete"):
            direct.schedule(self.run)
        direct.receipt_path(self.run, "main", 12).unlink()
        with self.assertRaisesRegex(ValueError, "incomplete"):
            direct.schedule(self.run)
        (self.run/"loops/foreign").mkdir()
        with self.assertRaisesRegex(ValueError, "unexpected"):
            direct.schedule(self.run)

    def test_reject_foreign_order_receipt_and_run(self):
        self.setup_run()
        self.stage("synthetic", 6)
        self.stage("main", 6)
        entries, stages = direct.schedule(self.run)
        windows = [dict(block=str(p.relative_to(self.run))) for _, _, p, _ in entries]
        with patch.object(direct.export, "windows", return_value=windows):
            direct.check_prefix(self.run, stages, self.sha)
            windows.reverse()
            with self.assertRaisesRegex(ValueError, "wrong measurement order"):
                direct.check_prefix(self.run, stages, self.sha)
        path = entries[-1][2]/"complete.gz"
        path.write_text("another block")
        with self.assertRaisesRegex(ValueError, "foreign"):
            direct.check_stage(self.run, "main", 6, self.sha)
        (self.run/"preflight.gz").write_text("another run")
        with self.assertRaisesRegex(ValueError, "foreign"):
            direct.check_stage(self.run, "synthetic", 6, file_hash(self.run/"preflight.gz"))

    def test_next_stage_refuses_modified_raw_data_before_launch(self):
        self.setup_run()
        for stage, next_stage, n in (("synthetic", "main", 6), ("main", "synthetic", 12)):
            self.stage(stage, 6)
            for suite, _, path in direct.blocks(self.run, stage, 6):
                raw = path/"group-000.gz" if suite == "quick" else next(path.glob("*.jsonl"))
                original = raw.read_bytes()
                raw.write_bytes(original+b"altered")
                with self.assertRaisesRegex(ValueError, "changed measurements"):
                    direct.collect_stage(self.root, self.run, next_stage, n, self.sha)
                raw.write_bytes(original)
                direct.check_stage(self.run, stage, 6, self.sha)

    def test_reject_relabelled_series_and_symlinks(self):
        self.setup_run()
        for suite in ("loops", "updates"):
            directory = self.run/suite/"mislabelled"
            directory.mkdir(parents=True)
            for name in direct.expected_files(suite, "compact", 12):
                (directory/name).touch()
            with self.assertRaisesRegex(ValueError, "extra"):
                direct.check_files(directory, direct.expected_files(suite, "compact", 6))
        self.stage("synthetic", 6)
        directory = next(direct.blocks(self.run, "synthetic", 6))[2]
        path = directory/"complete.gz"
        foreign = self.root/"foreign"
        path.rename(foreign)
        path.symlink_to(foreign)
        with self.assertRaisesRegex(ValueError, "linked"):
            direct.check_stage(self.run, "synthetic", 6, self.sha)
        directory.rename(self.root/"other")
        directory.symlink_to(self.root/"other")
        with self.assertRaisesRegex(ValueError, "linked measurement directory"):
            direct.check_stage(self.run, "synthetic", 6, self.sha)

    def test_restore_archived_pair_count_on_failure(self):
        def fail(directory, binaries, collect):
            self.assertEqual(direct.updates.PAIRS, 12)
            self.assertEqual(list(binaries), ["ordered", "compact"])
            raise ValueError("bad record")
        with patch.object(direct, "check_files"), patch.object(direct.updates, "run", fail), \
                self.assertRaisesRegex(ValueError, "bad record"):
            direct.update_pairs(self.root, self.run, "compact", 12, False)
        self.assertEqual(direct.updates.PAIRS, 6)

    @skipUnless("compact-ordered" in direct.quick.COMPARISONS, "requires the combination source")
    def test_fixed_active_baseline_and_duration(self):
        for right in direct.RIGHTS:
            for n in (6, 12):
                plan = direct.options(right, n)
                self.assertEqual(plan["left"], "ordered")
                groups, other = direct.quick.plans(**plan)
                self.assertEqual((len(groups), other), (2*n, {}))
                self.assertEqual({(c["app"], c["variant"], c["engine"], c["workers"], c["series"])
                                  for group in groups for c in group}, {("labyrinth", 1, "ss", 7, "probe")})
                rows = [dict(pair=i+1, first="right" if i%2 else "left") for i in range(n)]
                with patch.object(direct.export, "rows", return_value=rows):
                    actual = direct.stamp_samples(self.root, plan)
                    self.assertEqual([r["p99_first"] for r in actual], ["right", "left"]*(n//2))
                    rows[0]["first"] = "right"
                    with self.assertRaisesRegex(ValueError, "mode order"):
                        direct.stamp_samples(self.root, plan)

    @skipUnless("compact-ordered" in direct.quick.COMPARISONS, "requires the combination source")
    def test_synthetic_replay_and_corruption(self):
        variants = ("ordered", "compact")
        order = []
        times = {"ordered": [1, 2, 3, 4, 5, 6], "compact": [1, 2, 3, 1, 1, 1]}
        for v in variants:
            for path in (self.root/"bin"/v/"ss_search", self.root/"writes"/v):
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(v)

        def invoke(argv, stdout, pass_fds, **kwargs):
            self.assertEqual(argv[:3], ["taskset", "-c", "2"])
            self.assertTrue(pass_fds and pass_fds == direct.runner.PASS_FDS)
            loops = argv[-1] == "loops"
            v = argv[3].parent.name if loops else argv[3].name
            diag = argv[-1] == "diag"
            if not diag:
                elapsed = times[v][order.count(v)]
                order.append(v)
            if loops:
                features = {k: k in schedule.READ_OPTIONS[v] for k in schedule.READ_FEATURES}
                rows = [dict(direct.controls.model(*key, v), **features, index="none", reread=False)
                        for key in direct.controls.CASES]
            else:
                rows = [direct.updates.expected(case, v, diag) for case in direct.updates.CASES]
            for row in rows:
                if not diag:
                    row["elapsed_ns"] = elapsed * row["reps" if loops else "requests"]
                stdout.write((encode(row)+"\n").encode())

        env = dict(ok=True, errors=[], clocksource="hpet", boot="test")
        self.enterContext(patch.object(direct.runner, "MEASUREMENT_LOCK", self.root/"lock"))
        self.enterContext(patch.object(direct.controls, "environment", return_value=env))
        self.enterContext(patch.object(direct.controls, "CASES", [("duplicate", 64)]))
        self.enterContext(patch.object(direct.os, "sched_getaffinity", return_value={0}))
        self.enterContext(patch.object(direct.subprocess, "run", invoke))
        self.enterContext(patch("builtins.print"))
        for suite, fn in (("loops", direct.loops), ("updates", direct.update_pairs)):
            order.clear()
            directory = self.run/suite
            fn(self.root, directory, "compact", 6, True)
            self.assertEqual(order, [*variants, *reversed(variants)]*3)
            tables = defaultdict(list)
            direct.synthetic_tables(tables, self.root, suite, directory, "compact", 6)
            first = tables[suite][0]
            self.assertEqual((first["left_ns"], first["right_ns"], first["speed"]), (3.5, 1, 2.5))
            if suite == "loops":
                self.assertGreater(first["right_rereads"], first["left_rereads"])
            else:
                self.assertEqual((first["left_pending"], first["right_pending"]), (0, 6048))
            next(directory.glob("*.jsonl")).write_text("")
            with self.assertRaisesRegex(ValueError, "changed"):
                fn(self.root, directory, "compact", 6, False)


if __name__ == "__main__":
    main()
