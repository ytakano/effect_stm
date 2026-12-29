"""Small synthetic cross-study checks. No benchmark binaries or saved runs are needed."""
import csv
import gzip
from itertools import combinations, product
from pathlib import Path
import tempfile
import unittest
from unittest.mock import call, patch

from ..records import digest, encode, seal
from . import check as c


class CrossStudy(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def write(self, name, data, sealed=True):
        path = self.root/(name+".json.gz")
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_bytes(gzip.compress(encode(seal(data) if sealed else data).encode()))

    def test_repeat_build_boot_and_process_intervals(self):
        for i, name in enumerate(("placement", "placement-repeat", "robust", "robust-repeat")):
            data = dict(build=dict(name=name.split("-")[0]), environment=dict(boot="a"*64, processes=2),
                        samples=[dict(raw=dict(start=k, end=k+1)) for k in (2*i, 2*i+1)])
            self.write(name+"/samples", data)
        self.assertEqual(c.repeats(self.root), {"name": "robust"})
        for change in (dict(build=dict(name="other")), dict(environment=dict(boot="b"*64, processes=2)),
                       dict(samples=[dict(raw=dict(start=k, end=k+1)) for k in (4, 5)]),
                       dict(samples=[dict(raw=dict(start=k, end=k+1)) for k in (5, 7)])):
            self.write("robust-repeat/samples", dict(data, **change))
            with self.assertRaises(ValueError):
                c.repeats(self.root)

    def test_release_identity(self):
        libs = dict(stm="a"*64, stm_backends="b"*64)
        for name in ("alias", "mixed"):
            self.write(name+"/samples", dict(build=dict(libraries=libs)))
        base, links = dict(generator_sha256="c"*64), {"cc": "d"*64}
        cargo = dict(base=base, study="updates", layouts={}, links=digest(links))
        artifacts = {}
        for name in c.LAYOUTS:
            binary, short, release = (digest([name, key]) for key in ("binary", "short", "release"))
            cargo["layouts"][name] = dict(binary_sha256=binary, short_sha256=short, release=release)
            artifacts[name] = dict(short=short, binary=binary, links=links, generator=base["generator_sha256"])
            self.write("private-pilot/"+name, dict(layout=name, short=short, binary=binary), sealed=False)
            for suite in ("pilot", "active", "recheck"):
                header = dict(layout=name, suite=suite, release=release, candidate="pair-ro",
                              build=dict(base, binary_sha256=binary, short_sha256=short))
                self.write(suite+"/stamp-mutex/"+name, dict(header=header))
        self.write("short/samples", dict(build=cargo, candidate="pair-ro"))
        (self.root/"updates").mkdir()
        (self.root/"updates/artifacts.json").write_text(encode(artifacts))
        robust = dict(cargo=cargo, libraries=libs)
        c.releases(self.root, robust)
        with self.assertRaisesRegex(ValueError, "libraries"):
            c.releases(self.root, dict(robust, libraries=dict(libs, stm="d"*64)))
        for suite in ("active", "recheck"):
            path = suite+"/stamp-mutex/"+name
            self.write(path, dict(header=dict(header, suite=suite, release="e"*64)))
            with self.assertRaisesRegex(ValueError, f"STAMP release {suite}"):
                c.releases(self.root, robust)
            self.write(path, dict(header=dict(header, suite=suite)))
        artifacts[name]["short"] = binary
        (self.root/"updates/artifacts.json").write_text(encode(artifacts))
        with self.assertRaisesRegex(ValueError, "updates release"):
            c.releases(self.root, robust)

    def test_exact_boundaries_and_bad_values(self):
        row = dict(speed=".97", p99="1.05", success="-.01", limit=".01")
        self.assertTrue(all(c.guardrails(row).values()))
        for field, value in zip(c.METRICS, (".969999999999999999", "1.05001", "-.01001", ".01001")):
            result = c.guardrails(dict(row, **{field: value}))
            self.assertEqual([k for k, ok in result.items() if not ok], [field+"_ok"])
        for field, value in zip(c.METRICS, ("0", "NaN", "Infinity", "-1.1")):
            with self.assertRaises(ValueError):
                c.guardrails(dict(row, **{field: value}))

    def test_complete_grid_and_status(self):
        conditions, comparisons = [], []
        for i, (app, variant, workers) in enumerate(c.ACTIVE):
            case = dict(suite="stamp", app=app, variant=variant, workers=workers)
            conditions.append(dict(case, status=("eligible", "excluded", "hold")[i%3],
                                   qualifying="ordered" if not i%3 else ""))
            for layout, (left, right) in product(c.LAYOUTS, combinations(c.ARMS, 2)):
                comparisons.append(dict(case, layout=layout, left=left, right=right, n=12,
                                        speed=.97, p99=1, success=0, limit=.02 if right == "pair-ro" else 0))
        (self.root/"conditions.csv").write_bytes(c.tables.csv_bytes(conditions))

        def report(rows):
            (self.root/"comparisons.csv").write_bytes(c.tables.csv_bytes(rows))
            return list(csv.DictReader(c.decision(self.root).decode().splitlines()))

        result = report(comparisons)
        self.assertEqual(len(result), 66)
        self.assertEqual({r["status"] for r in result}, {"eligible", "excluded", "hold"})
        for row in result:
            self.assertEqual(row["left"], "ordered")
            self.assertEqual(row["within_bounds"], str(row["right"] == "matched-ro"))
        for rows in (comparisons[:-1], comparisons + comparisons[:1],
                     [dict(comparisons[0], n=11), *comparisons[1:]]):
            with self.assertRaises(ValueError):
                report(rows)

        def selected(rows):
            return [r for r in rows if (r["app"], r["variant"], r["workers"]) in c.RECHECK]

        (self.root/"conditions.csv").write_bytes(c.tables.csv_bytes(selected(conditions)))
        (self.root/"comparisons.csv").write_bytes(c.tables.csv_bytes(selected(comparisons)))
        with self.assertRaisesRegex(ValueError, "conditions"):
            c.decision(self.root)
        repeat = list(csv.DictReader(c.decision(self.root, c.RECHECK).decode().splitlines()))
        self.assertEqual(len(repeat), 12)
        self.assertEqual({(r["app"], r["variant"], r["workers"]) for r in repeat},
                         {("labyrinth", "1", "7"), ("vacation", "0", "7")})

    def test_custom_data_root_for_both_decision_tables(self):
        data = self.root/"runs"
        for suite, cases in (("active", c.ACTIVE), ("recheck", c.RECHECK)):
            args = ["--data", str(data)]
            if suite == "recheck":
                args.append("--recheck")
            out = self.root/f"{suite}.csv"
            saved = (data if suite == "active" else data/"recheck")/"decision.csv"
            saved.parent.mkdir(parents=True, exist_ok=True)
            with (self.subTest(suite=suite), patch("builtins.print"),
                  patch.object(c, "repeats") as repeats, patch.object(c, "releases") as releases,
                  patch.object(c, "decision", return_value=suite.encode()) as decision):
                c.main([*args, "--out", str(out)])
                self.assertEqual(out.read_bytes(), suite.encode())
                out.rename(saved)
                c.main(args)
                self.assertEqual(repeats.call_args_list, [call(data)]*2)
                self.assertEqual(releases.call_args_list, [call(data, repeats.return_value)]*2)
                self.assertEqual(decision.call_args_list, [call(data/suite/"eligibility", cases)]*2)
                saved.write_bytes(b"stale")
                with self.assertRaisesRegex(ValueError, "different decision table"):
                    c.main(args)
