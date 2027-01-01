import unittest
from collections import Counter
from .stats import counters, diagnostics, histogram, index, interval, paired, pooled, repetition_ratios


def row(*ns):
    bins = Counter(index(t) for t in ns)
    return {"hist": dict(n=len(ns), sum=sum(ns), min=min(ns, default=None),
                         max=max(ns, default=None), bins=sorted(bins.items())),
            "elapsed_ns": max(ns, default=1)}


class Tests(unittest.TestCase):
    def test_all_bit_boundaries(self):
        for exponent in range(64):
            for x in (2**exponent-1, 2**exponent, 2**(exponent+1)-1):
                i = index(x)
                a, b = interval(i)
                self.assertLessEqual(a, x)
                self.assertLessEqual(x, b)
                self.assertEqual(index(a), i)
                self.assertEqual(index(b), i)
                self.assertLessEqual(b-a, a/256)
        self.assertEqual(interval(index(511)), (511, 511))
        self.assertEqual(interval(index(513)), (512, 513))

    def test_tukey_outliers_and_type_7(self):
        for mode in ("tx", "task"):
            s = pooled([row(x) for x in [1, 2, 3, 4, 100]], mode)
            self.assertEqual((s["q1"], s["median"], s["q3"]), (2, 3, 4))
            self.assertEqual((s["lower"], s["upper"], s["outliers"]), (1, 4, 1))
            self.assertEqual((s["mean"], s["p95"]), (22, 80.8))
        self.assertEqual(pooled([row(1, 2, 3, 4)], "tx")["q1"], 1.75)
        self.assertEqual(pooled([row(513)], "tx")["median"], 513)

    def test_weighted_pooling_and_unpaired_loss(self):
        a = {1: row(1, 1, 1, 1), 2: row(99), 3: row(80, 80)}
        b = {1: row(2), 2: row(2), 4: row(4)}
        self.assertEqual(paired(a, b, "tx")["speedup"], .5)
        self.assertEqual(paired(a, b, "task")["speedup"], 25)
        self.assertEqual(paired(a, b, "tx")["pairs"], 2)
        self.assertIsNone(paired({}, b, "task")["speedup"])
        self.assertNotIn("median", pooled([row()], "tx"))

    def test_hit_rates_and_per_attempt_rates_have_distinct_denominators(self):
        first = dict(attempts=6, single_read_hints=3, single_reads=2, prefetches=2,
                     prefetched_words=32, read_only=3, scans=36)
        other = dict(attempts=4, single_read_hints=1, single_reads=1, scans=4)
        d = diagnostics(dict(diagnostics=[first, other]))
        self.assertEqual(d["single_reads_per_attempt"], .3)
        self.assertEqual(d["read_hit_rate"], .75)
        self.assertEqual(d["scans_per_attempt"], 4)
        self.assertIsNone(d["write_hit_rate"])
        self.assertEqual(d["single_writes_per_attempt"], 0)
        for change in (dict(single_reads=4), dict(prefetched_words=33), dict(read_only=7)):
            with self.assertRaisesRegex(ValueError, "accounting"):
                diagnostics(dict(diagnostics=[first | change]))

    def test_repetition_spread_excludes_unpaired_and_zero_denominators(self):
        a = {1: 4, 2: 10, 3: 10, 4: 3, 5: 2, 6: None}
        b = {1: 2, 2: 10, 3: 20, 4: 0, 6: 100, 7: 2}
        self.assertEqual(repetition_ratios(a, b), dict(ratio_pairs=3, faster=1, equal=1,
                                                       slower=1, ratio_q1=.75, ratio_median=1,
                                                       ratio_q3=1.5))
        self.assertIsNone(repetition_ratios({}, b)["ratio_q3"])

    def test_reject_corruption(self):
        h = row(20, 50)["hist"]
        for change in (dict(n=4), dict(sum=0), dict(min=12), dict(bins=[(20, 1), (20, 1)])):
            with self.assertRaises(ValueError):
                histogram(h | change)

    def test_extrema_inside_one_bucket(self):
        for n, total in ((1, 512), (2, 1026)):
            with self.assertRaises(ValueError):
                histogram(dict(n=n, sum=total, min=512, max=513, bins=[[512, n]]))
        self.assertEqual(histogram(row(512, 513)["hist"]), {512: 2})

    def test_denominators(self):
        w = dict(requests=10, completed=10, calls=12, limits=2, hit_limit=1, members=2,
                 active=6, eligible=3, leaders=1, batches=1, followers=2, alternate_cas=2, alternate_join=1)
        r = counters([{"workers": [w, w]}], "multi", "tx")
        self.assertEqual((r["limit_rate"], r["eligible_rate"], r["members_rate"]), (.1, .25, 1/6))
        self.assertEqual((r["alternate_rate"], r["group_size"]), (.5, 3))
        self.assertEqual(r["active_rate"], .5)
        self.assertNotIn("wait_ns", counters([{"workers": [w]}], "multi", "task"))
        self.assertNotIn("eligible", counters([{"workers": [w]}], "ss", "tx"))
        self.assertIsNone(r["mean_wait_ns"])
        self.assertNotIn("limit_rate", counters([{"workers": [w]}], "mutex", "task"))
        result = counters([{"workers": [dict(w, max_calls=2), dict(w, max_calls=3)]}], "ss", "tx")
        self.assertEqual(result["max_calls"], 3)
