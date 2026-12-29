"""The pairing is a property of the schedule and the raw trials, not the summary."""
from collections import Counter, defaultdict
from itertools import combinations, pairwise, permutations
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from . import design, observe, release, run


class Symbols(unittest.TestCase):
    def test_compact_requires_each_backend_in_both_binaries(self):
        self.check_symbols("compact", (
            "History", "History<true>", "History<false, false, false, false, true>",
            "History<true, false, false, false, true>", "History<true, true, false, true>",
            "History<true, true, false, true, true>"))

    def test_combine_requires_each_backend_in_both_binaries(self):
        self.check_symbols("combine", (
            "History", "History<true>", "History<true, true, true, true>",
            "History<true, true, false, true, true>", "History<true, true, true, true, true>",
            "History<true, true, true, true, true, true>"))

    def test_early_requires_each_backend_in_both_binaries(self):
        self.check_symbols("early", (
            "History", "History<true>", "History<true, true, true, true>",
            "History<true, true, true, true, true>", "History<true, true, true, true, false, false, true>",
            "History<true, true, true, true, true, false, true>"))

    def test_bound_requires_each_backend_in_both_binaries(self):
        self.check_symbols("bound", (
            "History", "History<true, true, true, true>", "History<true, true, true, true, true>",
            "History<true, true, true, true, true, false, true>",
            "History<true, true, true, true, false, false, false, true>",
            "History<true, true, true, true, true, false, false, true>"))

    def test_isolated_requires_each_backend_in_both_binaries(self):
        self.check_symbols("isolated", (
            "History", "History<true>",
            "History<false, false, false, false, false, false, false, true>",
            "History<true, false, false, false, false, false, false, true>"))

    def check_symbols(self, study, histories):
        base = release.audit.BACKENDS

        def audit(*args, **kwargs):
            expected = tuple(base[-1].replace("History>", name + ">") for name in histories[1:])
            self.assertEqual(release.audit.BACKENDS, base + expected)
            return {"entries": 1}

        symbols = [f"ab 01 T <stm::bank::{tx}::Call<ss::{name}>, 1024, Wait>>::run::<16, 8>"
                   for tx in ("read_one", "increment", "read8") for name in (*histories, "ss_grouped::Engine")]
        with (patch.object(release.audit, "audit", side_effect=audit),
              patch.object(release.subprocess, "check_output", return_value="\n".join(symbols).encode()) as nm):
            report = release.symbols(Path("root"), study)
            self.assertEqual(release.audit.BACKENDS, base)
            self.assertEqual(len(report["short"]), 3 * (len(histories) + 1))
            del symbols[len(histories) - 1]
            nm.return_value = "\n".join(symbols).encode()
            with self.assertRaisesRegex(ValueError, "missing short symbols"):
                release.symbols(Path("root"), study)


