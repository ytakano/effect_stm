"""Synthetic transaction tests for the graph access model."""

import csv
import hashlib
import json
from pathlib import Path
import tempfile
import unittest

if __package__:
    from . import profile_access as profile
else:
    import profile_access as profile


def read(cell):
    return ["R", cell, "read"]


def write(cell):
    return ["W", cell, "write"]


def observe(ops, split=None, *, fuse=False):
    tx = {"site": 1414, "ops": ops, "split": split}
    _, ops, split = profile.decode(json.dumps(tx), "bayes")
    row, marker = profile.Access(), profile.Split()
    row.observe(ops, split, marker, fuse=fuse)
    return row, marker


class Model(unittest.TestCase):
    def test_pending_overrides_old_observation_and_does_not_grow_read_set(self):
        ops = [read(0), read(1), write(0), read(0), write(0), write(2), read(2),
               read(1), read(3), read(1)]
        row, marker = observe(ops, 8)
        self.assertEqual(row, profile.Access(
            transactions=1, reads=7, writes=3, first_reads=3, rereads=2, forwarded=2,
            tx_first=1, tx_reread=1, tx_forwarded=1, max_r=3, max_w=2,
            read_entries=1 + 2 + 2 + 3, saved_entries=2 + 3, commit_entries=3,
        ))
        self.assertEqual(marker, profile.Split(
            transactions=1, with_pending=1, with_duplicate=1,
            sum_l=2, max_l=2, sum_d=2, max_d=2,
            suffix_rereads=1, suffix_entries=5, suffix_saved=3,
        ))

    def test_pick_at_entry_uses_first_duplicate_and_strict_threshold(self):
        for prefix, initial, early, d in [
            ([], 0, 0, 0), ([0, 1], 0, 0, 0), ([0, 0, 1], 1, 0, 1),
            ([0, 1, 1, 2], 1, 0, 2), ([0, 0, 1, 1, 2], 1, 1, 1),
        ]:
            with self.subTest(prefix=prefix):
                ops = list(map(read, prefix)) + [read(0), read(0)]
                row, marker = observe(ops, len(prefix))
                length = len(set(prefix))
                saved = 2 * length if prefix else 1
                self.assertEqual(row.commit_entries, 0)
                self.assertEqual(marker.sum_l, length)
                self.assertEqual(marker.sum_d, d)
                self.assertEqual(marker.initial_2a, initial)
                self.assertEqual(marker.early_2a, early)
                self.assertEqual(marker.suffix_saved, saved)
                self.assertEqual(marker.initial_saved, initial * saved)
                self.assertEqual(marker.early_saved, early * saved)

    def test_writes_after_marker_only_change_subsequent_reads(self):
        ops = [read(0), read(0), read(1), read(2), write(0), read(0), read(1)]
        _, marker = observe(ops, 4)
        self.assertEqual(marker.early_2a, 1)
        self.assertEqual(marker.early_saved, 3)
        self.assertEqual(marker.suffix_rereads, 1)
        _, marker = observe(ops, 5)
        self.assertEqual(marker.with_pending, 1)
        self.assertEqual(marker.initial_2a, 0)
        self.assertEqual(marker.early_2a, 0)

    def test_fusion_preserves_boundary_and_ignores_other_pairs(self):
        check = ["R", 0, "TMlist_iter_hasNext"]
        advance = ["R", 0, "TMlist_iter_next"]
        ops = [check, advance, read(1), check, advance, check, advance]
        raw, a = observe(ops, 4)
        fused, b = observe(ops, 4, fuse=True)
        self.assertEqual((raw.reads, raw.rereads, a.sum_d, a.suffix_saved), (7, 5, 1, 6))
        self.assertEqual((fused.reads, fused.rereads, b.sum_d, b.suffix_saved), (5, 3, 2, 4))
        for other in ([check, read(0), advance], [check, ["R", 1, advance[2]]],
                      [check, write(0), advance], [read(0), advance], [advance, check]):
            self.assertEqual(observe(other), observe(other, fuse=True))

    def test_opportunity_weights_by_log_length_at_reread(self):
        functions = profile.defaultdict(profile.Opportunity)
        ops = [["R", 0, "TMlist_iter_hasNext"], ["R", 0, "TMlist_iter_next"]]
        for i in range(1, 128):
            ops.append(read(i))
            if i + 1 in (7, 8, 16, 32, 64, 128):
                ops.append(["R", 0, "lookup"])
            if i + 1 == 16:
                ops.extend([write(1), ["R", 1, "forwarded"]])
        ops.append(["R", 2, "other"])
        profile.Access().observe(ops, None, profile.Split(), fuse=True, opportunities=functions)
        self.assertEqual(set(functions), {"lookup", "other"})
        self.assertEqual(functions["lookup"], profile.Opportunity(
            rereads=6, saved=255, prewrite_saved=31, separated_saved=255, at_least_8=248,
            at_least_16=240, at_least_32=224, at_least_64=192, at_least_128=128,
        ))
        self.assertEqual(functions["other"].saved, 128)
        self.assertEqual(functions["other"].prewrite_saved, 0)

    def test_separated_uses_previous_retained_operation_across_marker(self):
        functions = profile.defaultdict(profile.Opportunity)
        ops = [["R", 0, "TMlist_iter_hasNext"], ["R", 0, "TMlist_iter_next"],
               read(0), read(0), read(1), read(0), write(1), read(0), read(1), read(0)]
        profile.Access().observe(ops, 3, profile.Split(), fuse=True, opportunities=functions)
        self.assertEqual(functions["read"].rereads, 5)
        self.assertEqual(functions["read"].saved, 8)
        self.assertEqual(functions["read"].separated_saved, 6)

    def test_invalid_transaction(self):
        base = {"site": 1414, "ops": [read(0)], "split": 0}
        for invalid in [
            {"site": 228}, {"site": 1414.0}, {"site": 386}, {"split": True},
            {"split": -1}, {"split": 1}, {"ops": [write(0)]},
            {"ops": [read(False)]}, {"ops": [read(0), read(2)]},
            {"ops": [read(-1)]}, {"ops": [["R", 0, ""]]}, {"ops": [["R", 0]]},
            {"ops": [["X", 0, "fn"]]}, {"extra": 1}, {"ops": None},
        ]:
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                profile.decode(json.dumps({**base, **invalid}), "bayes")
        for line in ("", "[]", "{}", '{"site":386,"ops":[],"split":0,"split":null}'):
            with self.assertRaises(ValueError):
                profile.decode(line, "bayes")


