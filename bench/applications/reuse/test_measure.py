"""Exercise the live schedule and offline checker with mock probe processes."""

from collections import Counter
import csv
from hashlib import sha256
from itertools import pairwise, permutations
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from . import measure
else:
    import measure

probe = measure.probe


class MeasurementTests(unittest.TestCase):
    def test_balance(self):
        variants = ("ordered", "always", "capacity", "prefix", "control")
        orders = measure.orders()
        self.assertEqual(orders[0], ("ordered", "always", "control", "capacity", "prefix"))
        self.assertEqual(len(orders), 10)
        for order in orders:
            self.assertCountEqual(order, variants)
        for position in zip(*orders, strict=True):
            self.assertEqual(Counter(position), dict.fromkeys(variants, 2))
        pairs = Counter(p for order in orders for p in pairwise(order))
        self.assertEqual(pairs, dict.fromkeys(permutations(variants, 2), 2))

    def run_mock(self, output):
        ref = json.loads(probe.REFERENCE.read_bytes())
        build = dict(sources=probe.sources(), features=probe.FEATURES, seed=None)
        record = dict(inputs=ref["inputs"], inputs_sha256=ref["inputs_sha256"],
                      prefix=dict.fromkeys(ref["inputs"], dict(rereads=0, saved=0)),
                      build=build, build_sha256=sha256(measure.encode(build)).hexdigest())
        calls = Counter()

        def invoke(command):
            program, variant = command[0].name.split("-")
            diag = "diag" in command
            index = calls[tuple(command)]
            calls[tuple(command)] += 1
            reused = variant in ("capacity", "always")
            common = dict(ordered=True, reread=variant == "always", reuse_min=16,
                          reuse_mode=variant if variant in ("prefix", "capacity") else "off")
            if program == "replay":
                trace = ref["inputs"][command[1].stem]
                row = dict(common, mode="normal", pick=False, compact=False, rounds=int(command[-1]),
                           checksum=trace["checksum"], transactions=trace["transactions"])
                if diag:
                    row.update(dict.fromkeys(probe.COUNTERS, 0))
                    row.update({k: trace[k] for k in probe.trials.COMMON})
                    row.update(slot=row["slot_hits"], rereads=row["slot_hits"] if reused else 0,
                               revalidate=trace["revalidate"] - (trace["saved"] if reused else 0))
                    row["scanned_entries"] = row["slot"] + row["revalidate"] + row["finalize"]
                    row["revalidate_calls"] = row["slot_first"] + row["slot_hits"] - row["rereads"]
                else:
                    row["elapsed_ns"] = 101 * row["rounds"]
                return json.dumps(row).encode()

            rows = []
            for case, (n, p, cap, count) in probe.CASES.items():
                requests = 1 if diag else count
                row = dict(common, case=case, n=n, period=p, read_cap=cap, requests=requests,
                           checksum=requests)
                if diag:
                    row.update(dict.fromkeys(probe.COUNTERS, 0))
                    hits = n - p
                    rereads = hits if variant == "always" else 0
                    scans = p * (p - 1) // 2 + p * (hits - rereads)
                    slot = 10 if hits else 0
                    row.update(slot_first=p, slot_hits=hits, slot=slot, rereads=rereads,
                               revalidate=scans, revalidate_calls=n - rereads,
                               scanned_entries=slot + scans)
                else:
                    times = dict(ordered=(100, 180, 200), always=(50, 100, 200),
                                 capacity=(70, 220, 320), prefix=(100, 250, 200))
                    block = index // 2 if variant == "ordered" else index
                    ns = times[variant][0 if block < 3 else 1 if block < 7 else 2]
                    row["elapsed_ns"] = ns * requests
                rows.append(json.dumps(row))
            return "\n".join(rows).encode()

        with (patch.object(probe, "preflight", side_effect=lambda *_: record.copy()),
              patch.object(probe, "prefix_counts", return_value=(0, 0)),
              patch.object(probe.subprocess, "check_output", side_effect=invoke),
              patch.object(measure.os, "sched_getaffinity", return_value={10})):
            measure.run(Path("build"), Path("inputs"), output)
        self.assertEqual(calls[Path("build/probe-ordered"), "time"], 20)
        self.assertEqual(calls[Path("build/probe-capacity"), "diag"], 1)
        self.assertEqual(sum(calls.values()), 3 * 5 * 11)

    def test_paired_medians_and_offline_checks(self):
        cases = {k: probe.CASES[k] for k in ("unique-8", "cycle-8")}
        with (TemporaryDirectory() as tmp, patch.object(probe, "CASES", cases),
              patch.object(probe, "CONDITIONS", probe.CONDITIONS[:2])):
            output = Path(tmp) / "new"
            self.run_mock(output)
            with (output / "medians.csv").open() as stream:
                rows = list(csv.DictReader(stream))
            self.assertEqual(len(rows), 4 * 5)
            for row in rows:
                if row["mapping"] != "synthetic":
                    self.assertEqual(float(row["ns"]), 101)
                elif row["variant"] == "prefix":
                    # The ratio of the two medians would be 180 / 200.
                    self.assertEqual(float(row["ns"]), 200)
                    self.assertEqual(float(row["speed"]), 1)
                    self.assertEqual(float(row["always_speed"]), 0.5)
                    self.assertEqual(float(row["capacity_speed"]), 0.88)
                    self.assertEqual(int(row["capacity_wins"]), 3)
            for table, key in (("diagnostics", "rereads"), ("blocks", "checksum"),
                               ("blocks", "order"), ("blocks", "elapsed_ns"),
                               ("blocks", "ordered"), ("medians", "wins")):
                with self.subTest(table=table, key=key):
                    self.corrupt(output, table, key)

    def corrupt(self, output, table, key):
        # Even a new file hash cannot substitute for checking the observed values.
        path, manifest = output / f"{table}.csv", output / "provenance.json"
        old, provenance = path.read_bytes(), manifest.read_bytes()
        rows = list(csv.DictReader(old.decode().splitlines()))
        rows[0][key] = "False" if key == "ordered" else "0" if key == "elapsed_ns" else "999"
        path.write_bytes(measure.render(path.name, rows))
        record = json.loads(provenance)
        record["tables"][path.name] = probe.digest(path)
        del record["checksum"]
        record["checksum"] = sha256(measure.encode(record)).hexdigest()
        manifest.write_bytes(measure.encode(record))
        with self.assertRaises(ValueError):
            measure.check(output)
        path.write_bytes(old)
        manifest.write_bytes(provenance)

    def test_control_and_cpu(self):
        with self.assertRaisesRegex(ValueError, "control"):
            measure.compare("x", "synthetic", {"ordered": {}, "control": {"slot": 1}}, {})
        with patch.object(measure.os, "sched_getaffinity", return_value={0, 1}):
            with self.assertRaisesRegex(ValueError, "one CPU"):
                measure.run(None, None, None)


if __name__ == "__main__":
    unittest.main()
