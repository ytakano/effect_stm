"""Check log identity, access order and the published trace cross-checks."""

from hashlib import sha256
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

from . import opportunities as opp
from .opportunities import MAX, SLOTS, WRITE, WRITES


def pack(*words):
    return struct.pack(f"<{len(words)}I", *words)


def trace(*transactions):
    return pack(len(transactions)) + b"".join(pack(len(ops), MAX, *ops) for ops in transactions)


class Opportunities(unittest.TestCase):
    def test_aliases_forwarding_and_previous_lap(self):
        data = trace([0, 0, WRITE, 0, WRITE, 0], [64])
        self.assertEqual(opp.scan(data), dict(
            transactions=2, commit_read_only=1, commit_one_write=1, commit_update=1,
            operations=7, update_operations=6, reads=5, forwarded=2, slot_first=2,
            slot_hits=1, cas_attempts=1, finalize=1, revalidate=1, saved=1,
            checksum=3*(SLOTS+5) + (SLOTS+3) + 65,
            forwarded_single=2, forwarded_tail=0, forwarded_other=0,
            both_hit_comparisons=2, tail_hit_comparisons=2))

    def test_forwarded_positions_at_short_and_full_lengths(self):
        for length in (1, 2, 4, 15, 16, WRITES):
            slots = list(reversed(range(length)))
            writes = [WRITE | slot for slot in slots]
            tail_first = slots[-1:] + slots[:-1]
            for slot in {slots[0], slots[length // 2], slots[-1]}:
                with self.subTest(length=length, slot=slot):
                    counts = opp.scan(trace([*writes, slot]))
                    self.assertEqual(counts["forwarded"], 1)
                    self.assertEqual(counts["forwarded_single"], int(length == 1))
                    self.assertEqual(counts["forwarded_tail"], int(length > 1 and slot == slots[-1]))
                    self.assertEqual(counts["forwarded_other"], int(slot != slots[-1]))
                    self.assertEqual(counts["both_hit_comparisons"], slots.index(slot) + 1)
                    self.assertEqual(counts["tail_hit_comparisons"], tail_first.index(slot) + 1)

    def test_blind_overwrite_misses_and_transaction_boundaries(self):
        # Slot 3 is the sole entry, then the first of three even after an overwrite.
        # Both misses in the first transaction and the read in the next are shared.
        counts = opp.scan(trace([WRITE | 3, 3, WRITE | 1, WRITE | 2, WRITE | 3, 3, 2, 0, 4],
                                [2, WRITE | 2, 2]))
        self.assertEqual((counts["slot_first"], counts["cas_attempts"], counts["commit_update"]),
                         (3, 4, 1))
        self.assertEqual(counts["forwarded"], 4)
        self.assertEqual((counts["forwarded_single"], counts["forwarded_tail"],
                          counts["forwarded_other"]), (2, 1, 1))
        self.assertEqual(counts["both_hit_comparisons"], 1 + 1 + 3 + 1)
        self.assertEqual(counts["tail_hit_comparisons"], 1 + 2 + 1 + 1)

    def test_only_same_slot_with_shared_read_and_no_other_entries(self):
        for ops in ([WRITE, 0], [64, WRITE, 0], [0, 64, WRITE], [0, WRITE, WRITE | 64]):
            with self.subTest(ops=ops):
                counts = opp.scan(trace(ops, [], [0, WRITE]))
                self.assertEqual(counts["commit_read_only"], 1)
                self.assertEqual(counts["commit_one_write"], 1 if (WRITE | 64) in ops else 2)
                self.assertEqual((counts["commit_update"], counts["update_operations"]), (1, 2))

    def test_replay_format_and_capacity(self):
        writes = [WRITE | i for i in range(WRITES)]
        self.assertEqual(opp.scan(trace([*writes, WRITE]))["cas_attempts"], WRITES)
        self.assertEqual(opp.scan(pack(1, 2, 0, WRITE, 0))["forwarded"], 1)
        for data in (b"", b"12345", pack(0), pack(1, MAX, MAX), pack(1, 2, 0, 0, WRITE)[:-4],
                     pack(1, 2, 1, 0, WRITE), pack(1, 1, 1, 0), trace([SLOTS]), trace([WRITE | SLOTS]),
                     trace([*writes, WRITE | WRITES]), trace([]) + pack(0)):
            with self.subTest(size=len(data)), self.assertRaises(ValueError):
                opp.scan(data)
        with patch.object(opp, "MAX_BYTES", 8), self.assertRaisesRegex(ValueError, "size"):
            opp.scan(trace([]))

    def test_manifest_hash_mapping_and_diagnostics(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            inputs = {}
            for layout, data in (("dense", trace([0, WRITE])), ("permuted", trace([64, WRITE | 64]))):
                name = f"sample.{layout}"
                path = root / f"{name}.bin"
                path.write_bytes(data)
                counts = opp.scan(data)
                inputs[name] = dict(sha256=sha256(data).hexdigest(), source_sha256="a"*64,
                                    **{key: counts[key] for key in opp.CHECKS})
            (root / "access.csv").write_text(
                "case,view,site,read_only,reads,writes,forwarded,sha256\n"
                f"sample,fused,all,0,1,1,0,{'a'*64}\n")

            def publish():
                (root / "provenance.json").write_text(opp.encode(dict(inputs=inputs)))
                (root / "inputs.json").write_text(opp.encode(inputs))

            def row():
                return next(opp.rows(root, root, ["sample"], dense=True))

            publish()
            self.assertEqual(row()["commit_update"], 1)
            (root / "inputs.json").write_text("{}")
            with self.assertRaisesRegex(ValueError, "manifest"):
                row()
            publish()
            path = root / "sample.permuted.bin"
            ref = inputs["sample.permuted"]
            (root / "provenance.json").write_text(opp.encode(dict(inputs={"sample": ref})))
            (root / "inputs.json").write_text(opp.encode({"sample": ref}))
            extra = next(opp.rows(root, root, ["sample"], dense=False))
            self.assertEqual((extra["commit_update"], extra["dense_sha256"]), (1, ""))
            publish()
            for key in opp.CHECKS:
                with self.subTest(key=key), self.assertRaisesRegex(ValueError, key):
                    opp.checked(path, dict(ref, **{key: ref[key]+1}))
            other = trace([64, WRITE])
            path.write_bytes(other)
            with self.assertRaisesRegex(ValueError, "hash"):
                row()
            # Both traces pass their individual diagnostics but disagree about identity.
            ref.update(sha256=sha256(other).hexdigest(), checksum=65)
            publish()
            with self.assertRaisesRegex(ValueError, "mapping"):
                row()
