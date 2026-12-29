"""Replay published rows through a mocked additional backend, without compiling."""
import csv
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

if __package__:
    from . import first_probe as p
else:
    import first_probe as p


class First(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory()))
        self.first, self.output = root / "build", root / "results"
        self.old = {name: root / name for name in p.SEEDS}
        self.refs = p.confirm.references()
        self.expected = p.templates(p.confirm.REFERENCE, self.refs)
        self.probe = SimpleNamespace(FEATURES=self.refs["normal"]["build"]["features"],
                                     build=self.build, preflight=self.preflight, synthetic=self.synthetic,
                                     graph=self.graph)
        self.enterContext(patch.object(p.confirm, "LOCK", root / "lock"))
        self.enterContext(patch.object(p.confirm, "pin_check"))
        self.source_info = p.source_info
        self.enterContext(patch.object(p, "source_info", return_value=self.probe))
        p.build(None, self.first, self.refs)

    def build(self, source, folder, seed):
        self.assertEqual(self.probe.FEATURES, {"matched": "ss-reuse-match"})
        folder.mkdir(parents=True)
        binaries = {key: sha256(f"{key}/{seed}".encode()).hexdigest()
                    for key in ("probe-matched", "replay-matched")}
        build = dict(self.refs[folder.name]["build"], binaries=binaries,
                     features=self.probe.FEATURES, backend=p.BACKEND)
        (folder / "build.json").write_bytes(p.confirm.encode(build))

    def preflight(self, folder, inputs):
        if folder.parent == self.first:
            self.assertEqual(self.probe.FEATURES, p.FEATURES)
            path = folder / "build.json"
            return dict(build=p.json.loads(path.read_bytes()), build_sha256=p.digest(path))
        ref = self.refs[folder.name]
        self.assertEqual(self.probe.FEATURES, ref["build"]["features"])
        return dict(build=ref["build"], build_sha256=ref["build_sha256"])

    def sample(self, folder, variant, case, mapping, diag):
        row = self.expected[case, mapping, variant, diag].copy()
        if not diag:
            row["elapsed_ns"] = 50 if folder.parent == self.first else 100 if variant == "ordered" else 75
        return row

    def synthetic(self, folder, variant, diag):
        return [self.sample(folder, variant, case, "synthetic", diag) for case in p.confirm.CASES]

    def graph(self, folder, inputs, variant, case, mapping, diag):
        return self.sample(folder, variant, case, mapping, diag)

    def test_ratios_and_replay(self):
        p.run(None, self.first, self.old, None, self.output)
        with (self.output / "medians.csv").open() as stream:
            rows = list(csv.DictReader(stream))
        self.assertEqual(len(rows), 3*26*4)
        for row in rows:
            if row["variant"] == "first":
                self.assertEqual((row["speed"], row["matched_speed"], row["wins"], row["matched_wins"]),
                                 ("2.0", "1.5", "8", "8"))
        path = self.output / "blocks.csv"
        path.write_bytes(path.read_bytes().replace(b"first", b"matched", 1))
        with self.assertRaisesRegex(ValueError, "changed first"):
            p.check(self.output)

    def test_median_of_paired_ratios(self):
        elapsed = iter([25, 100] * 4)
        def varied(folder, variant, diag):
            rows = self.synthetic(folder, variant, diag)
            if not diag and folder == self.first / "normal":
                rows[0]["elapsed_ns"] = next(elapsed)
            return rows
        self.probe.synthetic = varied
        p.run(None, self.first, self.old, None, self.output)
        with (self.output / "medians.csv").open() as stream:
            [row] = [r for r in csv.DictReader(stream) if r["layout"] == "normal"
                     and r["variant"] == "first" and r["case"] == p.confirm.CASES[0]]
        # Ratios of medians would be 100/62.5 and 75/62.5.
        self.assertEqual((row["speed"], row["matched_speed"], row["wins"], row["matched_wins"]),
                         ("2.5", "1.875", "4", "4"))

    def test_wrong_source_and_swapped_builds(self):
        old = self.refs["normal"]["build"]
        self.probe.sources = lambda: old["sources"]
        with (patch.object(p.confirm, "driver", return_value=SimpleNamespace(probe=self.probe)),
              patch.object(p, "digest", side_effect=["a"*64, old["lib"], old["lock"]]),
              self.assertRaisesRegex(ValueError, "wrong first source")):
            self.source_info(self.first, self.refs)
        _, builds = p.preflight(None, self.first, self.old, None, self.refs)
        p.manifest(builds, self.refs, {})
        for backend in (old["backend"], "a"*64):
            changed = {k: dict(b, backend=backend) for k, b in builds.items()}
            with self.assertRaisesRegex(ValueError, "foreign first build"):
                p.manifest(changed, self.refs, {})
        with self.assertRaisesRegex(ValueError, "foreign first build"):
            p.manifest(dict(builds, layout17=builds["layout43"], layout43=builds["layout17"]), self.refs, {})
        builds["normal"]["binaries"]["probe-matched"] = self.refs["layout17"]["build"]["binaries"]["probe-matched"]
        with self.assertRaisesRegex(ValueError, "foreign first build"):
            p.manifest(builds, self.refs, {})

    def test_wrong_diagnostics(self):
        def corrupt(folder, variant, diag):
            rows = self.synthetic(folder, variant, diag)
            if folder.parent == self.first:
                rows[0]["revalidate"] += 1
            return rows
        self.probe.synthetic = corrupt
        with self.assertRaisesRegex(ValueError, "changed diagnostics"):
            p.run(None, self.first, self.old, None, self.output)


if __name__ == "__main__":
    unittest.main()
