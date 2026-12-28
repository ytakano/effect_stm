"""Check the prefix model and paired replay without compiling or timing a probe."""
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from bench.applications.records import encode, seal
from bench.applications.runner import save
from . import prefix as p


class Prefix(TestCase):
    def test_first_duplicate_distinguishes_policies(self):
        for name, checksum, distinct, validations in [
            ("unique", 131328, 1024, (1011, 1044, 1740)),
            ("first", 131327, 1023, (1005, 522756, 1704)),
            ("late", 131327, 1023, (1011, 1044, 1740)),
            ("pairs", 65792, 768, (759, 393216, 1317)),
        ]:
            for policy, cost in zip(p.POLICIES, validations, strict=True):
                d = p.expected((name, 512, 512), policy, "adaptive", True)
                self.assertEqual((d["checksum"], d["slot_first"], d["revalidate"]),
                                 (checksum, distinct, cost))
                self.assertEqual(d["slot_hits"], 1024-distinct)
                self.assertEqual(d["predictions"]*2, d["prefetched"])
                self.assertEqual(d["prefetched"], d["loop_prepared"])
        for variant in ("ordered", "static"):
            d = p.expected(("unique", 512, 512), "bounded", variant, True)
            self.assertEqual((d["loop_extensions"], d["revalidate"]), (0, 1024*1023//2))

    def test_break_after_loading_the_zero(self):
        for policy, stop, extensions, prepared, consumed in [
            ("straight", 0, 0, 0, 0), ("straight", 1, 1, 14, 2),
            ("guarded", 1, 0, 0, 0), ("guarded", 4, 1, 8, 2),
            ("bounded", 8, 0, 0, 0), ("bounded", 16, 1, 4, 2),
            ("bounded", 32, 4, 60, 34), ("bounded", 64, 5, 124, 98),
        ]:
            d = p.expected(("break", 512, stop), policy, "adaptive", True)
            self.assertEqual((d["loop_extensions"], d["loop_prepared"], d["prefetched"]),
                             (extensions, prepared, consumed))
            self.assertEqual((d["checksum"], d["slot_first"]), (stop*(stop+1)//2, 2*(stop+1)))

    def test_corruption_and_wrong_policy_or_feature(self):
        rows = [p.expected(c, "straight", "adaptive", True) for c in p.CASES]
        p.driver("adaptive").check(rows, "straight", True)
        with self.assertRaises(ValueError):
            p.driver("static").check(rows, "straight", True)
        with self.assertRaises(ValueError):
            p.driver("adaptive").check(rows, "bounded", True)
        for key in (*p.COUNTS, "checksum"):
            changed = [dict(rows[0], **{key: rows[0][key]+1}), *rows[1:]]
            with self.assertRaises(ValueError):
                p.driver("adaptive").check(changed, "straight", True)

    def test_comparison_replays_only_with_the_same_two_releases(self):
        with TemporaryDirectory() as tmp:
            left, right, out = (Path(tmp)/name for name in ("left", "right", "out"))
            variant = "adaptive"
            for root, policy in ((left, "straight"), (right, "bounded")):
                exe = p.executable(root, variant)
                exe.parent.mkdir(parents=True)
                exe.write_text(policy)
                release = root/"bin"/variant/"build.json"
                release.parent.mkdir(parents=True)
                save(root/"source.json", {"policy": policy})
                save(release, seal(dict(source=p.file_hash(root/"source.json"), variant=variant,
                                        features=["stm-backends/ss-adaptive"])))
                save(exe.with_suffix(".json"), seal(dict(**p.single(policy).release(root, variant),
                                                          executable=p.file_hash(exe))))

            def simulate(args, *, stdout, **kwargs):
                self.assertEqual(args[:3], ["taskset", "-c", "2"])
                policy = args[3].read_text()
                diagnostic = args[-1] == "diag"
                for case in p.CASES:
                    row = p.expected(case, policy, variant, diagnostic)
                    if not diagnostic:
                        row["elapsed_ns"] = 2 if policy == "straight" else 1
                    stdout.write((encode(row)+"\n").encode())

            env = dict(ok=True, errors=[], clocksource="hpet")
            with patch.object(p.runner, "PASS_FDS", (42,)), \
                 patch.object(p.os, "sched_getaffinity", return_value={0}), \
                 patch.object(p.subprocess, "run", simulate), \
                 patch.object(p.challenge.base.controls, "environment", return_value=env):
                result = p.collect(left, right, out)
            self.assertEqual(result, p.verify(left, right, out))
            self.assertEqual(len(result), 11)
            self.assertTrue(all(r["speed"] == 2 for r in result))
            with self.assertRaises(ValueError):
                p.verify(right, left, out)
            with self.assertRaises(ValueError):
                p.verify(left, left, out)
            (out/"diag-bounded.jsonl").write_text("")
            with self.assertRaises(ValueError):
                p.verify(left, right, out)
