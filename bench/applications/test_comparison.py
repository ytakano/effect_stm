import unittest
from collections import Counter

from .cdf import distances
from .comparison import comparisons
from .report import AXES
from .scaling import parallel_width, throughput


def row(method, rep, wall, copies, status="ok"):
    return dict(dict.fromkeys(AXES), case="social", size=64, shape="ring", prob=0,
                method=method, workers=1, rep=rep, copies=copies, wall_ms=wall,
                rss_mib=wall, trajectories_s=copies*1000/wall, status=status)


class ComparisonTests(unittest.TestCase):
    def test_stage_model_requires_whole_waves_of_candidates(self):
        result = parallel_width({"1":2, "7":1, "8":1},7)
        self.assertEqual((result["work"],result["stages"],result["single_fraction"]), (17,4,.5))
        self.assertEqual(result["unit_steps"], 5)
        self.assertEqual(result["unit_speedup"], 17/5)
        self.assertEqual(parallel_width({"1":10},7)["unit_speedup"],1)
        self.assertEqual(parallel_width({"2":10},1)["unit_speedup"],1)

    def test_independent_throughput_requires_matched_groups(self):
        points = [dict(row("ss-auto", rep, wall, n),seed=rep,initial_seed=42)
                  for rep,wall,n in [(0,1,1),(0,2,7),(1,3,1),(1,3,7)]]
        self.assertEqual(throughput(points)[0]["ratio"], (3.5+7)/2)
        with self.assertRaisesRegex(ValueError, "missing"):
            throughput(points[:-1])
        points[1]["seed"] = 5
        with self.assertRaisesRegex(ValueError,"seeds"):
            throughput(points)

    def test_supremum_uses_both_supports(self):
        groups = {"ss-auto": Counter({0: 2, 10: 2}), "kasim": Counter({1: 1, 2: 1})}
        self.assertEqual(distances(groups), {"ss-auto":0, "kasim":.5})
        with self.assertRaises(ValueError):
            distances({"kasim":Counter({1:2})})

    def test_external_ratios_use_copies_and_complete_pairs_only(self):
        points = [row("ss-auto",0,1,1),row("ss-auto",1,4,1),row("ss-auto",2,8,1,"retry_limit"),
                  row("mod",0,4,1),row("mod",1,2,1),row("mod",2,24,1),
                  row("mod",0,50,7),row("ss-auto",0,10,7)]
        one, seven = comparisons(points)
        self.assertEqual((one["pairs"],one["wall_ms_ratio"], one["trajectories_s_ratio"]), (2,2.25,2.25))
        self.assertEqual((one["wall_ms_delta"],one["rss_mib_delta"]), (-.5,-.5))
        self.assertEqual(seven["wall_ms_ratio"],5)
        self.assertIsNone(seven["process_ms_ratio"])
        mem = comparisons(points, resources_only=True)[0]
        self.assertNotIn("wall_ms_ratio",mem)
        self.assertNotIn("trajectories_s_ratio",mem)
        self.assertIn("group_rss_mib_pairs",mem)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            comparisons(points+points)
        with self.assertRaisesRegex(ValueError, "unmatched"):
            comparisons(points[1:])