class Reports(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.source = Path(temp.name)
        self.output = self.source / "out"
        self.manifest = {"revision": profile.REVISION, "cases": {}}
        for case in profile.CASES:
            marker, other = (1414, 386) if case.startswith("bayes") else (228, 207)
            rows = [
                {"site": marker, "ops": [read(0), read(0)], "split": 1},
                {"site": marker, "ops": [read(0)], "split": None},
                {"site": other, "ops": [read(0), write(0)], "split": None},
                {"site": other, "ops": [], "split": None},
            ]
            data = "".join(json.dumps(row) + "\n" for row in rows).encode()
            (self.source / f"{case}.jsonl").write_bytes(data)
            self.manifest["cases"][case] = dict(
                transactions=4, reads=4, writes=1, sha256=hashlib.sha256(data).hexdigest(),
                complete=True, args=profile.capture.CASES[case].split(),
            )

    def report(self):
        (self.source / "manifest.json").write_text(json.dumps(self.manifest))
        profile.run(self.source, self.output)

    def test_independent_sites_empty_transactions_hash_and_maxima(self):
        self.report()
        with (self.output / "access.csv").open() as stream:
            access = list(csv.DictReader(stream))
        with (self.output / "split.csv").open() as stream:
            splits = list(csv.DictReader(stream))
        with (self.output / "opportunity.csv").open() as stream:
            functions = list(csv.DictReader(stream))
        self.assertEqual(len(functions), 8)
        for case in profile.CASES:
            rows = [r for r in functions if r["case"] == case]
            self.assertEqual([r["function"] for r in rows], ["all", "read"])
            for row in rows:
                self.assertEqual((row["rereads"], row["saved"], row["prewrite_saved"]),
                                 ("1", "1", "1"))
        self.assertEqual((len(access), len(splits)), (24, 8))
        for row in access + splits:
            self.assertEqual(row["sha256"], self.manifest["cases"][row["case"]]["sha256"])
        for row in access:
            if row["site"] == "all":
                self.assertEqual([row[k] for k in ("transactions", "read_only", "first_reads",
                                                   "rereads", "max_r", "max_w")],
                                 ["4", "3", "3", "1", "1", "1"])
            else:
                self.assertEqual(row["transactions"], "2")
        for row in splits:
            self.assertEqual((row["transactions"], row["suffix_saved"]), ("1", "1"))
        with self.assertRaises(FileExistsError):
            self.report()

    def test_reject_swapped_case_metadata_even_with_matching_hashes(self):
        cases = self.manifest["cases"]
        cases["yada-small"], cases["yada-large"] = cases["yada-large"], cases["yada-small"]
        with self.assertRaisesRegex(ValueError, "arguments mismatch"):
            self.report()
        self.assertFalse(self.output.exists())

    def test_reject_incomplete_or_altered_capture_before_output(self):
        meta = self.manifest["cases"]["yada-large"]
        for key, value in [("complete", False), ("transactions", 3), ("sha256", "0" * 64),
                           ("writes", True), ("reads", 0)]:
            previous = meta[key]
            meta[key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                self.report()
            self.assertFalse(self.output.exists())
            meta[key] = previous
        self.manifest["revision"] = "other"
        with self.assertRaises(ValueError):
            self.report()
        self.manifest["revision"] = profile.REVISION
        (self.source / "other.jsonl").touch()
        with self.assertRaises(ValueError):
            self.report()


if __name__ == "__main__":
    unittest.main()
