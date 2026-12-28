"""Synthetic controls for the five-layout comparison, without invoking a compiler."""
from datetime import datetime, timedelta, timezone
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, main
from unittest.mock import patch

from bench.applications.records import encode, file_hash, seal
if __package__:
    from . import relink as study
else:
    import relink as study


class Relink(TestCase):
    def test_only_layout_and_output_change(self):
        cmd = ["rustc", "+stable", "-O", "--extern", "stm=file", "pick.rs", "-o", "old"]
        self.assertEqual(study.command(cmd, 4, Path("new")), [
            *cmd[:-3], "-C", "link-arg=-Wl,--shuffle-sections=.text.*=4", "pick.rs", "-o", "new"])
        with self.assertRaises(ValueError):
            study.command(cmd, 6, Path("new"))

    def test_range_of_medians(self):
        rows = [dict(suite="pick", case="ascending", seed=i, speed=s)
                for i, s in enumerate([2, 4, 8, 1, 3], 1)]
        [result] = study.ranges(rows)
        self.assertEqual((result["speed_min"], result["speed_median"], result["speed_max"]), (1, 3, 8))
        for invalid in (rows[:-1], rows[::-1], rows + rows):
            with self.assertRaises(ValueError):
                list(study.ranges(invalid))

    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        self.parents = {name: self.root/name for name in ("pick", "sensitivity")}
        self.enterContext(patch.object(study, "drivers", side_effect=self.drivers))

    @staticmethod
    def row(side):
        return dict(case="example", pick=side == "pick", requests=1, checksum=9)

    def drivers(self, _):
        def release(parent, side, build):
            return dict(binary=f"{parent.name}-{side}", smoke=file_hash(parent/(side+".jsonl")),
                        rustc=["rustc", "pick.rs", "-o", str(parent/side)])

        probes = {}
        for name in self.parents:
            p = study.pick.load(study.pick.HERE/"pick.py")
            p.release = release
            p.preflight = lambda path: path.name
            p.CASES = ("example",)
            p.expected = lambda case, side, diag: self.row(side)
            probes[name] = p
        return probes

    def fixture(self):
        for path in self.parents.values():
            path.mkdir()
            for side in study.pick.SIDES:
                (path/f"{side}.jsonl").write_text(encode(self.row(side))+"\n")
        root = self.root/"layout"
        root.mkdir()

        def launch(args, **kwargs):
            if args[0] == "rustc":
                Path(args[-1]).write_text(args[-1])
            else:
                diag = args[-1] == "diag"
                side = args[-2 if diag else -1].name
                row = self.row(side)
                if not diag:
                    row.update(elapsed_ns=20 if side == "ordered" else 10)
                kwargs["stdout"].write((encode(row)+"\n").encode())

        self.enterContext(patch.object(study.subprocess, "run", side_effect=launch))
        study.save(root/"build.json", seal(dict(run="test", manifest=study.manifest(self.parents, root, True))))
        return root

    def test_duplicate_binary_and_smoke(self):
        root = self.fixture()
        path = root/"2-pick/ordered"
        body = path.read_bytes()
        path.write_bytes((root/"1-pick/ordered").read_bytes())
        with self.assertRaisesRegex(ValueError, "duplicate layout"):
            study.manifest(self.parents, root)
        path.write_bytes(body)
        (root/"2-pick/ordered.jsonl").write_text("changed")
        with self.assertRaisesRegex(ValueError, "changed diagnostic"):
            study.manifest(self.parents, root)

    def test_replay_requires_each_block_and_order(self):
        root = self.fixture()
        start = datetime(2026, 12, 1, tzinfo=timezone.utc)
        env = [dict(ok=True, errors=[], clocksource="hpet", utc=(start+timedelta(seconds=i)).isoformat())
               for i in range(20)]
        self.enterContext(patch.object(study.pick.controls, "environment", side_effect=env))
        self.enterContext(patch("builtins.print"))
        tables = study.measure(self.parents, root, True)
        self.assertEqual(tables, study.measure(self.parents, root, False))
        self.assertEqual(len(tables["pairs"]), 60)
        self.assertEqual(len(tables["ranges"]), 2)
        self.assertEqual([r["speed_median"] for r in tables["ranges"]], [2, 2])
        first, last = root/"1-pick/6", root/"5-pick/6"
        first.rename(root/"temp")
        last.rename(first)
        (root/"temp").rename(last)
        with self.assertRaisesRegex(ValueError, "changed measurement"):
            study.measure(self.parents, root, False)


if __name__ == "__main__":
    main()
