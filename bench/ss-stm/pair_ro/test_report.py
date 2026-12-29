"""Regression checks for the frozen experiment design and paired estimators."""
from collections import Counter, defaultdict
from copy import deepcopy
from fractions import Fraction
from itertools import permutations
import unittest

from measure import (ACTIVE, GUARD, LAYOUTS, SEEDS, SHORT, build_name, check_block,
                     check_input, jobs, latency, plans, retryable)
from preflight import smoke_cases
from report import check_stage, compare, metrics, qualifies


def histogram(n, ns):
    return dict(n=n, mean=ns, p50=ns, p95=ns, p99=ns, max=ns)


def sample():
    counts = dict(calls=5, retried=2, limits=1, conflicts=9, attempts=13,
                  rounds=2, units=200, success=150, reset_ns=50, round_ns=800, eligible=0, members=0, leaders=0)
    workers = [dict(elapsed_ns=1000, finish_ns=1200, diagnostic=None, drained_calls=0,
                    counts=counts.copy() if not i else dict.fromkeys(counts, 0)) for i in range(3)]
    return dict(case=dict(app="labyrinth", variant=0, workers=3, engine="ss", seed=1, mode="none"),
                sources=["hpet", "hpet"], rate=2e8, success_rate=1.5e8,
                details=dict(units_per_round=96, input_sha256="a"*64),
                counts=counts, workers=workers,
                latency={k: histogram(0, None) for k in ("all", "committed", "reply")})


class Design(unittest.TestCase):
    def test_independent_balanced_blocks(self):
        self.assertEqual((len(set(ACTIVE)), len(set(GUARD+SHORT)), len(smoke_cases())), (11, 8, 100))
        seen = set()
        for stage in SEEDS:
            guard = stage.startswith("guard")
            schedule = list(plans(stage))
            seeds = {p["seed"] for p in schedule}
            self.assertEqual(len(seeds), 12)
            self.assertTrue(seeds.isdisjoint(seen))
            seen.update(seeds)
            series = defaultdict(list)
            for p in schedule:
                for case in p["cases"]:
                    series[tuple(case), p["layout"], p["mode"]].append(tuple(p["order"]))
            self.assertEqual(len(series), 3*(8*2 if guard else 11*3))
            for (case, _, mode), orders in series.items():
                self.assertEqual(len(orders), 12)
                self.assertEqual(set(orders[0]), ({"aa", "base", "ordered", "pair"} if
                                 case in GUARD or case == SHORT[-1] else
                                 {"pair-mutex", "base", "ordered", "pair"}) if guard else
                                 {"ordered-mutex", "ordered", "pair-mutex", "pair"})
                if guard:
                    self.assertNotEqual(mode, "request")
                for position in zip(*orders):
                    self.assertEqual(set(Counter(position).values()), {3})
                edges = Counter(edge for o in orders for edge in zip(o, o[1:]))
                self.assertEqual(edges, {edge: 3 for edge in permutations(orders[0], 2)})

    def test_order_binary_and_clock_rejections(self):
        p = next(p for p in plans("main") if p["mode"] == "request")
        self.assertEqual(build_name(p, "ordered-mutex"), "ordered-request")
        self.assertEqual(build_name(p, "pair-mutex"), "pair-request")
        self.assertTrue(all(j["engine"] == "mutex" and j["mode"] == "all" for j in jobs(p, "pair-mutex")))
        names = {build_name(p, a) for a in p["order"]}
        builds = {n: dict(layouts=dict(normal={"stm-bench": n})) for n in names}
        runs = [dict(arm=a, binary=build_name(p, a), code=0, error="", start=i, end=i+1)
                for i, a in enumerate(p["order"])]
        good = dict(records=runs, plan=p)
        self.assertEqual(check_block(good, p, builds, 0), 4)
        for records in (runs[:-1], runs[::-1], runs+[runs[0]], [dict(runs[0], binary="wrong"), *runs[1:]]):
            with self.assertRaises(ValueError):
                check_block(dict(good, records=records), p, builds, 0)
        with self.assertRaises(ValueError):
            check_block(good, p, builds, 1)
        clock = "uncheckable: CPU 2 near request 256: Wide"
        failed = dict(runs[1], code=1, error=clock)
        self.assertEqual(check_block(dict(good, records=[runs[0], failed]), p, builds, 0, True), 2)
        for message in ("panic\n"+clock, "Stm(Invalid)", "Capacity", "Starved", clock+"\nother error"):
            self.assertFalse(retryable(dict(failed, error=message)))

    def test_input_identity_across_layouts_engines_and_modes(self):
        seen = {}
        row = sample()
        check_input(seen, row)
        row["case"].update(engine="mutex", mode="all", workers=7)
        check_input(seen, row)
        row["details"]["input_sha256"] = "b"*64
        with self.assertRaises(ValueError):
            check_input(seen, row)
        row["case"]["seed"] += 1
        with self.assertRaises(ValueError):
            check_input(seen, row)
        row["case"]["app"] = "intruder"
        check_input(seen, row)
        row["case"]["seed"] += 1
        row["details"]["input_sha256"] = "c"*64
        check_input(seen, row)

    def test_stages_share_a_boot_and_do_not_overlap(self):
        start = dict(stage="guard", begin=10, finish=20, builds={}, machine="hx", clock="a", environment="hw")
        stage = dict(start, stage="main", begin=20, finish=30)
        self.assertEqual(check_stage(stage, "main", start, 20), 30)
        for field in (dict(clock="b"), dict(begin=19), dict(stage="repeat"), dict(builds={"changed": True})):
            with self.assertRaises(ValueError):
                check_stage(dict(stage, **field), "main", start, 20)


