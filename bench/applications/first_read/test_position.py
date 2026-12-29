"""Balance, paired timing and replay of the read-function placement experiment."""
from collections import Counter, defaultdict
import csv
import gzip
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from . import position, series, test_series


class Position(unittest.TestCase):
    def test_balance(self):
        jobs = list(position.jobs())
        self.assertEqual(len(jobs), 13*32)
        places, first = defaultdict(list), Counter()
        for block in range(13):
            seen = set()
            group = jobs[32*block:32*(block+1)]
            for index, (left, right) in enumerate(zip(group[::2], group[1::2])):
                self.assertEqual(left["block"], block)
                self.assertEqual(left["mode"], "time" if block else "diag")
                self.assertEqual({left["arm"], right["arm"]}, {"ordered", "bound"})
                self.assertEqual(left, dict(right, arm=left["arm"]))
                pair = left["ordered_offset"], left["bound_offset"]
                seen.add(pair)
                if block:
                    places[pair].append(index+1)
                    first[pair, left["arm"]] += 1
            self.assertEqual(seen, {(a, b) for a in range(0, 64, 16) for b in range(0, 64, 16)})
        for pair, ranks in places.items():
            self.assertEqual(len(set(ranks)), 12)
            self.assertEqual(sum(ranks), 102)
            self.assertEqual(first[pair, "ordered"], 6)
        for axis in (0, 1):
            self.assertEqual(sorted(Counter(k[axis] for k, v in places.items() if 1 in v).values()), [3]*4)

    def test_paired_report(self):
        # Use the full diagnostic and timed schemas when run in the prepared tree.
        if "bound" in series.ARMS:
            rows = {(arm, mode): make(arm) for arm in position.ARMS
                    for mode, make in (("time", test_series.timed), ("diag", test_series.diagnostic))}
        else:
            cases = [(f"log-{k}-{n}",) for n in (4, 64) for k in ("first", "middle", "last", "cycle", "miss")]
            self.enterContext(patch.object(series, "LOG_CASES", cases, create=True))
            self.enterContext(patch.object(position, "check_stage"))
            self.enterContext(patch.object(series, "check"))
            rows = {(arm, mode): [dict(case=name, requests=1000) for name, in cases]
                    for arm in position.ARMS for mode in ("time", "diag")}
        samples = []
        for i, job in enumerate(position.jobs()):
            arm, block = job["arm"], job["block"]
            data = rows[arm, job["mode"]]
            if block:
                ns = 1000 * (block**2 + job["ordered_offset"] if arm == "ordered" else block + job["bound_offset"])
                a, b = job["ordered_offset"], job["bound_offset"]
                special = 1000 * (200 - 2*a + b if arm == "ordered" else 200 + a - 2*b)
                data = [dict(row, elapsed_ns=special if row.get("case") == "log-first-4" else ns) for row in data]
            samples.append(dict(job=job, rows=data, start=i*10**7, end=(i+1)*10**7))
        tables = position.report(samples)
        comparisons, blocks = (list(csv.DictReader(tables[name].decode().splitlines()))
                               for name in ("comparisons.csv", "blocks.csv"))
        self.assertEqual((len(comparisons), len(blocks)), (160, 1920))
        primary = next(row for row in comparisons if row["case"] == "log-last-64"
                       and row["ordered_offset"] == row["bound_offset"] == "0")
        self.assertEqual([float(primary[k]) for k in ("speed", "speed_low", "speed_high", "speed_wins",
                                                     "ordered_ns", "bound_ns")], [6.5, 3, 10, 11, 42.5, 6.5])
        contrasts = list(csv.DictReader(tables["contrasts.csv"].decode().splitlines()))
        keys = ("case", "moved", "measured", "fixed_offset", "offset")
        self.assertEqual(len(contrasts), 480)
        self.assertEqual(len({tuple(row[k] for k in keys) for row in contrasts}), 480)
        for row in contrasts:
            fixed, shift = int(row["fixed_offset"]), int(row["offset"])
            self.assertIn(shift, (16, 32, 48))
            self.assertEqual(row["n"], "12")
            moved = row["moved"] == row["measured"]
            if row["case"] == "log-first-4":
                baseline = 200 + fixed if moved else 200 - 2*fixed
                expected = baseline / (baseline - 2*shift if moved else baseline + shift)
                self.assertEqual(float(row["speed"]), expected)
                self.assertEqual(int(row["speed_wins"]), 12 if moved else 0)
            elif moved:
                power = 2 if row["moved"] == "ordered" else 1
                self.assertEqual(float(row["speed_low"]), 3**power / (3**power + shift))
                self.assertEqual(float(row["speed_high"]), 10**power / (10**power + shift))
            else:
                self.assertEqual(float(row["speed"]), 1)
        for row in blocks:
            if row["case"] == "log-first-4":
                continue
            self.assertEqual(float(row["ordered_ns"]), int(row["block"])**2 + int(row["ordered_offset"]))
            self.assertEqual(float(row["bound_ns"]), int(row["block"]) + int(row["bound_offset"]))
        for invalid in (samples[1:], [samples[0], *samples], [dict(samples[0], end=0), *samples[1:]],
                        [samples[0], dict(samples[1], start=1), *samples[2:]],
                        [*samples[:32], dict(samples[32], end=samples[32]["start"]+1), *samples[33:]]):
            with self.assertRaises(ValueError):
                position.report(invalid)

    def test_portable_replay(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        out = root/"record"
        env = dict(ok=True, errors=[], product="HX90", boot="private-boot", kernel="6.1", affinity=[0],
                   clocksource="hpet", isolated=series.hx90.WORKERS, smt_active="0", policies={"6": series.hx90.TARGET})
        self.enterContext(patch.object(position, "check_stage"))
        link = self.enterContext(patch(__package__+".position_link", create=True))
        release = position.seal({"source": "a"*64})
        link.identity.return_value = {"release": release}
        reports = {"comparisons.csv": b"A", "blocks.csv": b"B", "contrasts.csv": b"C"}
        self.enterContext(patch.object(position, "report", return_value=reports))
        with patch.object(series, "environment", return_value=env), patch.object(position, "jobs", return_value=[]), \
                patch.object(position.os, "sched_getaffinity", return_value={0}):
            position.collect(root, out)
        position.verify(out, root)
        (out/"machine.gz").rename(root/"private.gz")
        position.verify(out)
        with self.assertRaises(FileNotFoundError):
            position.verify(out, root)
        original, repeat = root/"original", root/"repeat"
        for path in (original, repeat):
            path.mkdir()
            payload = position.encode(position.seal(dict(build=release))).encode()
            (path/"samples.json.gz").write_bytes(gzip.compress(payload))
        argv = ["position", "verify", str(out), "--series", str(original), "--series", str(repeat)]
        with patch("sys.argv", argv):
            position.main()
            other = position.seal({"source": "b"*64})
            payload = position.encode(position.seal(dict(build=other))).encode()
            (repeat/"samples.json.gz").write_bytes(gzip.compress(payload))
            with self.assertRaisesRegex(ValueError, "wrong series release"):
                position.main()
            (repeat/"samples.json.gz").write_bytes(gzip.compress(b'{"build":{}}'))
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                position.main()
        for name in reports:
            body = (out/name).read_bytes()
            (out/name).write_bytes(b"altered")
            with self.assertRaisesRegex(ValueError, "different"):
                position.verify(out)
            (out/name).write_bytes(body)
