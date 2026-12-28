"""Verify the three experiments without timing or invoking real workloads."""
from collections import Counter
from pathlib import Path
import tempfile
import unittest
from unittest.mock import call, patch

from ..optimization import aggregate, prefix, short, stats
from ..records import decode, file_hash, seal, unseal
from ..runner import save
from . import build, controls, experiment


class ReadCosts(unittest.TestCase):
    def test_balance_and_scope(self):
        self.assertEqual(build.COMPARISONS, ("aa", "selective", "position", "prefetch", "reread"))
        self.assertEqual(build.FEATURES["ordered"], ["stm-backends/ss-ordered"])
        self.assertIn("ordered", build.SCREEN)
        self.assertNotIn("ordered", build.VARIANTS)
        schedule = list(controls.schedule())
        self.assertEqual(len(schedule), 50)
        for seat in range(5):
            self.assertEqual(Counter(name for _, name in schedule[seat::5]), dict.fromkeys(build.VARIANTS, 2))
        for comparison in build.COMPARISONS:
            first = list(short.schedule(comparison, 12))
            self.assertEqual(first, list(short.schedule(comparison, 24))[:12])
            for _, plan in first:
                self.assertEqual(len(plan["jobs"]), 48)
                for job in plan["jobs"]:
                    self.assertIn(job["spec"]["work"], ("read8", "private-inc", "hot-inc"))
                    base = comparison == "aa" or job["side"] == "left"
                    self.assertEqual(job["variant"], "baseline" if base else comparison)

    def test_distinct_twice_and_duplicate(self):
        for option, probes, visits in (("baseline", 36, 92), ("selective", 36, 28), ("position", 8, 28),
                                       ("prefetch", 36, 64), ("reread", 36, 28)):
            row = controls.model("twice", 8, option)
            self.assertEqual((row["value"], row["slot_entries"], row["revalidate_entries"]),
                             (72, probes, visits))
        # Reads of [0,512,1,512,2,513,3,513] leave only six observations.
        # The fourth read and every subsequent prediction miss the position.
        for option, reuses, visits in (("baseline", 0, 72), ("selective", 8, 24), ("position", 3, 54),
                                       ("prefetch", 0, 48), ("reread", 10, 15)):
            row = controls.model("duplicate", 8, option)
            self.assertEqual((row["slot_hits"], row["rereads"], row["revalidate_entries"],
                              row["position_hits"]), (10, reuses, visits, 3 if option == "position" else 0))

    def test_early_exit_and_diagnostic_tampering(self):
        for n in (8, 1024):
            row = controls.model("early", n, "prefetch")
            self.assertEqual((row["value"], row["slot_first"], row["loop_prepared"], row["prefetched"],
                              row["predictions"]), (0, 2, min(n, 16), 2, min(n, 16)//2))
        rows = [dict(controls.model(*case, "prefetch"), elapsed_ns=1, reread=False, index="none",
                     selective=False, position=False, prefetch=True, ordered=False) for case in controls.CASES]
        controls.check("prefetch", rows)
        for field, value in (("loop_prepared", 1024), ("prefetched", True), ("value", 1),
                             ("prefetch", False), ("elapsed_ns", 0)):
            with self.subTest(field=field), self.assertRaises(ValueError):
                controls.check("prefetch", [*rows[:-1], {**rows[-1], field: value}])
        with self.assertRaises(ValueError):
            controls.check("prefetch", rows[:-1])

    def test_evidence_and_accuracy_are_independent_requirements(self):
        main = dict(suite="stamp", app="labyrinth", input=1, workers=7, method="ss",
                    speed_low=1.05, speed_high=1.1, p99_low=0.7, p99_high=1.05,
                    success_low=-.01, success_high=.01, limit_low=0, limit_high=.01)
        counters = dict(rereads=3, position_hits=3, predictions=1, loop_prepared=3, prefetched=3, link_entries=1)
        for key, name in (("selective", "rereads"), ("position", "position_hits"),
                          ("prefetch", "predictions"), ("prefetch", "prefetched"),
                          ("prefetch", "loop_prepared"), ("ordered", "link_entries"), ("ordered", "position_hits")):
            d = dict(right={"ss": dict(reserve=counters.copy())})
            self.assertTrue(aggregate.usable(main, key, d))
            self.assertEqual(stats.decide(main, main, key)["decision"], stats.PASS)
            self.assertEqual(stats.decide(dict(main, speed_low=.96), main, key)["decision"], stats.HOLD)
            self.assertEqual(stats.decide(main, dict(main, speed_low=1, speed_high=1.04), key)["decision"],
                             stats.REJECT)
            d["right"]["ss"]["reserve"][name] = 0
            applied = aggregate.usable(main, key, d)
            self.assertFalse(applied)
            self.assertEqual(stats.decide(main, main, key, applied)["decision"], stats.HOLD)


class Evidence(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.env = dict(ok=True, clocksource="hpet", errors=[], boot="test")

    def test_controller_may_differ_only_during_replay(self):
        original = build.controller()
        save(self.root/"reread.json", seal(dict(controller=original)))
        with patch.object(build, "controller", return_value=dict(original, host="replay")):
            self.assertEqual(build.recorded_controller(self.root), original)
            with self.assertRaisesRegex(ValueError, "different controller"):
                build.recorded_controller(self.root, live=True)
        with self.assertRaisesRegex(ValueError, "fresh A/A"):
            short.measure(self.root, "aa", 12, 7, import_prefix=True)

    def test_bind_both_control_evidence_and_method_archive(self):
        (self.root/"loops").mkdir()
        saved = self.root/"loops/manifest.json"
        method = self.root/"methods.tar.gz"
        saved.write_bytes(b"one")
        method.write_bytes(b"two")
        with patch.object(build, "recorded_controller", return_value={}), patch.object(build, "binaries"):
            original = build.binding(self.root, "aa")
            saved.write_bytes(b"other")
            self.assertNotEqual(original, build.binding(self.root, "aa"))
            saved.write_bytes(b"one")
            method.write_bytes(b"three")
            self.assertNotEqual(original, build.binding(self.root, "aa"))

    def test_replay_cannot_hide_a_longer_sample_when_twelve_were_required(self):
        for case in build.COMPARISONS:
            for suite, receipt in (("short", "complete-24.json"), ("stamp", "completion-24.gz")):
                path = self.root/suite/case/receipt
                path.parent.mkdir(parents=True)
                path.touch()
                experiment.check_extent(self.root, build.COMPARISONS, 24)
                with self.subTest(case=case, suite=suite), self.assertRaisesRegex(ValueError, case):
                    experiment.check_extent(self.root, build.COMPARISONS, 12)
                path.unlink()

    def test_controls_bind_opening_snapshot_and_final_settings(self):
        path = self.root/"stack-environment.json"
        folder = self.root/"loops"
        folder.mkdir()
        for p in (path, folder/"environment.json"):
            with patch.object(controls, "environment", side_effect=[self.env, dict(self.env, utc="then")]):
                with controls.window(p):
                    self.assertTrue(p.with_suffix(".before.json").exists())
        self.assertEqual(controls.settings(self.root), self.env)
        path.with_suffix(".before.json").write_text("{}")
        with self.assertRaisesRegex(ValueError, "checksum"):
            controls.settings(self.root)

    def test_failed_end_or_measurement_cannot_be_accepted(self):
        for name, final in (("changed", dict(self.env, boot="changed")), ("error", OSError("unavailable")),
                            ("interrupted", self.env)):
            log = self.root/(name+".json")
            with patch.object(controls, "environment", side_effect=[self.env, final]):
                with self.assertRaises((OSError, ValueError, KeyboardInterrupt)), controls.window(log):
                    if name == "interrupted":
                        raise KeyboardInterrupt
            self.assertEqual(unseal(decode(log.read_bytes()))["before"], self.env)
            with self.assertRaises(ValueError):
                controls.snapshot(log)

    def test_only_validated_stack_measurement_can_resume(self):
        (self.root/"resources").mkdir()
        with patch.object(build, "recorded_controller"), patch.object(build, "verify"), \
                patch.object(controls, "collect") as loops, patch.object(controls, "measure_stacks") as stacks:
            with self.assertRaises(FileNotFoundError):
                controls.measure(self.root, 7)
            loops.assert_not_called()
            with patch.object(controls, "stacks") as checked:
                controls.measure(self.root, 7)
                checked.assert_called_once_with(self.root, self.root)
                loops.assert_called_once_with(self.root, 7)
            stacks.assert_not_called()

    def test_no_retrospective_precision_seal(self):
        with patch.object(experiment, "collect") as collect:
            for name in ("short/aa/short-12.pending", "short/aa/short-12.jsonl",
                         "stamp/aa/group-1152.gz", "short/position/manifest.json"):
                path = self.root/name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()
                with self.subTest(name=name), self.assertRaisesRegex(ValueError, "missing .*A/A"):
                    experiment.precision(self.root)
                path.unlink()
            collect.assert_not_called()

    def test_extension_interruption_and_immutable_prefix(self):
        short_dir = self.root/"short/aa"
        short_dir.mkdir(parents=True)
        save(short_dir/"manifest.json", seal(dict(prefix=None)))
        initial = short_dir/"short-00.jsonl"
        initial.write_bytes(b"original")
        with patch.object(prefix, "required", return_value={"short/aa/manifest.json", "short/aa/short-00.jsonl"}):
            digest = prefix.check(self.root, capture=True, protocol=build.PROTOCOL, pairs=24)
            (short_dir/"short-12.pending").touch()
            with patch.object(experiment, "collect") as collect, \
                    patch.object(experiment, "summarize", return_value=24) as summarize:
                self.assertEqual(experiment.precision(self.root), (24, digest))
                self.assertEqual(collect.call_args_list, [call(self.root, "aa", 24)])
                summarize.assert_called_once_with(self.root, self.root/"aa-24", 24, "aa")
                self.assertEqual(digest, file_hash(self.root/"initial-aa.json"))
                summarize.return_value = 12
                with self.assertRaisesRegex(ValueError, "decision"):
                    experiment.precision(self.root)
                with self.assertRaisesRegex(ValueError, "stopping"):
                    prefix.check(self.root, protocol=build.PROTOCOL, pairs=12)
                initial.write_bytes(b"different")
                with self.assertRaisesRegex(ValueError, "prefix"):
                    experiment.precision(self.root)
