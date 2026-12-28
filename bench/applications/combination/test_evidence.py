from copy import deepcopy
from unittest import TestCase, main

import evidence
import tail


class Observations(TestCase):
    def test_separate_modes_and_paired_success_rate(self):
        row = dict(case=dict(mode="none", app="labyrinth"), rate=100, success_rate=75,
                   counts=dict(units=20, success=15, conflicts=10, attempts=60, calls=50, limits=1),
                   details=dict(reroutes=3, searches=23))
        counters = evidence.observations(row)
        self.assertEqual(counters["success_fraction"], .75)
        self.assertEqual(counters["success_per_s"], 75)
        self.assertEqual(counters["reroutes_per_unit"], .15)
        self.assertEqual(counters["calls_per_unit"], 2.5)
        self.assertEqual(counters["limit_fraction"], .02)
        self.assertNotIn("p99_ns", counters)
        latency = evidence.observations(dict(case=dict(mode="all"), latency=dict(all=dict(p50=4, p95=6, p99=9))))
        sample = dict(counters, **latency)
        trials = [dict(left=dict(sample, success_per_s=a), right=dict(sample, success_per_s=b))
                  for a, b in [(1, 2), (2, 3), (3, 1)]]
        result = evidence.describe(trials)
        self.assertEqual(result["success_speed"], 1.5)
        self.assertEqual((result["left_success_per_s"], result["right_success_per_s"]), (2, 2))
        self.assertEqual(result["right_p99_ns"], 9)
        del trials[-1]["right"]["p99_ns"]
        with self.assertRaisesRegex(ValueError, "missing observation"):
            evidence.describe(trials)


class Tail(TestCase):
    def test_alternation_and_distinct_variants(self):
        plan = list(tail.plan())
        self.assertEqual(len(plan), 3+2*12*3)
        for index, (label, variant) in enumerate(tail.COMPARISONS):
            self.assertEqual(plan[3+24*index:7+24*index], [
                (label+"-left", 1, "original"), (label+"-right", 1, variant),
                (label+"-right", 2, variant), (label+"-left", 2, "original")])

    def test_immediate_repeats_are_not_unique_appends(self):
        original = [tail.updates.expected(c, tail.TRIPLE, True) for c in tail.updates.CASES]
        for name, slot, repeated, hits in [("original", 4223, 131, 65), ("advance", 4098, 2211, 1),
                                           ("filter", 4161, 131, 65)]:
            values = deepcopy(original)
            values[-1].update(slot=slot, scanned_entries=8320+slot)
            values.append(dict(case="adjacent", m=64, requests=1, checksum=4290, compact=True, ordered=True,
                               position=True, loop_prefetch=True, position_hits=hits, revalidate=2081, link=0,
                               pending=0, loop_prepared=0, prefetched=0, cas_attempts=0, slot=repeated,
                               rereads=66, scanned_entries=2081+repeated))
            tail.checked(values, name, True)
            for wrong in set(tail.PATCHES)-{name}:
                with self.assertRaises(ValueError):
                    tail.checked(values, wrong, True)
            values[-1]["slot"] += 1
            with self.assertRaises(ValueError):
                tail.checked(values, name, True)


if __name__ == "__main__":
    main()
