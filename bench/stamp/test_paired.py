"""No CPU placement or timing needed for pair integrity and recovery tests."""
import contextlib
from copy import deepcopy
import csv
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import paired as p, runner as r, schedule, test_schedule
else:
    import paired as p
    import runner as r
    import schedule
    import test_schedule


class Paired(unittest.TestCase):
    def setUp(self):
        self.probes = dict(hardware=dict(control={"id": 0}, cpus=[{"id": 2}]),
                           session=dict(before=dict(source="hpet", boot="test")))
        self.cases = schedule.paired_groups("reread", 12)[0]
        self.builds = {side: dict(binary_sha256=r.sha(side.encode()), source_sha256="a"*64,
                                  generator_sha256="c"*64, build="release",
                                  reread=side == "right", index="none",
                                  **dict.fromkeys(schedule.READ_FEATURES, False)) for side in p.SIDES}
        self.expected = dict(builds=self.builds, hx90=dict(boot="test"), environment=r.environment(self.probes), comparison="reread")

    def rows(self, cases):
        rows = []
        for case in cases:
            side = case["pair"]["side"]
            row = test_schedule.row(engine="ss", rate=100 if side == "left" else 120,
                                    mode=case["mode"], p99=100 if side == "left" else 90)
            row.update(case=case, traces=[], sources=["hpet", "hpet"])
            row["details"].update(backend="ss", version_groups=0, grouped_words=0,
                                  source_sha256="a"*64, input_sha256="b"*64, units_per_round=4096,
                                  build_reread=side == "right", build_index="none",
                                  reread=side == "right", index="none", reset_calls=147456)
            for key in schedule.READ_FEATURES:
                row["details"]["build_" + key] = row["details"][key] = self.builds[side][key]
            rows.append(row)
        return rows

    def test_frozen_prefix_balanced_orders_and_all_latency_inputs(self):
        groups = schedule.paired_groups("aa", 24)
        self.assertEqual(len(groups), 2304)
        self.assertEqual(2 * len(groups) * r.MAX_ROW + r.RESERVE, 3_746_400_000)
        self.assertEqual(schedule.paired_groups("aa", 12), groups[:1152])
        self.assertNotEqual(groups, schedule.paired_groups("index", 24))
        conditions = set()
        for i, (first, second) in enumerate(groups):
            key = tuple(first[k] for k in ("app", "engine", "variant", "workers"))
            conditions.add(key)
            self.assertEqual(first["pair"]["number"], i // 96 + 1)
            self.assertEqual(first["seed"], second["seed"])
            self.assertEqual({first["pair"]["side"], second["pair"]["side"]}, set(p.SIDES))
            if first["engine"] == "ss-grouped":
                self.assertIn(first["app"], ("labyrinth", "kmeans"))
            if i >= 96:
                self.assertEqual(groups[i-96][1]["pair"]["side"], first["pair"]["side"])
        self.assertEqual(len(conditions), 48)
        self.assertEqual(sum(g[0]["mode"] == "all" and g[0]["variant"] == 0 for g in groups), 24*24)

    def test_candidate_identity_and_combination(self):
        p.check_builds("reread", self.builds)
        for bad in ("index", "aa", "combined"):
            with self.assertRaises(ValueError):
                p.check_builds(bad, self.builds)
        self.builds["right"]["index"] = "hints"
        p.check_builds("combined", self.builds)
        self.builds["right"]["reread"] = False
        p.check_builds("index", self.builds)
        self.builds["right"]["source_sha256"] = "f"*64
        with self.assertRaisesRegex(ValueError, "source"):
            p.check_builds("index", self.builds)
        self.builds["right"] = dict(self.builds["left"])
        p.check_builds("aa", self.builds)

    def test_exploratory_indexes_are_not_measurement_candidates(self):
        for candidate in ("index", "combined"):
            for profile in ("slot", "group", "both"):
                self.builds["right"].update(index=profile, reread=candidate == "combined")
                with self.subTest(candidate=candidate, profile=profile), self.assertRaisesRegex(ValueError, "candidate"):
                    p.check_builds(candidate, self.builds)

    def test_cell_read_options_cannot_be_silently_combined_or_relabelled(self):
        for key, feature in schedule.READ_FEATURES.items():
            with self.subTest(key=key):
                right = self.builds["right"]
                right.update(reread=False, **dict.fromkeys(schedule.READ_FEATURES, False))
                right.update(dict.fromkeys(schedule.READ_OPTIONS[key], True))
                p.check_builds(key, self.builds)
                self.assertEqual(p.features(right), ["stm-backends/" + feature])
                cases = schedule.paired_groups(key, 12)[0]
                row = self.rows(cases)[1]
                row["details"].update(build_reread=False, reread=False)
                p.check_row(row, right)
                row["details"][key] = False
                with self.assertRaisesRegex(ValueError, "read setting"):
                    p.check_row(row, right)
                right[next(k for k in schedule.READ_FEATURES if not right[k])] = True
                with self.assertRaisesRegex(ValueError, "candidate"):
                    p.check_builds(key, self.builds)

    def test_ordered_requires_position_and_only_its_own_cargo_feature(self):
        right = self.builds["right"]
        right.update(reread=False, ordered=True, position=True)
        self.assertEqual(p.features(right), ["stm-backends/ss-ordered"])
        with self.assertRaisesRegex(ValueError, "candidate"):
            p.check_builds("position", self.builds)
        for bad in (dict(position=False), dict(selective=True), dict(prefetch=True),
                    dict(reread=True), dict(index="hints")):
            with self.subTest(bad=bad):
                candidate = dict(right, **bad)
                with self.assertRaises(ValueError):
                    p.features(candidate)
                with self.assertRaises(ValueError):
                    p.check_builds("ordered", dict(self.builds, right=candidate))

    def test_strict_side_hash_input_reset_and_effective_path(self):
        cases = self.cases
        record = dict(binding=self.expected, probes=self.probes, rows=self.rows(cases),
                      hashes=[self.builds[c["pair"]["side"]]["binary_sha256"] for c in cases])
        with patch.object(r, "invoke"):
            p.validate(record, cases, self.expected, None)
            for change in (lambda b: b["rows"].pop(),
                           lambda b: b["rows"].__setitem__(1, b["rows"][0]),
                           lambda b: b["hashes"].reverse(),
                           lambda b: b["rows"].reverse(),
                           lambda b: b["rows"][1]["details"].update(source_sha256="d"*64),
                           lambda b: b["rows"][1]["details"].update(input_sha256="d"*64),
                           lambda b: b["rows"][1]["details"].update(reread=False),
                           lambda b: b["rows"][1]["details"].update(reset_calls=0),
                           lambda b: b["rows"][1]["details"].update(version_groups=1)):
                bad = deepcopy(record)
                change(bad)
                with self.assertRaises(ValueError):
                    p.validate(bad, cases, self.expected, None)

    def test_per_pair_csv_uses_right_over_left_in_either_order(self):
        groups = schedule.paired_groups("reread", 12)[:2]
        batches = [self.rows(group) for group in groups]
        csv_data = schedule.paired_csv(groups, batches)
        rate, latency = list(csv.DictReader(io.StringIO(csv_data)))
        self.assertEqual((rate["first"], rate["rate_ratio"], rate["p99_ratio"]), ("left", "1.2", ""))
        self.assertEqual((latency["first"], latency["p99_ratio"], latency["left_all_n"]), ("right", "0.9", "64"))
        self.assertEqual(float(rate["left_completed_round_rate"]), 4096*2*1e9/400)
        for bad in (batches[:1], [batches[0]]*2):
            with self.assertRaises(ValueError):
                schedule.paired_csv(groups, bad)

    def test_diagnostic_histogram_and_actual_enabled_paths(self):
        case = p.diagnostics()[1]
        row = self.rows(self.cases)[0]
        row["case"] = case
        row["counts"].update(rounds=1, units=64, success=64)
        row["details"].update(backend="ss-grouped", index="both", build_index="both",
                              reset_calls=602, version_groups=378,
                              grouped_words=3024, searches=76,
                              reserve=dict(m=[0, 64] + [0]*215, slot_filtered=12, group_filtered=8,
                                           slot_entries=5, group_entries=1, pending_entries=3, link_entries=2,
                                           revalidate_entries=4, revalidate_calls=2, finalize_entries=3,
                                           scanned_entries=18, slot_hits=4, position_hits=0, prefetched=0,
                                           predictions=0, loop_prepared=0, loop_extensions=0,
                                           rereads=0, slot_hints=0, group_hints=0))
        build = dict(self.builds["left"], index="both")
        p.check_row(row, build)
        for key in ("position_hits", "prefetched", "scanned_entries", "rereads"):
            changed = deepcopy(row)
            changed["details"]["reserve"][key] += 1
            with self.subTest(key=key), self.assertRaises(ValueError):
                p.check_row(changed, build)
        with self.assertRaisesRegex(ValueError, "different compiled"):
            p.check_row(row, self.builds["left"])
        row["details"]["reserve"]["m"][0] = 1
        with self.assertRaisesRegex(ValueError, "histogram"):
            p.check_row(row, build)

    @contextlib.contextmanager
    def short_run(self):
        with tempfile.TemporaryDirectory() as tmp:
            paths = {side: Path(tmp) / side for side in p.SIDES}
            for side, path in paths.items():
                path.write_bytes(side.encode())
            root = Path(tmp) / "archive"
            root.mkdir()
            full = schedule.paired_groups("reread", 12)[:2]
            hx90 = dict(clocksource="hpet", boot="test", ok=True, errors=[])

            def snapshot(path):
                r.seal(path, hx90)
                return p.fixed(hx90)

            def fake(command, data=None, *, binary):
                if command == "preflight":
                    return self.probes
                if command == "verify":
                    return
                self.assertEqual(command, "group")
                self.assertEqual(len(data["cases"]), 1)
                return self.rows(data["cases"])

            with (patch.object(p, "identity", side_effect=lambda b: self.builds[b.name]),
                  patch.object(p, "live_sources"), patch.object(p, "snapshot", side_effect=snapshot),
                  patch.object(p, "preflight", return_value=dict(probes=self.probes)),
                  patch.object(p, "replay_preflight", return_value={"left": {}}),
                  patch.object(schedule, "paired_groups", return_value=full),
                  patch.object(r, "invoke", side_effect=fake) as invoke,
                  contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO())):
                yield root, paths, invoke, fake

    def test_second_side_clock_failure_repeats_both_sides(self):
        with self.short_run() as (root, paths, invoke, fake):
            called = []

            def flaky(command, data=None, *, binary):
                if command == "group":
                    called.append(binary.name)
                    if len(called) == 2:
                        raise r.MeasurementError("group exited 1 Error: uncheckable: CPU 2 near request 40: Wide",
                                                 [dict(counts={"calls": 1})])
                return fake(command, data, binary=binary)

            invoke.side_effect = flaky
            p.execute(root, "run", "reread", 12, paths)
            self.assertEqual(called, ["left", "right"]*2)
            failed = r.read(next(root.glob("failed-*.gz")))
            self.assertEqual(len(failed["observations"]), 2)
            self.assertTrue(failed["retryable"])
            p.execute(root, "verify", "reread", 12, paths)

    def test_linux_boot_id_comparison_preserves_rust_evidence(self):
        self.probes["session"]["before"]["boot"] = "test\n"
        with self.short_run() as (root, paths, _, _):
            p.execute(root, "run", "reread", 12, paths)
            p.execute(root, "verify", "reread", 12, paths)
            saved = r.read(root / "group-0000.gz")
            self.assertEqual(saved["probes"]["session"]["before"]["boot"], "test\n")
            for different in ("other\n", "test\n\n", "test \n"):
                saved["probes"]["session"]["before"]["boot"] = different
                with self.assertRaisesRegex(ValueError, "different boot"):
                    p.validate(saved, self.cases, saved["binding"], paths["left"])

    def test_fatal_worker_fault_stops_immediately_and_blocks_replay(self):
        for message in ("worker 0: Invalid", "panicked in a worker", "application verification",
                        "unexpected error", "worker 3: Starved"):
            with self.subTest(message=message), self.short_run() as (root, paths, invoke, _):
                invoke.side_effect = r.MeasurementError("group exited 1 " + message, [])
                with self.assertRaises(r.MeasurementError):
                    p.execute(root, "run", "reread", 12, paths)
                self.assertEqual(invoke.call_count, 1)
                self.assertFalse(r.read(next(root.glob("failed-*.gz")))["retryable"])
                for operation in ("resume", "verify", "summarize"):
                    with self.assertRaisesRegex(ValueError, "fatal"):
                        p.execute(root, operation, "reread", 12, paths)
                self.assertFalse((root / "paired.csv").exists())

    def test_aa_uses_two_isolated_processes(self):
        with self.short_run() as (root, paths, invoke, fake):
            self.builds["right"] = self.builds["left"]
            paths["right"] = paths["left"]

            def aa(command, data=None, *, binary):
                rows = fake(command, data, binary=binary)
                if command == "group":
                    rows[0]["details"].update(build_reread=False, reread=False)
                return rows

            invoke.side_effect = aa
            expected = dict(self.expected, comparison="aa")
            cases = deepcopy(self.cases)
            for case in cases:
                case["pair"]["comparison"] = "aa"
            p.measure(root, 0, cases, paths, expected, self.probes, "0"*32)
            self.assertEqual([c.args[0] for c in invoke.call_args_list], ["group", "group", "verify"])

    def test_windows_share_calibration_and_cover_only_their_exact_group_files(self):
        with self.short_run() as (root, paths, _, _), patch.object(p, "WINDOW_SIZE", 1):
            p.execute(root, "run", "reread", 24, paths)
            self.assertEqual(p.preflight.call_count, 1)
            self.assertEqual(len(list(root.glob("window-*.gz"))), 2)
            self.assertEqual(len(list(root.glob("preflight-*.gz"))), 1)
            path = root / "group-0000.gz"
            group = r.read(path)
            group["receipt"] = r.read(root / "group-0001.gz")["receipt"]
            r.seal(path, group)
            with self.assertRaisesRegex(ValueError, "outside closed window"):
                p.execute(root, "verify", "reread", 24, paths)

    def test_extension_preserves_prefix_and_rejects_missing_old_evidence(self):
        with self.short_run() as (root, paths, invoke, _):
            p.execute(root, "run", "reread", 12, paths)
            first = (root / "group-0000.gz").read_bytes()
            receipt = r.read(root / "group-0000.gz")["receipt"]
            old = (root / "paired-12.csv").read_bytes()
            p.execute(root, "resume", "reread", 24, paths)
            self.assertEqual(first, (root / "group-0000.gz").read_bytes())
            self.assertEqual(old, (root / "paired-12.csv").read_bytes())
            self.assertEqual(sum(c.args[0] == "group" for c in invoke.call_args_list), 4)
            p.execute(root, "verify", "reread", 24, paths)
            p.execute(root, "verify", "reread", 12, paths)
            second = (root / "group-0001.gz").read_bytes()
            path = root / f"hx90-{receipt}-after.gz"
            path.rename(root / "withheld.gz")
            for action in ("verify", "summarize"):
                with self.assertRaises(FileNotFoundError):
                    p.execute(root, action, "reread", 24, paths)
            p.execute(root, "resume", "reread", 24, paths)
            self.assertEqual(next(root.glob("invalid-*.gz")).read_bytes(), first)
            self.assertEqual(second, (root / "group-0001.gz").read_bytes())
            self.assertEqual(sum(c.args[0] == "group" for c in invoke.call_args_list), 6)

    def test_prefix_verification_requires_sealed_extension_and_exact_filenames(self):
        with self.short_run() as (root, paths, _, _):
            p.execute(root, "run", "reread", 12, paths)
            p.execute(root, "resume", "reread", 24, paths)
            receipt = root / "completion-24.gz"
            for name in ("group-0001-copy.gz", "group-0002.gz"):
                extra = root / name
                extra.write_bytes((root / "group-0001.gz").read_bytes())
                with self.assertRaisesRegex(ValueError, "extra or duplicate"):
                    p.execute(root, "verify", "reread", 12, paths)
                extra.rename(root / ("ignored-" + name))
            r.seal(receipt, dict(r.read(receipt), run_id="wrong"))
            with self.assertRaisesRegex(ValueError, "different completion"):
                p.execute(root, "verify", "reread", 12, paths)
            receipt.rename(root / "withheld.gz")
            with self.assertRaisesRegex(ValueError, "extra or duplicate"):
                p.execute(root, "verify", "reread", 12, paths)

    def test_interrupt_discards_all_unclosed_pairs_and_requires_hpet(self):
        with self.short_run() as (root, paths, invoke, fake):
            calls = []

            def interrupt(command, data=None, *, binary):
                if command == "group":
                    calls.append(binary)
                    if len(calls) == 3:
                        raise KeyboardInterrupt()
                return fake(command, data, binary=binary)

            invoke.side_effect = interrupt
            with self.assertRaises(KeyboardInterrupt):
                p.execute(root, "run", "reread", 24, paths)
            self.assertFalse((root / "completion-24.gz").exists())
            with self.assertRaises(FileNotFoundError):
                p.execute(root, "verify", "reread", 24, paths)
            p.execute(root, "resume", "reread", 24, paths)
            self.assertEqual(len(calls), 7)
            with self.assertRaisesRegex(ValueError, "HPET"):
                p.fixed(dict(ok=True, errors=[], boot="test", clocksource="acpi_pm"))


if __name__ == "__main__":
    unittest.main()