class Results(unittest.TestCase):
    def test_rates_and_accounting(self):
        row = sample()
        self.assertEqual(metrics(row, "none"), dict(rate=2e8, speed=2.4e8, success_rate=1.5e8,
                         success=.75, limit=Fraction(1, 5), contended=True))
        for k in ("rounds", "calls", "success", "limits"):
            bad = deepcopy(row)
            bad["workers"][0]["counts"][k] += 1
            with self.assertRaises(ValueError):
                metrics(bad, "none")
        row["workers"][0]["counts"]["retried"] = row["counts"]["retried"] = 3
        with self.assertRaises(ValueError):
            metrics(row, "none")

    def test_coordinated_bad_counts(self):
        row = sample()
        row["workers"][0]["counts"]["rounds"] = row["counts"]["rounds"] = 4
        with self.assertRaises(ValueError):
            metrics(row, "none")
        row = sample()
        row["workers"][0]["counts"]["attempts"] -= 1
        row["workers"][1]["counts"]["attempts"] += 1
        with self.assertRaises(ValueError):
            metrics(row, "none")

    def test_latency_requires_complete_requests(self):
        row = sample()
        row["latency"]["request"] = histogram(0, None)
        latency(row, True)
        row["latency"]["request"] = histogram(1, 1)
        with self.assertRaises(ValueError):
            latency(row, True)
        row["case"]["mode"] = "all"
        row["latency"].update(all=histogram(5, 12), committed=histogram(4, 10), request=histogram(4, 20))
        self.assertEqual(metrics(row, "request"), dict(request_p99_ns=20))
        with self.assertRaises(ValueError):
            latency(row, False)
        for n, ns in ((5, 20), (4, 5)):
            row["latency"]["request"] = histogram(n, ns)
            with self.assertRaises(ValueError):
                latency(row, True)
        row["counts"]["limits"] = 0
        row["latency"].update(committed=histogram(5, 12), request=histogram(5, 13))
        with self.assertRaises(ValueError):
            latency(row, True)

    def test_pair_before_median_and_use_point_differences(self):
        a = {i: dict(speed=i, success=0.5, limit=None, call_p99_ns=20) for i in range(1, 13)}
        b = {i: dict(speed=12, success=0.625, limit=.01, call_p99_ns=10) for i in reversed(a)}
        result = compare(a, b)
        self.assertEqual(result["speed"], (12/6+12/7)/2)
        self.assertEqual(result["speed_third"], 12/10)
        self.assertEqual(result["speed_tenth"], 12/3)
        self.assertEqual(result["success"], 0.125)
        self.assertIsNone(result["limit"])
        self.assertEqual(result["speed_wins"], 11)
        self.assertEqual(result["call_p99_ns_wins"], 12)
        del b[1]
        with self.assertRaises(ValueError):
            compare(a, b)

    def test_mutex_screen_requires_all_layouts_and_real_conflicts(self):
        delta = Fraction(99, 100) - Fraction(100, 100)
        rows = [dict(layout=l, speed=1.04, speed_third=1.01, success=delta, conflict_blocks=6)
                for l in LAYOUTS]
        rows[0]["speed_third"] = 1.0
        self.assertTrue(qualifies(rows))
        for change in (dict(speed=1.03), dict(success=-.011), dict(conflict_blocks=5), dict(speed_third=1)):
            self.assertFalse(qualifies([*rows[:2], dict(rows[2], **change)]))
        with self.assertRaises(ValueError):
            qualifies(rows[:2])
