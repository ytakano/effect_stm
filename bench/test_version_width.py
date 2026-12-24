"""Exercise pairing independently of the AOT runner."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from .version_width import indexed, pairs, placement, verified
else:
    from version_width import indexed, pairs, placement, verified


def row(width, backend="tl2-bounded", mode="throughput"):
    versioned = backend != "global-try"
    suffix = "-64" if width == 64 and versioned else ""
    if mode == "diagnostic" and versioned:
        suffix += "-diagnostic"
    return dict(schema_version=8, version_bits=width, backend_version_bits=width if versioned else None,
                writer_id_bits=width if backend in ("dctl-bounded", "dcotl-bounded") else None,
                backend=backend, measured_id=backend + suffix, status="ok", mode=mode,
                workload="transfer", workers=2, max_attempts=8, seed=11, run_order=0,
                input_hash="in", program_hash="p", generator_id="g", requests=20,
                run_id=f"{backend}-{width}", elapsed_ns=width, commits=10)


class WidthTest(unittest.TestCase):
    def test_pair_by_conditions_and_skip_global(self):
        for mode in ("diagnostic", "throughput"):
            narrow = indexed([row(32, "global-try", mode), row(32, mode=mode)], 32)
            wide = indexed([row(64, mode=mode), row(64, "global-try", mode)], 64)
            paired = list(pairs(narrow, wide))
            self.assertEqual(len(paired), 1)
            self.assertEqual(paired[0][0], "tl2-bounded")
            self.assertEqual(paired[0][-1], 2)

    def test_version_comparison_includes_both_writer_widths(self):
        for backend in ("dctl-bounded", "dcotl-bounded"):
            narrow = indexed([row(32, backend)], 32)
            wide = indexed([row(64, backend)], 64)
            self.assertEqual(list(pairs(narrow, wide))[0][6:8], (32, 64))
            for invalid in (None, 32):
                with self.assertRaises(ValueError):
                    indexed([dict(row(64, backend), writer_id_bits=invalid)], 64)
            missing = row(64, backend)
            del missing["writer_id_bits"]
            with self.assertRaises(KeyError):
                indexed([missing], 64)
        with self.assertRaises(ValueError):
            indexed([dict(row(64), writer_id_bits=64)], 64)
        with self.assertRaises(ValueError):
            indexed([dict(row(64), schema_version=6)], 64)

    def test_mixed_or_missing(self):
        for invalid in ([row(64), row(64)], [row(32)], [dict(row(64), backend_version_bits=32)],
                        [dict(row(64), measured_id="tl2-bounded")], [dict(row(64), status="failed")]):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                indexed(invalid, 64)
        for peer in ([], [dict(row(64), seed=7)], [dict(row(64), input_hash="other")],
                     [dict(row(64), run_order=1)], [dict(row(64), run_id=row(32)["run_id"])]):
            with self.subTest(peer=peer), self.assertRaises(ValueError):
                list(pairs(indexed([row(32)], 32), indexed(peer, 64)))

    @patch("subprocess.run")
    def test_verified_requires_complete_local_schedule_and_same_approval(self, run):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            conditions = []
            for width, build_id in [(32, "reviewed"), (64, "unreviewed")]:
                local = row(width)
                scheduled = [local["run_id"], row(width, "global-try")["run_id"]]
                manifest = dict(schema_version=8, schedule=dict(rows=scheduled),
                                config=dict(version_bits=width, writer_id_bits=None, backends=["tl2-bounded"]),
                                build=dict(version64=True, version32=True, binary_sha256="elf"), build_id=build_id,
                                environment=dict(control=None, cpus=[]))
                (root / "runs.jsonl").write_text(json.dumps(local))
                path = root / "manifest.json"
                path.write_text(json.dumps(manifest))
                with self.assertRaisesRegex(ValueError, "every scheduled row"):
                    verified("bin", "elf", root, width)
                scheduled.pop()
                path.write_text(json.dumps(manifest))
                conditions.append(verified("bin", "elf", root, width)[0])
            self.assertNotEqual(*conditions)
            self.assertEqual(run.call_count, 4)

    def test_only_frequency_samples_may_differ(self):
        env = dict(control=None, cpus=[dict(id=0, core=1, frequency_khz=1000)])
        changed = dict(env, cpus=[dict(id=0, core=1, frequency_khz=1100)])
        self.assertEqual(placement(env), placement(changed))
        changed["cpus"][0]["id"] = 2
        self.assertNotEqual(placement(env), placement(changed))
