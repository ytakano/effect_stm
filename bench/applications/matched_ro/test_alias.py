"""Offline replay of the fixed-store alias experiment."""
from collections import defaultdict
import csv
from itertools import combinations
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from ..first_read.test_pmu import BARRIERS, CSV
from ..records import decode, encode, file_hash, seal, unseal
from . import alias


def sample(i, job):
    dst = job["dst"]
    values = [0]*65
    values[dst] = 1 if dst else 200_000
    timed = job["mode"] == "time"
    ns = 1_000_000 if job["arm"] == "pair-ro" else 2_000_000
    data = dict(arm=job["arm"], src=0, dst=dst, commits=200_000, attempts=200_000, conflicts=0,
                sum=200_000 if dst else 20_000_100_000, values=values, elapsed_ns=ns if timed else 0)
    raw = dict(data=data, error="" if timed else BARRIERS, perf="" if timed else CSV)
    return dict(job=job, raw=raw, start=i*3_000_000, end=(i+1)*3_000_000)


class Alias(unittest.TestCase):
    def test_balanced_order_and_paired_ratios(self):
        orders = defaultdict(lambda: defaultdict(list))
        samples = []
        for i, job in enumerate(alias.jobs()):
            key = job["layout"], job["dst"], job["mode"]
            orders[key][job["block"]].append(job["arm"])
            samples.append(sample(i, job))
        self.assertEqual(len(orders), 18)
        for blocks in orders.values():
            self.assertEqual(len(blocks), 12)
            for a, b in combinations(alias.ARMS, 2):
                self.assertEqual(sum(order.index(a) < order.index(b) for order in blocks.values()), 6)
        rows = list(csv.DictReader(alias.report(samples).decode().splitlines()))
        self.assertEqual(len(rows), 324)
        for row in rows:
            if row["metric"] == "rate" and row["right"] == "pair-ro":
                self.assertEqual(float(row["ratio"]), 2)
                self.assertEqual(int(row["wins"]), 12)
            if row["metric"] == "cache-misses":
                self.assertEqual(row["ratio"], "")
        for bad in [samples[1:], samples + samples[:1], list(reversed(samples))]:
            with self.assertRaises(ValueError):
                alias.report(bad)

    def test_reject_wrong_state_or_barriers(self):
        job = next(j for j in alias.jobs() if j["dst"] == 64 and j["mode"] == "pmu")
        raw = sample(0, job)["raw"]
        for change in [dict(sum=20_000_100_000), dict(commits=199_999), dict(attempts=200_001),
                       dict(values=[1]+[0]*63+[1]), dict(values=[0]*64+[200_000])]:
            with self.assertRaises(ValueError):
                alias.check(job, dict(raw, data=dict(raw["data"], **change)), 3_000_000)
        with self.assertRaises(ValueError):
            alias.check(job, dict(raw, error=""), 3_000_000)


class UpdatesLibraries(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = root = Path(tmp.name)
        deps = root/"build/release/deps"
        deps.mkdir(parents=True)
        self.libs = {}
        for name in alias.series.EXTERNS:
            lib = deps/f"lib{name}-test.rlib"
            lib.write_text(name)
            self.libs[name] = file_hash(lib)
        outputs = {}
        for layout in alias.design.LAYOUTS:
            binary = root/layout/alias.BINARY
            binary.parent.mkdir(parents=True)
            binary.write_text(layout)
            outputs[layout] = file_hash(binary)
        (root/"ss_search.json").write_text(encode(dict(inputs=list(self.libs.values()), outputs=outputs)))
        (root/"features.txt").write_text('stm-backends feature "version64"')
        (root/"cc").write_bytes(alias.LINKER.read_bytes())
        links = {name: file_hash(root/name) for name in ("ss_search.json", "features.txt", "cc")}
        for layout, sha in outputs.items():
            build = dict(reuse="off", reuse_min=16, reread=False, index="none", ordered=True,
                         position=True, prefetch=False, selective=False, version_groups=True,
                         short_sha256=sha, binary_sha256="a"*64)
            record = dict(study="updates", layout=layout, smoke=dict.fromkeys(alias.ARMS, "b"*64),
                          meta=dict(links=links), build=build)
            (root/layout/"verified.json").write_text(encode(seal(record)))

    def test_reject_unlinked_library_and_wrong_short_binary(self):
        alias.verify_libraries(self.libs, self.root)
        lib = self.root/"build/release/deps/libstm_backends-test.rlib"
        lib.write_text("other backend")
        with self.assertRaisesRegex(ValueError, "changed stm_backends"):
            alias.verify_libraries(self.libs, self.root)
        with self.assertRaisesRegex(ValueError, "link inputs"):
            alias.verify_libraries(dict(self.libs, stm_backends=file_hash(lib)), self.root)
        lib.write_text("stm_backends")
        (self.root/"layout43"/alias.BINARY).write_text("normal")
        with self.assertRaisesRegex(ValueError, "short binary"):
            alias.verify_libraries(self.libs, self.root)

    def test_reject_changed_study_trials_and_features(self):
        path = self.root/"layout17/verified.json"
        info = unseal(decode(path.read_bytes()))
        for changes in (dict(study="isolated"), dict(smoke={"ordered": "a"*64}),
                        dict(build=dict(info["build"], ordered=False)), dict(layout="normal")):
            path.write_text(encode(seal(dict(info, **changes))))
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                alias.verify_libraries(self.libs, self.root)
        path.write_text(encode(seal(info)))
        (self.root/"features.txt").write_text('stm-backends feature "version32"')
        with self.assertRaisesRegex(ValueError, "features"):
            alias.verify_libraries(self.libs, self.root)

    def test_recheck_after_test_binary_runs(self):
        def change_record(*args, **kwargs):
            path = self.root/"layout17/verified.json"
            info = unseal(decode(path.read_bytes()))
            info["smoke"]["ordered"] = "c"*64
            path.write_text(encode(seal(info)))

        with patch.object(alias.subprocess, "run", side_effect=change_record), self.assertRaisesRegex(
                ValueError, "release changed during tests"):
            alias.compile_alias(self.root/"alias", self.root)
