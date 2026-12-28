"""Simulate the linker and workers, retaining real receipts, replay and summaries."""
from pathlib import Path
from unittest import TestCase, main

from bench.applications.records import encode

if __package__:
    from . import layout as lab, test_range_results as original
else:
    import layout as lab, test_range_results as original


class Layout(TestCase):
    def setUp(self):
        original.Range.setUp(self)
        original.Range.command(self, "probe")

    def simulate(self, args, **kwargs):
        if args[0] == "taskset" and args[3] == "rustc":
            self.assertEqual(kwargs["pass_fds"], lab.runner.PASS_FDS)
            self.assertTrue(kwargs["pass_fds"])
            output = Path(args[-1])
            variant = output.name
            self.assertEqual(args[2], str(lab.base.CPUS[variant]))
            seed = int(output.parents[1].name.split("-")[1])
            self.assertEqual(args[-5:-3], ["-C", f"link-arg=-Wl,--shuffle-sections=.text.*={seed}"])
            old = lab.weak.executable(self.root, variant).with_suffix(".json")
            self.assertEqual(args[3:-5]+args[-3:-1], lab.decode(old.read_bytes())["command"][:-1])
            output.write_text(str(seed)+variant)
            self.jobs.append((variant, seed))
            return
        return original.Range.simulate(self, args, **kwargs)

    def command(self, *args):
        lab.main(list(map(str, [self.root, *args])))

    def test_all_seeds_and_archived_replay(self):
        self.command("build")
        self.assertCountEqual(self.jobs, [(v, seed) for v in lab.weak.VARIANTS for seed in range(1, 6)])
        self.command("collect")
        with self.assertRaisesRegex(ValueError, "existing layout comparison"):
            self.command("collect")
        Path("target").rename("excluded")
        self.command("export", self.out)
        meta = lab.unseal(lab.decode((self.out/"provenance.json").read_bytes()))
        self.assertEqual(len(meta["receipts"]), 20)
        self.assertEqual(meta["drivers"]["layout.md"], lab.file_hash(lab.base.HERE/"layout.md"))
        for table, size in (("summary", 64), ("patterns", 320), ("pairs", 1920),
                            ("diagnostics", 640), ("builds", 20)):
            path = self.out/(table+".csv")
            self.assertEqual(len(lab.base.rows(path)), size)
            self.assertEqual(meta["tables"][path.name], lab.file_hash(path))
        data = lab.base.rows(self.out/"summary.csv")
        self.assertEqual({row["all_faster"] for row in data}, {"True", "False"})
        path = lab.folder(self.root, 1)/"weak/ordered-vs-range"
        other = lab.folder(self.root, 2)/"weak/ordered-vs-range"
        (path/"complete.json").write_bytes((other/"complete.json").read_bytes())
        with self.assertRaisesRegex(ValueError, "binding"):
            self.command("export", self.folder/"bad")

    def test_changed_executable_and_diagnostics_fail_before_collection(self):
        self.command("build")
        exe = lab.executable(self.root, 2, "adaptive")
        original_bytes = exe.read_bytes()
        exe.write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "changed layout build"):
            self.command("collect")
        exe.write_bytes(original_bytes)
        path = exe.with_suffix(".json")
        record = lab.unseal(lab.decode(path.read_bytes()))
        record["diagnostics"][0]["pending"] += 1
        path.write_text(encode(lab.seal(record)))
        with self.assertRaisesRegex(ValueError, "changed layout build"):
            self.command("collect")
        self.assertFalse((lab.folder(self.root, 1)/"weak").exists())

    def test_linker_diagnostic_must_match_original_and_missing_seed_fails(self):
        with lab.runner.measurement_lock():
            probe = lab.base.check_probe(self.root)
            probe["diagnostics"]["ordered"] = "wrong"
            with self.assertRaisesRegex(ValueError, "changed diagnostics"):
                lab.link(self.root, 1, "ordered", probe)
        self.assertFalse(lab.executable(self.root, 1, "ordered").with_suffix(".json").exists())
        cases = [dict(comparison=f"{left}-vs-{right}", left=left, right=right, case=case,
                      n=n, stop=stop, seed=seed, speed=speed)
                 for left, right in lab.weak.COMPARISONS for case, n, stop in lab.weak.CASES
                 for seed, speed in enumerate((1.2, 1.1, 0.9, 1.3, 1.0), 1)]
        row = next(lab.summary(cases))
        self.assertEqual((row["speed_min"], row["speed_median"], row["speed_max"]), (0.9, 1.1, 1.3))
        self.assertFalse(row["all_faster"])
        with self.assertRaisesRegex(ValueError, "missing or duplicate"):
            list(lab.summary(cases[1:]))


if __name__ == "__main__":
    main()
