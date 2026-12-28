"""Exercise the replay protocol with mock binaries and independent paired times."""

from collections import Counter
import csv
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import trials
else:
    import trials


class Trials(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.output = self.root / "out"
        for name in trials.FEATURES:
            (self.root / name).write_text(name)
        record = dict(sources=trials.sources(), features=trials.FEATURES,
                      binaries={v: trials.digest(self.root / v) for v in trials.FEATURES})
        (self.root / "build.json").write_text(json.dumps(record))
        self.inputs = {}
        for case, mapping in trials.CONDITIONS:
            name = f"{case}.{mapping}"
            path = self.root / f"{name}.bin"
            path.write_text(name)
            self.inputs[name] = dict(sha256=trials.digest(path), source_sha256="a" * 64,
                                     transactions=1, checksum=37, slot_first=2, slot_hits=2,
                                     revalidate=5, saved=4, finalize=2, cas_attempts=1,
                                     suffix_rereads=1, suffix_saved=2, initial_2a=1, initial_saved=2)
        (self.root / "inputs.json").write_text(json.dumps(self.inputs))
        self.counts = Counter()

    def replay(self, args, **changes):
        exe, path, mode, kind, rounds = args
        name = exe.name
        row = dict(ordered=name in ("ordered", "pick", "reuse"), compact=name == "compact",
                   pick=name == "pick", reread=name == "reuse", mode=mode,
                   transactions=1, rounds=int(rounds), checksum=37)
        if kind == "diag":
            self.assertEqual(rounds, "1")
            hit = int(mode == "marked")
            used = 2 if name == "reuse" else hit
            link = 1 if mode == "linked" else 2
            row.update(slot_first=2, slot_hits=2, slot=3, position_hits=hit, rereads=used,
                       pending=0, link=link, revalidate=5 - 2 * used, revalidate_calls=4 - used,
                       finalize=2, loop_prepared=0, loop_extensions=0, prefetched=0,
                       cas_attempts=1, scanned_entries=10 + link - 2 * used)
        else:
            self.assertEqual(kind, "time")
            key = path, name, mode
            index = self.counts[key]
            self.counts[key] += 1
            if mode == "normal" and name == "ordered":
                index //= 2  # baseline and control share the exact same command
            ns = [100] * 4 + [400] * 4 if mode == "normal" else [50] * 3 + [100] * 2 + [800] * 3
            row.update(elapsed_ns=ns[index] * int(rounds))
        return json.dumps({**row, **changes}).encode()

    def test_balanced_order_and_paired_medians(self):
        orders = [trials.order(i) for i in range(8)]
        self.assertEqual(orders[0], ["baseline", "position", "reuse_link", "compact",
                                     "link", "pick", "control", "reuse"])
        for column in zip(*orders):
            self.assertCountEqual(column, trials.VARIANTS)
        self.assertEqual(len({pair for row in orders for pair in zip(row, row[1:])}), 56)
        with patch.object(trials.os, "sched_getaffinity", return_value={2}), \
                patch.object(trials.subprocess, "check_output", side_effect=self.replay) as run:
            trials.measure(self.root, self.root, self.output)
            self.assertEqual(run.call_count, 8 * 8 * 9)
            with self.assertRaises(FileExistsError):
                trials.measure(self.root, self.root, self.output)
        record = json.loads((self.output / "provenance.json").read_text())
        self.assertEqual(record["cpu"], 2)
        self.assertEqual(record["inputs"], self.inputs)
        for name, size in (("diagnostics", 64), ("blocks", 512), ("medians", 64)):
            path = self.output / f"{name}.csv"
            self.assertEqual(record["tables"][path.name], trials.digest(path))
            with path.open() as stream:
                rows = list(csv.DictReader(stream))
            self.assertEqual(len(rows), size)
            if name == "diagnostics":
                for row in rows:
                    if row["variant"] in ("link", "reuse_link"):
                        self.assertEqual((row["mode"], row["position_hits"], row["link"]),
                                         ("linked", "0", "1"))
            if name == "blocks":
                self.assertEqual([int(r["rounds"]) for r in rows[::128]], [512, 24, 3, 1])
                self.assertEqual([r["variant"] for r in rows[:64]], sum(orders, []))
            if name == "medians":
                for row in rows:
                    if row["variant"] == "position":
                        self.assertEqual([float(row[k]) for k in
                                          ("ns", "speed", "speed_min", "speed_max", "wins")],
                                         [100, 1.5, 0.5, 4, 4])
                    if row["variant"] == "baseline":
                        self.assertEqual([float(row[k]) for k in ("position_speed", "position_min",
                                                                 "position_max", "position_wins")],
                                         [0.75, 0.25, 2, 3])

    def test_link_only_shortens_lookup(self):
        expected = self.inputs["bayes-small.dense"]
        with patch.object(trials.subprocess, "check_output", side_effect=self.replay):
            diag = {v: trials.invoke(self.root, self.root, expected, v, "diag", 1)
                    for v in trials.VARIANTS}
        for key, variants, delta in (("link", ("reuse",), 1), ("link", ("link",), 1),
                                     ("link", ("link", "reuse_link"), 2),
                                     ("pending", ("reuse_link",), 1), ("slot", ("link",), 1)):
            bad = {v: row.copy() for v, row in diag.items()}
            for v in variants:
                bad[v][key] += delta
                bad[v]["scanned_entries"] += delta
            with self.subTest(key=key, variants=variants), self.assertRaisesRegex(ValueError, key):
                trials.compare_diagnostics("dense", bad, expected, None)

    def test_invalid_split_counts(self):
        for change in (dict(suffix_rereads=3), dict(suffix_saved=0), dict(suffix_saved=5),
                       dict(initial_2a=0), dict(initial_2a=2), dict(initial_2a=True),
                       dict(initial_saved=3), dict(initial_saved=-1)):
            invalid = {k: {**v, **change} for k, v in self.inputs.items()}
            (self.root / "inputs.json").write_text(json.dumps(invalid))
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "invalid input"):
                trials.preflight(self.root, self.root)

    def test_reject_marked_variants_falling_back_to_baseline(self):
        # Preserve flags and mode but return the baseline's otherwise consistent counters.
        def fallback(cmd):
            return self.replay(cmd, position_hits=0, rereads=0, revalidate=5,
                               revalidate_calls=4, scanned_entries=12)

        expected = self.inputs["bayes-small.dense"]
        with patch.object(trials.subprocess, "check_output", side_effect=fallback):
            for variant in ("compact", "pick"):
                with self.subTest(variant=variant), self.assertRaisesRegex(ValueError, "diagnostics"):
                    trials.invoke(self.root, self.root, expected, variant, "diag", 1)

    def test_cross_checks_for_no_selection_and_slot_permutation(self):
        expected = dict(self.inputs["bayes-small.dense"], initial_2a=0, initial_saved=0)
        with patch.object(trials.subprocess, "check_output", side_effect=self.replay):
            dense = {v: trials.invoke(self.root, self.root, expected, v, "diag", 1)
                     for v in trials.VARIANTS}
        permuted = {v: dict(row, pending=1, scanned_entries=row["scanned_entries"] + 1)
                    for v, row in dense.items()}
        trials.compare_diagnostics("permuted", permuted, expected, dense)
        permuted["pick"]["pending"] += 1
        permuted["pick"]["scanned_entries"] += 1
        with self.assertRaisesRegex(ValueError, "pick differs"):
            trials.compare_diagnostics("permuted", permuted, expected, dense)
        permuted["compact"]["slot"] += 1
        permuted["compact"]["scanned_entries"] += 1
        with self.assertRaisesRegex(ValueError, "between mappings"):
            trials.compare_diagnostics("permuted", permuted, self.inputs["bayes-small.dense"], dense)

    def test_refuse_changed_files_before_launch(self):
        with patch.object(trials.subprocess, "check_output") as run:
            with patch.object(trials.os, "sched_getaffinity", return_value={1, 2}), \
                    self.assertRaisesRegex(ValueError, "one CPU"):
                trials.measure(self.root, self.root, self.output)
            for name in ("pick", "yada-large.permuted.bin"):
                path = self.root / name
                data = path.read_bytes()
                path.write_bytes(b"changed")
                with patch.object(trials.os, "sched_getaffinity", return_value={2}), \
                        self.assertRaises(ValueError):
                    trials.measure(self.root, self.root, self.output)
                path.write_bytes(data)
            self.assertFalse(self.output.exists())
            run.assert_not_called()

    def test_reject_inconsistent_result(self):
        for variant, kind, changes in (
            ("position", "diag", dict(position_hits=0)),
            ("position", "diag", dict(revalidate=2, scanned_entries=9)),
            ("baseline", "diag", dict(revalidate=4, scanned_entries=11)),
            ("reuse", "diag", dict(rereads=1, revalidate_calls=3, revalidate=3, scanned_entries=10)),
            ("link", "diag", dict(rereads=1, revalidate_calls=3, revalidate=3, scanned_entries=9)),
            ("reuse_link", "diag", dict(position_hits=1)),
            ("reuse_link", "diag", dict(rereads=1, revalidate_calls=3, revalidate=3, scanned_entries=9)),
            ("pick", "diag", dict(cas_attempts=True)),
            ("pick", "diag", dict(ordered=False)),
            ("pick", "diag", dict(revalidate=2, scanned_entries=9)),
            ("compact", "diag", dict(revalidate=4, scanned_entries=11)),
            ("compact", "diag", dict(slot_first=3)),
            ("control", "time", dict(checksum=0)),
            ("control", "time", dict(elapsed_ns=0)),
            ("control", "time", dict(rounds=1.0)),
        ):
            with self.subTest(changes=changes), patch.object(
                trials.subprocess, "check_output", side_effect=lambda cmd: self.replay(cmd, **changes)
            ), self.assertRaises(ValueError):
                trials.invoke(self.root, self.root, self.inputs["bayes-small.dense"], variant, kind, 1)


if __name__ == "__main__":
    unittest.main()
