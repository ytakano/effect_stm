"""Exercise the short relink comparison with mock workers and a private lock."""
from collections import Counter
import csv
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from . import short_layout as s
else:
    import short_layout as s

from bench.applications.optimization import paired
from bench.stamp import runner, schedule


class Layout(unittest.TestCase):
    def test_orders(self):
        positions, neighbors = Counter(), Counter()
        for layout, case, _, order in s.schedule():
            positions.update((layout, case, v, i) for i, v in enumerate(order))
            neighbors.update((layout, case, a, b) for a, b in zip(order, order[1:]))
        for counts in (positions, neighbors):
            self.assertEqual(set(counts.values()), {4})
        self.assertEqual((len(positions), len(neighbors)), (192, 144))

    def test_mock_run_and_replay(self):
        root = Path(self.enterContext(TemporaryDirectory()))
        for layout in s.LAYOUTS:
            for variant in s.VARIANTS[:-1]:
                path = root / layout / "bin" / variant
                path.mkdir(parents=True)
                (path / "ss_search").write_text(variant + ("normal" if layout == "original" else layout))
        output = root / "output"
        self.enterContext(patch.dict(s.os.environ, REUSE_ROOT=str(root)))
        self.enterContext(patch.object(runner, "MEASUREMENT_LOCK", root / "private"))
        self.enterContext(patch.object(s.os, "sched_getaffinity", return_value={0}))
        self.enterContext(patch.object(paired, "environment", return_value=dict(ok=True, errors=[], clocksource="hpet")))
        if not hasattr(schedule, "REUSE"):
            self.enterContext(patch.object(schedule, "REUSE", {"matched": ("ordered", "matched")}, create=True))
            self.enterContext(patch.object(paired, "check_options"))
        verify = self.enterContext(patch.object(paired, "verify_clocks"))
        calls = 0

        def short(folder, plan, i, fd):
            nonlocal calls
            self.assertEqual(runner.PASS_FDS, (fd,))
            calls += 1
            job = plan["jobs"][i]
            work, variant = job["spec"]["work"], job["variant"]
            start = calls * 1000
            mode = "off" if variant == "ordered" else variant
            ns = {"ordered": 100, "phase": 80, "matched": 120}[variant]
            worker = dict(cpu=2, done=200000, conflicts=0, attempts=200000, start=start, end=start+ns)
            values = list(range(1024)) if work == "read8" else [200000]+[0]*1023
            data = dict(records=[worker], engine="ss-stm-64", work=work, workers=1, latency=False,
                        elapsed_ns=ns, calls=200000, done=200000, final_values=values, p99_ns=None,
                        ordered=True, position=True, selective=False, prefetch=False, reread=False,
                        index="none", reuse=mode, build_reuse=mode, reuse_min=16, effective_ordered=True,
                        effective_reread=False)
            return dict(job=job, id=f'{plan["checksum"]}:{i}', start=start, end=start+ns, data=data,
                        code=int(calls == 1), error="Error: uncheckable: clock" if calls == 1 else "")

        with patch.object(paired, "short", side_effect=short):
            s.run(root, output)
        self.assertEqual((calls, verify.call_count), (772, 4))
        builds = s.decode((output / "provenance.json").read_bytes())["binaries"]
        builds["layout17"]["ordered"] = builds["normal"]["ordered"]
        with self.assertRaisesRegex(ValueError, "duplicate layout"):
            s.check_builds(builds)
        with (output / "medians.csv").open() as stream:
            rows = list(csv.DictReader(stream))
        self.assertEqual(len(rows), 48)
        ratios = {(r["left"], r["right"]): (float(r["speed"]), int(r["wins"])) for r in rows}
        self.assertEqual(ratios, dict(zip(s.PAIRS, [(1, 0), (1.25, 16), (5/6, 0), (2/3, 0)], strict=True)))
        raw = output / "raw.jsonl"
        with raw.open("a") as stream:
            stream.write("changed")
        with self.assertRaises(ValueError):
            s.check(output)
        raw.unlink()
        s.check(output)
        csv_path = output / "blocks.csv"
        csv_path.write_bytes(csv_path.read_bytes().replace(b"control", b"ordered", 1))
        with self.assertRaises(ValueError):
            s.check(output)


if __name__ == "__main__":
    unittest.main()
