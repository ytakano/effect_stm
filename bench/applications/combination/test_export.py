"""Run with the same isolated sources and Python path as export.py."""
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, main
from unittest.mock import patch

from bench.applications.records import encode, file_hash, seal
from bench.stamp import runner
import export
import screen
import updates


def snapshot(second, boot="test"):
    return dict(ok=True, errors=[], clocksource="hpet", boot=boot, utc=f"2026-12-28T08:00:{second:02d}+00:00")


class Export(TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_release_compares_sources_independently_of_enclosing_revision(self):
        origin = dict(revision="f"*40, sources={"Cargo.lock": "saved"})
        (self.root/"source.json").write_text(encode(seal(dict(origin=origin))))
        with patch.object(export.prepare, "verify") as verify, patch.object(export.build, "sources") as sources:
            sources.return_value = origin["sources"]
            export.verify_source(self.root)
            verify.assert_called_once_with()
            sources.return_value = {"Cargo.lock": "changed"}
            with self.assertRaisesRegex(ValueError, "different release sources"):
                export.verify_source(self.root)

    def test_schedule_distinguishes_direct_and_repeated_comparisons(self):
        check = dict(comparison=screen.TRIPLE, stage="guard", pairs=12, long=True,
                     only=[["stamp", "intruder", 1, "ss", 5]])
        block = "check-guard-"+screen.TRIPLE
        with patch.object(export.decision, "confirm", return_value=[(block, check)]):
            plan = dict(export.schedule(self.root))
        self.assertEqual(len(plan), 19)
        self.assertEqual(plan[block], check)
        self.assertEqual(plan["guard-"+screen.TRIPLE]["pairs"], 6)
        direct = "direct-ordered-prefetch"
        self.assertEqual(export.labels(direct, plan[direct]),
                         dict(block=direct, left="ordered-prefetch", right=screen.TRIPLE))
        self.assertEqual(export.labels("main-aa", plan["main-aa"]),
                         dict(block="main-aa", left="baseline", right="baseline"))

    def test_windows_across_suites(self):
        quick = self.root/"quick"/"main-aa"
        micro = self.root/"micro"/"compact"
        quick.mkdir(parents=True)
        micro.mkdir(parents=True)
        runner.seal(quick/"before.gz", snapshot(2))
        runner.seal(quick/"after.gz", snapshot(4))
        receipts = [quick/"complete.gz", micro/"complete.json"]

        def check(start, end, boot="test"):
            window = dict(before=snapshot(start, boot), after=snapshot(end, boot))
            (micro/"environment.json").write_text(encode(seal(window)))
            export.windows(self.root, receipts)

        check(1, 2)
        with self.assertRaisesRegex(ValueError, "overlapping"):
            check(1, 3)
        with self.assertRaisesRegex(ValueError, "invalid time"):
            check(5, 5)
        with self.assertRaisesRegex(ValueError, "different HX90"):
            check(5, 6, "another")

    def test_update_replay_keeps_paired_ratio_and_both_diagnostics(self):
        directory = self.root/"updates"/"baseline-to-ordered"
        directory.mkdir(parents=True)
        (self.root/"writes").mkdir()
        (directory/"environment.before.json").write_text(encode(seal(snapshot(1))))
        (directory/"environment.json").write_text(encode(seal(dict(before=snapshot(1), after=snapshot(2)))))
        binaries = {}
        for variant, timings in (("baseline", [1, 2, 3, 4, 5, 6]), ("ordered", [1, 2, 3, 1, 1, 1])):
            exe = self.root/"writes"/variant
            exe.write_text(variant)
            binaries[variant] = file_hash(exe)
            for name, elapsed in [("diag", None), *enumerate(timings)]:
                rows = [updates.expected(case, variant, elapsed is None) for case in updates.CASES]
                if elapsed is not None:
                    for row in rows:
                        row["elapsed_ns"] = elapsed * row["requests"]
                (directory/f"{name}-{variant}.jsonl").write_text("".join(encode(r)+"\n" for r in rows))
        files = {p.name: file_hash(p) for p in directory.iterdir()}
        runner.seal(directory/"complete.gz", dict(files=files, binaries=binaries))
        records = list(export.update_rows(self.root, "baseline", "ordered"))
        self.assertEqual([row["case"] for row in records], list(updates.CASES))
        first = records[0]
        self.assertEqual((first["left_ns"], first["right_ns"], first["speed"]), (3.5, 1, 2.5))
        self.assertEqual((first["left_pending"], first["right_pending"]), (6048, 0))
        self.assertEqual(records[1]["right_pending"], 4032)
        out = self.root/"csv"
        export.write(out, dict(updates=records))
        self.assertEqual(export.rows(out/"updates.csv")[0]["speed"], "2.5")
        with self.assertRaises(FileExistsError):
            export.write(out, dict(updates=records))
        (directory/"0-ordered.jsonl").write_text("")
        with self.assertRaisesRegex(ValueError, "changed update"):
            list(export.update_rows(self.root, "baseline", "ordered"))


if __name__ == "__main__":
    main()
