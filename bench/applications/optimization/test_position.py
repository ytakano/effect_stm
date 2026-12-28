"""Independent formulas and boundary cases for the speculative reserve model."""
import unittest

from . import position


def histogram(engine, frequencies):
    return dict(comparison="aa", side="left", engine=engine, input_sha256="a" * 64,
                index="none", reread="False", successful=str(sum(frequencies.values())),
                **{f"m{i}": str(frequencies.get(i, 0)) for i in range(217)})


class Position(unittest.TestCase):
    def test_every_length_matches_log_order_and_independent_comparison_counts(self):
        for m in range(217):
            with self.subTest(m=m):
                slots, heads = position.accesses(m, "ss-grouped")
                self.assertEqual(position.accesses(m, "ss"), (slots, []))
                self.assertEqual(len(slots), 3 * m)
                self.assertEqual(len(set(slots)), 3 * m)
                self.assertEqual(len(heads), 3 * m)
                self.assertEqual(len(set(heads)), m + (m + 3) // 4)
                head_cost = 0
                for i in range(m):
                    row, offset = divmod(i, 4)
                    start = 216 + row * 8
                    pair = start + offset * 2
                    self.assertEqual(slots[3*i:3*i+3], [pair, pair + 1, i])
                    self.assertEqual(heads[3*i:3*i+3], [start, start, i])
                    # Each completed block appends one candidate head and
                    # four distinct grid heads. Count from one in each scan.
                    head_cost += 2 * (5*row + 1) + (5*row + 2 + offset)
                self.assertEqual(position.second_pass(slots), (3*m*(3*m + 1)//2, 3*m))
                self.assertEqual(position.second_pass(heads), (head_cost, 3*m))
                if m:
                    for stream in (slots, heads):
                        active = list(dict.fromkeys(stream))
                        last = len(active) - 1
                        key = active[last]
                        self.assertEqual(position.lookup(active, key, last + 1), (last, 1))
                        self.assertEqual(position.lookup(active, key, last + 2), (last, last + 1))
                        self.assertEqual(position.lookup(active, key, 1), (last, last + 2))

    def test_position_encoding_out_of_range_mismatch_and_absence(self):
        self.assertEqual(position.encode(0), 1)
        self.assertEqual(position.encode(65534), 65535)
        self.assertEqual(position.lookup(range(65536), 65534, 65535), (65534, 1))
        self.assertEqual(position.lookup(range(65536), 65535, 65536), (65535, 65536))
        for invalid in (-1, 65535, 65536, 1 << 64, True, 1.0):
            self.assertEqual(position.encode(invalid), 0)
        self.assertEqual(position.lookup([], 42, 1), (None, 0))
        for entries in ([216, 217, 0], [216, 0]):
            for hint in (-1, 0, len(entries) + 1, 65536, True):
                self.assertEqual(position.lookup(entries, 0, hint), position.lookup(entries, 0))
            self.assertEqual(position.lookup(entries, 42, 1), (None, len(entries) + 1))
            # The prior attempt's tail must not satisfy the new lookup.
            self.assertEqual(position.lookup(entries[:-1], 0, len(entries)), (None, len(entries) - 1))
        for invalid in (-1, 217, True, 1.0, 1 << 64):
            with self.assertRaises(ValueError):
                position.accesses(invalid, "ss")

    def test_aggregate_weights_only_the_baseline_and_counts_zero_word_successes(self):
        cell = histogram("ss", {0: 2, 1: 1, 4: 3})
        grouped = histogram("ss-grouped", {0: 1, 5: 2, 216: 1})
        rows = position.compare(iter([grouped, dict(cell, side="right"), cell,
                                      dict(grouped, comparison="index")]))
        direct, shared = rows
        self.assertEqual(tuple(direct), tuple(shared))
        self.assertEqual((direct["engine"], shared["engine"]), ("ss", "ss-grouped"))
        self.assertEqual((direct["successful"], direct["sum_m"]), (6, 13))
        self.assertEqual((direct["slot_linear"], direct["slot_checked"]), (6 + 3*78, 39))
        self.assertEqual((direct["group_linear"], direct["group_checked"]), (0, 0))
        self.assertEqual((direct["slot_hint_bytes"], direct["both_hint_bytes"]), (1296, 1296))
        self.assertEqual((shared["successful"], shared["sum_m"]), (4, 226))
        self.assertEqual((shared["slot_linear"], shared["slot_checked"]), (2*120 + 210276, 678))
        self.assertEqual((shared["group_linear"], shared["group_checked"]), (2*41 + 87048, 678))
        self.assertEqual((shared["slot_hint_bytes"], shared["both_hint_bytes"]), (1296, 2592))
        for row in rows:
            self.assertEqual(row["scope"], "success_second_pass_model")
            self.assertEqual(row["linear_total"], row["slot_linear"] + row["group_linear"])
            self.assertEqual(row["slot_only_total"], row["slot_checked"] + row["group_linear"])
            self.assertEqual(row["checked_total"], row["slot_checked"] + row["group_checked"])
            self.assertEqual(row["saved"], row["linear_total"] - row["checked_total"])

    def test_malformed_or_mismatched_histograms_stop_comparison(self):
        cell = histogram("ss", {0: 64})
        grouped = histogram("ss-grouped", {216: 64})
        self.assertEqual(position.compare([cell, grouped])[0]["linear_total"], 0)
        incomplete = dict(cell)
        del incomplete["m216"]
        for rows in ([], [cell], [cell, grouped, cell], [incomplete, grouped],
                     [dict(cell, m217="0"), grouped], [dict(cell, successful="63"), grouped],
                     [dict(cell, m0="65", successful="65"), grouped],
                     [dict(cell, m0="-1"), grouped], [dict(cell, m0="64.0"), grouped],
                     [dict(cell, input_sha256="b"*64), grouped], [dict(cell, reread="True"), grouped],
                     [cell, dict(grouped, index="hints")], [cell, dict(grouped, side="right")]):
            with self.assertRaises(ValueError):
                position.compare(rows)
