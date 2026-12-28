"""Use checked-in STAMP sources and simulated transaction rows only."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from bench.applications.records import decode, encode, file_hash, seal, unseal

if __package__:
    from . import transactions as t
else:
    import transactions as t


class Transactions(unittest.TestCase):
    def test_both_modules_are_verbatim(self):
        generated = t.render()
        self.assertEqual(generated.count("stm::stm_module!"), 2)
        self.assertNotIn("INSERT", generated)
        for app in t.CONSTANTS:
            text = (t.STAMP/(app+".rs")).read_text()
            dsl = text[text.index("stm::stm_module!"):].split("\n}\n", 1)[0]+"\n}"
            self.assertIn(dsl, generated)
        self.assertIn("const BUDGET: u32 = tx::reserve::K;", generated)
        self.assertIn("const BUDGET: u32 = 256;", generated)

    def test_model_and_invalid_traces(self):
        for side in (*t.run.BUILD_CPUS, "ordered-aa"):
            rows = [t.expected(case, side, True) for case in t.CASES]
            t.driver().check(rows, side, True)
            selected = side in ("static", "adaptive")
            self.assertEqual([r["prefetched"] for r in rows], [8, 17, 0] if selected else [0, 0, 0])
            self.assertEqual([r["revalidate"] for r in rows], [0, 0, 0] if selected else [28, 136, 0])
            self.assertEqual([r["checksum"] for r in rows], [sum(range(209, 217)), sum(range(2715, 2732)), 3])
            self.assertEqual([len(r["cells"]) for r in rows], [3248, 2731, 2731])
            for key in ("cas_attempts", "loop_prepared", "checksum", "revalidate"):
                with self.assertRaises(ValueError):
                    t.driver().check([dict(rows[0], **{key: rows[0][key]+1}), *rows[1:]], side, True)
        rows = [dict(t.expected(case, "ordered", False), elapsed_ns=1) for case in t.CASES]
        self.assertEqual(rows[-1]["checksum"], 6*(512*512//3)+1)
        t.driver().check(rows, "ordered-aa", False)
        with self.assertRaises(ValueError):
            t.driver().check([dict(rows[0], elapsed_ns=0), *rows[1:]], "ordered", False)
        rows[1]["cells"][-1] = 0
        with self.assertRaises(ValueError):
            t.driver().check(rows, "ordered", False)

    def test_aa_and_new_recheck_export(self):
        base = Path(self.enterContext(TemporaryDirectory()))
        root, out = base/"release", base/"table"
        root.mkdir()
        t.save(root/"source.json", seal(dict(origin=dict(sources={"fixture": "source"}))))
        t.save(root/"preflight.json", {})
        module = t.builder(root)
        module.PROBE.parent.mkdir()
        module.PROBE.write_text(t.render())
        for name in t.run.BUILD_CPUS:
            path = root/"bin"/name/"build.json"
            path.parent.mkdir(parents=True)
            t.save(path, seal(dict(source=file_hash(root/"source.json"), variant=name,
                                   features=["stm-backends/ss-"+name])))
            exe = t.executable(root, name)
            exe.write_text(name)
            t.save(exe.with_suffix(".json"), seal(dict(**module.release(root, name), executable=file_hash(exe))))
        self.assertEqual(t.executable(root, "ordered"), t.executable(root, "ordered-aa"))
        self.enterContext(patch.object(t, "CASES", [("load", 1, 3)]))
        self.enterContext(patch.object(t.runner, "MEASUREMENT_LOCK", base/"lock"))
        self.enterContext(patch.object(t.prepare, "verify"))
        self.enterContext(patch.object(t.run, "check_preflight"))
        self.enterContext(patch.object(t.shared, "sources", return_value={"fixture": "source"}))
        self.enterContext(patch.object(t.evidence, "text_bytes", return_value=1))
        self.enterContext(patch.object(t.challenge.base.os, "sched_getaffinity", return_value={0}))
        self.enterContext(patch.object(t.challenge.base.controls, "environment",
                                       return_value=dict(ok=True, errors=[], clocksource="hpet")))
        self.enterContext(patch("builtins.print"))

        def simulate(cmd, *, stdout, pass_fds, **kwargs):
            self.assertEqual(cmd[:3], ["taskset", "-c", "2"])
            self.assertTrue(pass_fds)
            diag = cmd[-1] == "diag"
            row = t.expected(t.CASES[0], cmd[3].name, diag)
            if not diag:
                row["elapsed_ns"] = 20 if cmd[3].name == "ordered" else 10
            stdout.write((encode(row)+"\n").encode())

        self.enterContext(patch.object(t.subprocess, "run", simulate))
        t.main([str(root), "collect"])
        with self.assertRaisesRegex(ValueError, "incomplete"):
            t.main([str(root), "export", str(out)])
        t.main([str(root), "collect", "--repeat"])
        t.main([str(root), "export", str(out)])
        data = t.rows(out/"transactions.csv")
        self.assertEqual([float(r["speed"]) for r in data], [1, 2, 2, 1]*2)
        self.assertEqual([r["right"] for r in data[:2]], ["ordered", "static"])
        self.assertEqual((data[0]["speed_low"], data[4]["speed_high"]), ("", "1.0"))
        self.assertEqual(len(t.rows(out/"pairs.csv")), 72)
        self.assertEqual(len(t.rows(out/"diagnostics.csv")), 16)
        meta = unseal(decode((out/"provenance.json").read_bytes()))
        self.assertEqual(meta["tables"]["transactions.csv"], file_hash(out/"transactions.csv"))
        path = root/"transactions/ordered-aa"
        with self.assertRaisesRegex(ValueError, "phase"):
            t.verify(root, path, 12)
        module.PROBE.write_text("modified")
        with self.assertRaisesRegex(ValueError, "generated"):
            t.verify(root, path, 6)


if __name__ == "__main__":
    unittest.main()