class Order(unittest.TestCase):
    def test_isolated_arms_and_order(self):
        self.assertEqual(design.ARMS["isolated"], ("ordered", "matched", "ordered-ro", "matched-ro"))
        self.assertEqual(design.arms_order("isolated", 0, 0),
                         ["ordered", "matched", "matched-ro", "ordered-ro"])

    def test_bound_arms_and_order(self):
        self.assertEqual(design.ARMS["bound"], ("ordered", "wide", "both", "early-one", "bound", "bound-one"))
        self.assertEqual(design.arms_order("bound", 0, 0),
                         ["ordered", "wide", "bound-one", "both", "bound", "early-one"])

    def test_early_arms_and_order(self):
        self.assertEqual(design.ARMS["early"], ("ordered", "matched", "wide", "both", "early", "early-one"))
        self.assertEqual(design.arms_order("early", 0, 0),
                         ["ordered", "matched", "early-one", "wide", "early", "both"])

    def test_combine_arms_and_order(self):
        self.assertEqual(design.ARMS["combine"], ("ordered", "matched", "wide", "joint", "both", "tail"))
        self.assertEqual(design.arms_order("combine", 0, 0),
                         ["ordered", "matched", "tail", "wide", "both", "joint"])

    def test_compact_arms_and_supplemental_contention(self):
        self.assertEqual(design.ARMS["compact"], ("ordered", "matched", "solo", "compact", "split", "joint"))
        self.assertEqual(design.arms_order("compact", 0, 0),
                         ["ordered", "matched", "joint", "solo", "split", "compact"])
        self.assertEqual(design.conditions("contend"), [
            dict(suite="short", work="hot-inc", workers=7, engine="ss"),
            dict(suite="short", work="hot-inc", workers=7, engine="ss-grouped"),
        ])
        for spec in design.conditions("contend"):
            self.assertNotIn(spec, design.conditions("synth"))

    def test_balanced_for_every_condition_and_mode(self):
        for study, arms in design.ARMS.items():
            for stage, count in (("pmu", 7), ("synth", 22), ("screen", 22), ("contend", 4)):
                strata = defaultdict(list)
                for job in design.tasks(study, stage, 12):
                    spec = job["spec"]
                    strata[design.key(spec), spec["mode"]].append(job["order"])
                self.assertEqual(len(strata), count)
                for orders in strata.values():
                    self.assertEqual(len(orders), 12)
                    balanced = {arm: 12//len(arms) for arm in arms}
                    for position in zip(*orders, strict=True):
                        self.assertEqual(Counter(position), balanced)
                    adjacency = Counter(pair for order in orders for pair in pairwise(order))
                    self.assertEqual(adjacency, {pair: 12//len(arms) for pair in permutations(arms, 2)})
                    for a, b in combinations(arms, 2):
                        self.assertEqual(sum(o.index(a) < o.index(b) for o in orders), 6)

    def test_block_count_must_fit_design(self):
        for study in design.ARMS:
            for blocks in (1, len(design.ARMS[study])-1, 9, 13):
                with self.assertRaises(ValueError):
                    list(design.tasks(study, "screen", blocks))
                with self.assertRaises(ValueError):
                    list(design.tasks(study, "synth", blocks))

    def test_input_changes_are_rejected(self):
        seen = {}
        for name in ("vacation", "labyrinth"):
            spec = dict(suite="stamp", app=name, variant=0, seed=1)
            run.input_check(seen, spec, dict(input_sha256="a"))
            with self.assertRaises(ValueError):
                run.input_check(seen, spec, dict(input_sha256="b"))
        run.input_check(seen, dict(spec, app="vacation", seed=2), dict(input_sha256="b"))
        with self.assertRaises(ValueError):
            run.input_check(seen, dict(spec, seed=2), dict(input_sha256="b"))


class Attempts(unittest.TestCase):
    def setUp(self):
        self.job = next(design.tasks("single", "synth", 4))
        self.arms = self.job["order"]

    @patch.object(run.release, "verify_binary")
    def test_clock_retry_repeats_whole_block_and_replays_all_failures(self, verify):
        def check(root, spec, arm, probes, build, raw):
            self.assertEqual(raw["id"], arm)
            if raw["start"] == 2:
                raise observe.ClockError()
            return dict(start=raw["start"], end=raw["end"])

        driver = Mock()
        driver.run.side_effect = [dict(id=arm, start=2*i, end=2*i+1)
                                  for i, arm in enumerate(self.arms[:2]+self.arms)]
        driver.check.side_effect = check
        with TemporaryDirectory() as directory:
            args = (Path(directory), 0, self.job, "token", driver, None, None, {})
            times = []
            first = run.block(*args, True, {}, times)
            self.assertEqual(first["retries"], 1)
            self.assertEqual(verify.call_count, 12)
            self.assertEqual(len(times), 6)
            replay = []
            self.assertEqual(first, run.block(*args, False, {}, replay))
            self.assertEqual(replay, times)
            self.assertEqual(driver.run.call_count, 6)
            with self.assertRaisesRegex(ValueError, "foreign trial"):
                run.block(*args[:3], "different", *args[4:], False, {}, [])

    def test_failed_arm_does_not_cover_a_later_arm(self):
        driver = Mock()
        driver.check.side_effect = observe.ClockError()
        with self.assertRaisesRegex(ValueError, "continued"):
            run.attempt(driver, None, self.job, None, None, [dict(start=2, end=3), {}], False, {}, [])

    def test_reordered_outer_times_and_application_faults_stop(self):
        driver = Mock()
        driver.check.side_effect = ValueError("fault")
        raw = [dict(start=2, end=3)]
        with self.assertRaisesRegex(ValueError, "fault"):
            run.attempt(driver, None, self.job, None, None, raw, False, {}, [])
        with self.assertRaisesRegex(ValueError, "order"):
            run.attempt(driver, None, self.job, None, None, raw, False, {}, [(1, 4)])
