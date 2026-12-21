import json
from fractions import Fraction as F
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from bench.opt import intervals as stats, precision as p


class Precision(unittest.TestCase):
    def test_sign_interval(self):
        for n, bounds in [(5, (None, None)), (6, (1, 6)), (12, (3, 10)), (24, (7, 18))]:
            self.assertEqual(stats.interval(list(range(1, n + 1))), bounds)

    def test_thresholds_and_missing(self):
        key = ("fixed", 32, "tl2-bounded", "array-sum8", 1, 1, "rate")
        def check(name, values, metric="rate"):
            return stats.evaluate(name, (*key[:-1], metric), values)[-1]
        self.assertEqual(check("dsl", [F("1.05")] * 12), "pass")
        self.assertEqual(check("aa", [F(".97")] * 12), "pass")
        self.assertEqual(check("dsl", [F(1)] * 12), "fail")
        self.assertEqual(check("dsl", [F(1)] * 3 + [F("1.05")] * 9), "uncertain")
        self.assertEqual(check("dsl", [F("1.05")] * 11 + [None]), "missing")
        self.assertEqual(check("dsl", [None] * 12), "missing")
        self.assertEqual(check("dsl", [F("1.05")] * 12, "p99"), "pass")
        self.assertEqual(check("dsl", [F("1.051")] * 12, "p99"), "fail")
        self.assertEqual(check("dsl", [F(-1)] * 12, "success_pp"), "pass")

    def test_design(self):
        for kind, n, targets in [("fixed", 1080, 24), ("segmented", 316, 8)]:
            keys = set(stats.expected(kind))
            self.assertEqual(len(keys), n)
            self.assertEqual(sum(stats.rule("combined", k)[0] == "target" for k in keys), targets)
            self.assertFalse(any(stats.rule("aa", k)[0] == "target" for k in keys))
            mask = {k for k in keys if stats.rule("mask", k)[0] == "target"}
            self.assertEqual(len(mask), 48 if kind == "fixed" else 0)
            self.assertTrue(all(k[3] in ("array-sum8", "list8") for k in mask))
        for (i, a), (j, b) in zip(p.schedule(False), p.schedule(True), strict=True):
            self.assertEqual(i, j)
            self.assertEqual(a, b[::-1])
            self.assertIn(f"seeds = [{i}]", p.configuration("smoke", 32, "latency", i))
        self.assertIn("requests_per_worker = 10000", p.configuration("smoke-extended", 64, "throughput", 1))

    def test_identical_binary_only_for_aa(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for side in p.SIDES:
                path = root / side
                path.mkdir()
                (path / "driver").write_bytes(b"driver")
            digest = p.sha256(root / "base/driver")
            builds = {s: dict(binary_sha256=digest, sources_sha256="a", lock_sha256="l") for s in p.SIDES}
            meta = dict(kind="segmented", comparison="aa", builds=builds)
            self.assertEqual(p.identify(root, meta), [digest, digest])
            with self.assertRaises(ValueError):
                p.identify(root, dict(meta, comparison="pins"))
            (root / "candidate/driver").write_bytes(b"other")
            with self.assertRaises(ValueError):
                p.identify(root, meta)

    def test_mismatched_fixed_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "base").mkdir()
            (root / "base/stm-bench").write_bytes(b"other")
            with self.assertRaisesRegex(ValueError, "fixed binary"):
                p.identify(root, dict(kind="fixed", builds={"base": {"sha256": "stale"}}))

    def test_units(self):
        key = "tl2-bounded-64", "replace_pair", 2, 8
        row = dict(throughput=F(10), success_rate=F(1), latency_success_rate=F(1), success_p99_ns=F(0))
        data = dict(stats.segment_pairs({"base": {key: row},
                                       "candidate": {key: dict(row, success_rate=F(".99"))}}))
        group = "segmented", 64, "tl2-bounded", "replace_pair", 2, 8
        self.assertEqual(data[*group, "success_pp"], -1)
        self.assertIsNone(data[*group, "p99"])

    @patch.object(stats, "load")
    def test_incomplete_and_duplicate_pairs(self, load):
        load.return_value = {"kind": "fixed"}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            for file in ("metadata.json", "records.json"):
                (path / file).write_text("{}")
            proof = dict(metadata=p.sha256(path / "metadata.json"), records=p.sha256(path / "records.json"),
                         root=tmp, context={})
            header = ",".join(stats.FIELDS + list(map(str, range(1, 13)))) + "\n"
            for rows in (0, 2):
                pairs = path / "pairs.csv"
                pairs.write_text(header + ("fixed,32,tl2-bounded,read8,1,8,rate" + ",1" * 12 + "\n") * rows)
                (path / "verified.json").write_text(json.dumps(dict(proof, pairs=p.sha256(pairs))))
                with self.assertRaises(ValueError):
                    stats.read_verified(path)

    def test_environment(self):
        env = dict(product="HX90", model="Ryzen", bios="fw", microcode="rev", online="0-15",
                   policies={str(cpu): {"scaling_governor": "powersave"} for cpu in p.CPUS},
                   topology={str(cpu): {"core_id": str(cpu // 2)} for cpu in p.CPUS},
                   smt_active="1", clocksource="hpet", kernel="generic", isolated="",
                   affinity=list(range(16)), cgroup_limits=[])
        p.check_environment(env, dict(env, tctl_millidegrees_c=51000))
        for key, value in (("clocksource", "tsc"), ("smt_active", "0"), ("policies", {})):
            with self.assertRaises(ValueError):
                p.check_environment(env, dict(env, **{key: value}))
        with self.assertRaises(ValueError):
            p.check_environment(dict(env, product="other"), dict(env, product="other"))

    def test_driver_settings(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            builds = {}
            for side in p.SIDES:
                path = root / side
                path.mkdir()
                (path / "driver").write_text(side)
                builds[side] = dict(binary_sha256=p.sha256(path / "driver"), sources_sha256=side,
                                    lock_sha256="lock", conditions=dict(driver="main", profile=1))
            meta = dict(kind="segmented", comparison="pins", builds=builds)
            p.identify(root, meta)
            builds["candidate"]["conditions"]["profile"] = 2
            with self.assertRaises(ValueError):
                p.identify(root, meta)
