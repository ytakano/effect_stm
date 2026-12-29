"""Validate probe accounting and reject inconsistent runner output."""

import json
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import probe
else:
    import probe


class Probe(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.trace = self.root / "bayes-small.dense.bin"
        # Revisits at 15, 16 and 17 observations. Ignore a pending read
        # and discard all observations before the last transaction.
        ops = [*range(15), 1, 15, 0, 1 << 31, 0, 17, 15]
        words = [2, len(ops), 0, *ops, 1, 0, 15]
        self.trace.write_bytes(struct.pack(f"<{len(words)}I", *words))
        inputs = {"bayes-small.dense": dict(
            transactions=2, checksum=35, slot_first=18, slot_hits=3, cas_attempts=1,
            revalidate=184, saved=48, finalize=17, suffix_rereads=3, suffix_saved=48,
            sha256=probe.digest(self.trace))}
        manifest = self.root / "inputs.json"
        manifest.write_text(json.dumps(inputs))
        ref = self.root / "reference.json"
        ref.write_text(json.dumps(dict(inputs=inputs, inputs_sha256=probe.digest(manifest))))
        reference = patch.object(probe, "REFERENCE", ref)
        reference.start()
        self.addCleanup(reference.stop)

    def test_pinned_inputs_build_and_prefix(self):
        for program in probe.PROGRAMS:
            for variant in probe.FEATURES:
                (self.root / f"{program}-{variant}").write_text(variant)
        (self.root / "replay.rs").write_text(probe.adapt_replay())
        record = dict(sources=probe.sources(), features=probe.FEATURES, binaries=probe.hashes(self.root))
        (self.root / "build.json").write_text(json.dumps(record))
        info = probe.preflight(self.root, self.root)
        self.assertEqual(info["prefix"]["bayes-small.dense"], dict(rereads=2, saved=33))
        self.trace.write_bytes(b"")
        with self.assertRaisesRegex(ValueError, "changed graph"):
            probe.preflight(self.root, self.root)
        (self.root / "probe-prefix").write_text("wrong binary")
        with self.assertRaisesRegex(ValueError, "changed build"):
            probe.preflight(self.root, self.root)

    def test_graph_prefix_and_time(self):
        args = (self.root, self.root, "prefix", "bayes-small", "dense")
        base = dict(ordered=True, reread=False, reuse_min=16, reuse_mode="prefix",
                    pick=False, compact=False, mode="normal", transactions=2, checksum=35)
        diag = dict(base, rounds=1, slot_first=18, slot_hits=3, slot=5, pending=1, link=1,
                    position_hits=0, rereads=2, revalidate=151, revalidate_calls=19, finalize=17,
                    cas_attempts=1, scanned_entries=175, loop_prepared=0, loop_extensions=0, prefetched=0)
        timed = dict(base, rounds=512, elapsed_ns=17)
        with patch.object(probe.subprocess, "check_output") as run:
            for row, diagnostic in ((diag, True), (timed, False)):
                run.return_value = json.dumps(row)
                self.assertEqual(probe.graph(*args, diagnostic), row)
                self.assertEqual(run.call_args.args[0][2:], ["normal", "diag" if diagnostic else "time",
                                                            str(row["rounds"])])
            for change in [dict(revalidate=150, scanned_entries=174), dict(position_hits=1),
                           dict(reuse_mode="capacity"), dict(reuse_min=15), dict(scanned_entries=174)]:
                run.return_value = json.dumps({**diag, **change})
                with self.assertRaises(ValueError):
                    probe.graph(*args, True)
            for change in [dict(rounds=1), dict(elapsed_ns=0), dict(elapsed_ns=True),
                           dict(ordered=1), dict(checksum=34), dict(mode="marked")]:
                run.return_value = json.dumps({**timed, **change})
                with self.assertRaises(ValueError):
                    probe.graph(*args, False)

    def test_capacity_and_prefix_boundaries(self):
        for case, n, p in (("tail-16", 16, 15), ("tail-17", 17, 16)):
            for variant in probe.FEATURES:
                reuse = int(variant in ("capacity", "always") or (variant == "prefix" and p == 16))
                entries = p * (p - 1) // 2 + p * (1 - reuse)
                row = dict.fromkeys(probe.COUNTERS, 0)
                row.update(case=case, ordered=True, reread=variant == "always", reuse_min=16,
                           reuse_mode=variant if variant in ("capacity", "prefix") else "off",
                           n=n, period=p, read_cap=n, requests=1, checksum=2, slot_first=p,
                           slot_hits=1, slot=1, rereads=reuse, revalidate=entries,
                           revalidate_calls=n - reuse, scanned_entries=entries + 1)
                probe.check_synthetic(row, case, variant, True)
                for key in (*probe.COUNTERS, "read_cap", "checksum", "requests"):
                    with self.subTest(key=key, variant=variant), self.assertRaises(ValueError):
                        probe.check_synthetic({**row, key: row[key] + 1}, case, variant, True)

    def test_synthetic_missing_or_duplicate_rows(self):
        row = dict(case="unique-8", ordered=True, reread=False, reuse_mode="off", reuse_min=16,
                   n=8, period=8, read_cap=8, requests=60000, checksum=60000, elapsed_ns=99)
        probe.check_synthetic(row, "unique-8", "ordered", False)
        with patch.object(probe.subprocess, "check_output") as run:
            for lines in [[], [row], [row, row], [dict(row, checksum=1)], [dict(row, elapsed_ns=0)]]:
                run.return_value = "\n".join(map(json.dumps, lines))
                with self.assertRaises(ValueError):
                    probe.synthetic(self.root, "ordered", False)


if __name__ == "__main__":
    unittest.main()
