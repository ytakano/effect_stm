"""G3 engine integration, topology checks, rejection and statistics tests."""

from collections import Counter
import json
from pathlib import Path
import tempfile
import unittest

import check
import kasim
import modsim
from models import Model
import rates


class G3Test(unittest.TestCase):
    def test_g1_initial_hashes(self):
        # Independently serialized by graph-eval using little-endian u32 words.
        expected = {
            ("social", "ring"): "828c1044dacfcefe2b99d25674220f5bcaf4dfad5f5957c109b90a00aa679c5d",
            ("chain", "one"): "f95001c93d504fd621580efe717a42216b056632694f6d4092b753b16ee93b4e",
            ("branch", "many"): "54b4dbacd97623102041caed33b6f764b5aba084bcfd22b8577c24b701910fff",
        }
        for (case, shape), digest in expected.items():
            self.assertEqual(Model(case, 64, shape).input_hash, digest)

    def test_multiplicity(self):
        tables = list(rates.cases())
        self.assertEqual([t["total"] for t in tables],
                         ["7/12", "3/2", "8/3", "5/2", "4", "4", "32", "32", "0"])

    def test_one_event_and_observation(self):
        for engine in (modsim, kasim):
            for case in ("social", "chain", "branch"):
                small = Model(case, 3 if case == "social" else 4, "small", int(case == "social"))
                event = engine.simulate(small, 19)
                self.assertEqual(event, engine.simulate(small, 19))
                self.assertIn(event["kind"], check.THEORY[case][:2])
            row = engine.simulate(Model("chain", 64, "many"), 19, True)
            self.assertEqual([x["time"] for x in row["observations"]], [1, 10, 100])
            for x in row["observations"]:
                self.assertEqual(sum(x["sizes"]) + x["free"], 64)
                self.assertEqual(x["depth"] + 1, max(x["sizes"]))

    def test_cutoff_and_unsupported_model(self):
        m = Model("chain", 4, "small")
        sim = modsim.build(m)
        sim.simulate(time=0.0)
        self.assertEqual(len(sim.trace), 0)
        with self.assertRaisesRegex(ValueError, "snapshot time"):
            kasim.decode(m, '%def: "T0" "101.0"', 100)
        dynamic = Model("social", 64, "ring", 1)
        for engine in (modsim, kasim):
            with self.assertRaises(ValueError):
                engine.simulate(dynamic, 11)

    def test_invalid_forest(self):
        m = Model("chain", 4, "small")
        for links in [[(0, 0, 1), (0, 0, 2)], [(0, 0, 1), (1, 0, 0)], [(0, 1, 1)], []]:
            with self.assertRaises(ValueError):
                m.forest([(1, ["root", "tree", "tree"], links), (1, ["free"], [])])
        with self.assertRaisesRegex(ValueError, "dangling bond"):
            list(kasim.decode_forest("%init: 1 /*1 agents*/ A(state{root}[.] up[.] l[1])", 1))

    def test_exact_and_cdf(self):
        self.assertEqual(check.exact(0, 10, .05)[0], 0)
        self.assertEqual(check.exact(10, 10, .05)[1], 1)
        self.assertAlmostEqual(check.exact(0, 10, .05)[1], 1 - .025**.1)
        self.assertEqual(check.verdict(.19, .25, .2, .05), "pass")
        self.assertEqual(check.verdict(.19, .26, .2, .05), "inconclusive")
        self.assertEqual(check.verdict(.26, .27, .2, .05), "mismatch")
        self.assertEqual(check.cdf_difference(Counter([1, 2]), Counter([2, 2])), .5)
        with self.assertRaises(ValueError):
            check.cdf_difference(Counter([1]), Counter())

    def test_wrong_seed_method_and_missing_block(self):
        job = dict(id=0, method="mod", input_hash="x", case="social", size=3,
                   shape="small", samples=check.BLOCK, seed=21)
        with self.assertRaisesRegex(ValueError, "seed"):
            check.validate_sample(job, dict(seed=22), 21)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "checks/blocks"
            path.mkdir(parents=True)
            with self.assertRaisesRegex(ValueError, "missing"):
                list(check.samples(Path(tmp), {"jobs": [job]}))
            (path / "00-0000.json").write_text(json.dumps(dict(group=0, method="kasim")))
            with self.assertRaisesRegex(ValueError, "mismatched"):
                list(check.samples(Path(tmp), {"jobs": [job]}))
