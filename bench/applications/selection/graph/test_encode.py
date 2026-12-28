"""Synthetic input and oracle checks for both replay layouts."""

import hashlib
import json
from pathlib import Path
import struct
import tempfile
import unittest

if __package__:
    from . import encode
    from .test_profile_access import read, write
else:
    import encode
    from test_profile_access import read, write


class Encode(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.source = Path(temp.name)
        self.output = self.source / "out"

    def capture(self, transactions):
        cases = {}
        for case in encode.profile.CASES:
            site = 1414 if case.startswith("bayes") else 228
            lines = [json.dumps(dict(site=site, ops=ops, split=split)) + "\n"
                     for ops, split in transactions]
            raw = "".join(lines).encode()
            (self.source / f"{case}.jsonl").write_bytes(raw)
            kinds = [op[0] for ops, _ in transactions for op in ops]
            cases[case] = dict(sha256=hashlib.sha256(raw).hexdigest(), complete=True,
                               args=encode.profile.capture.CASES[case].split(),
                               transactions=len(lines), reads=kinds.count("R"), writes=kinds.count("W"))
        manifest = dict(revision=encode.profile.REVISION, cases=cases)
        (self.source / "manifest.json").write_text(json.dumps(manifest))
        return cases

    def test_fused_binary_and_fixed_point_checksums(self):
        pair = [["R", 0, "TMlist_iter_hasNext"], ["R", 0, "TMlist_iter_next"]]
        cases = self.capture([
            ([], None),
            (pair + [read(1)] + pair + [write(0), read(0), write(0)], 3),
            ([read(0), read(1), write(0), read(0)], None),
        ])
        encode.run(self.source, self.output)
        inputs = json.loads((self.output / "inputs.json").read_text())
        self.assertEqual(len(inputs), 8)
        for case, meta in cases.items():
            for layout, x, y in [("dense", 0, 1), ("permuted", 197, 630)]:
                name = f"{case}.{layout}"
                put = 0x80000000 | x
                raw = (self.output / f"{name}.bin").read_bytes()
                self.assertEqual(raw, struct.pack(
                    "<17I", 3, 0, 0xffffffff, 6, 2, x, y, x, put, x, put,
                    4, 0xffffffff, x, y, put, x,
                ))
                # Last write at index 8 sets x to 1033. Reads at indices
                # 4 and 6 observe writes at indices 3 and 5 respectively.
                self.assertEqual(inputs[name], dict(
                    sha256=hashlib.sha256(raw).hexdigest(), source_sha256=meta["sha256"],
                    transactions=3, slot_first=4, slot_hits=1, revalidate=4, saved=2,
                    suffix_rereads=1, suffix_saved=2, initial_2a=0, initial_saved=0,
                    finalize=4, cas_attempts=2, checksum=3 * 1033 + 1028 + 1030 + 2 * (y + 1),
                ))
        with self.assertRaises(FileExistsError):
            encode.run(self.source, self.output)

    def test_marker_never_fused_away(self):
        ops = [["R", 0, "TMlist_iter_hasNext"], ["R", 0, "TMlist_iter_next"]]
        self.assertEqual(encode.fuse(ops, 1), ([0, 0], 1))
        self.assertEqual(encode.fuse(ops, 0), ([0], 0))

    def test_invalid_marker_capacity_and_hash(self):
        for ops, split in [([write(0), read(0)], 0),
                           (list(map(read, range(1025))), None),
                           (list(map(write, range(257))), None)]:
            self.capture([(ops, split)])
            with self.assertRaises(ValueError):
                encode.run(self.source, self.output)
            self.assertFalse(self.output.exists())
        self.capture([([read(0)], None)])
        path = self.source / "yada-large.jsonl"
        path.write_bytes(path.read_bytes().replace(b'"read"', b'"other"'))
        with self.assertRaisesRegex(ValueError, "sha256"):
            encode.run(self.source, self.output)
        self.assertFalse(self.output.exists())

    def test_inclusive_limits_and_low_bit_equivalence(self):
        self.capture([(list(map(read, range(1024))) + list(map(write, range(256))), None)])
        encode.run(self.source, self.output)
        inputs = json.loads((self.output / "inputs.json").read_text())
        self.assertEqual(inputs["bayes-small.dense"]["cas_attempts"], 256)
        slots = encode.LAYOUTS["permuted"]
        self.assertEqual(set(slots), set(range(1024)))
        self.assertEqual(len({s % 64 for s in slots[:64]}), 64)
        for i, slot in enumerate(slots):
            self.assertEqual(slot % 64, slots[i % 64] % 64)


if __name__ == "__main__":
    unittest.main()
