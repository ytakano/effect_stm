"""Exercise the WM3 source, binary and audit gates without running a benchmark."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import variants as v
else:
    import variants as v


class Variants(unittest.TestCase):
    def test_expected_patch_and_attestation(self):
        sources, markers = set(), set()
        for name in v.IDS:
            with self.subTest(name=name):
                patch_files, diff, record = v.expected(name)
                sources.add(v.checksum(record["tested"]))
                markers.add(v.pool_source(patch_files))
                self.assertEqual(bool(diff), name != "baseline")
                if name != "baseline":
                    calls = [line for line in diff.splitlines()
                             if line.startswith("+") and "release_store::<H>" in line]
                    self.assertEqual(len(calls), 1)
                self.assertEqual({k for k, source in record["tested"].items()
                                  if source != record["copied"][k]}, set(map(str, patch_files)))
        self.assertEqual(len(sources), len(v.IDS))
        self.assertEqual(len(markers), len(v.IDS))

    def test_wm2_scope(self):
        for name in ("dctl", "dcotl"):
            self.assertEqual(v.specification(name, False)["widths"], [32])
            with self.assertRaises(ValueError):
                v.specification(name, True)
        for name in ("2plsf-segmented", "tl2+global", "other"):
            with self.assertRaises(ValueError):
                v.specification(name, False)

    def test_wm2_rejects_changed_inputs(self):
        with patch.object(v, "wm2_records", return_value={}):
            with self.assertRaisesRegex(ValueError, "WM2"):
                v.specification("tl2", False)
        records = v.wm2_records()
        for path in ("verification/weak-memory/locks.md",
                     "verification/weak-memory/variants/run.py",
                     "crates/stm-backends/src/tl2.rs"):
            self.assertIn(path, records)
            changed = records | {path: "0" * 64}
            with self.subTest(path=path), patch.object(v, "wm2_records", return_value=changed):
                with self.assertRaisesRegex(ValueError, "WM2"):
                    v.specification("tl2", False)

    def test_pool_runtime_tree_requires_current_package_names(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            (out / "expanded.rs").touch()
            tree = out / "tree.txt"
            names = ("stm-bench", "stm-workloads", "effect-stm-core", "effect-stm-backends",
                     "effect-stm-spi", "effect-stm-host", "effect-stm-alloc", "effect-stm-sync")
            text = "".join(f"{name} v0.1.0\n" for name in names)
            tree.write_text(text)
            with patch.object(v, "check_expansion"), patch.object(v.g05, "check_paths"):
                v.check_g05(out, False)
                for name in ("stm-host", "stm-alloc"):
                    tree.write_text(text.replace(f"effect-{name}", name))
                    with self.assertRaisesRegex(ValueError, "incomplete runtime dependency tree"):
                        v.check_g05(out, False)

    def test_missing_segment_symbol_or_disassembly(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            for diagnostic in (False, True):
                paths = v.segment_paths(diagnostic)
                self.assertEqual(len(paths), 11)
                self.assertEqual(sum("stm_alloc::pool::PoolStore<" in x for x in paths), 5)
                names = sorted(v.g05.expected_paths(diagnostic, True)) + sorted(paths)
                for name, row in [
                    ("symbols.txt", "{:x} 1 t {}\n"),
                    ("link.map", "{:x} 0 1 1 {}\n"),
                    ("disassembly.txt", "{:x} <{}>:\n"),
                ]:
                    (out / name).write_text("".join(row.format(i, sym) for i, sym in enumerate(names)))
                v.g05.check_paths(out, diagnostic, True, segment=paths)
                for name in ("symbols.txt", "link.map", "disassembly.txt"):
                    path = out / name
                    content = path.read_text()
                    path.write_text(content[:content.rfind("\n", 0, -1)])
                    with self.assertRaises(SystemExit):
                        v.g05.check_paths(out, diagnostic, True, segment=paths)
                    path.write_text(content)

    def test_modified_diff_and_evidence(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = v.folder(root, "tl2", False)
            out.mkdir(parents=True)
            _, diff, record = v.expected("tl2")
            spec = v.specification("tl2", False)
            v.write(out / "inputs.json", record)
            (out / "candidate.patch").write_text(diff)
            metadata = {"conditions": "profile", "generator_id": "c" * 64}
            manifest = dict(spec=spec, profile=v.SMOKE, build={"build_id": "a" * 64, "build": metadata},
                            hashes={"stm-bench": "b" * 64}, source_sha256=v.checksum(record["copied"]),
                            patched_sha256=v.checksum(record["tested"]))
            v.write(out / "manifest.json", manifest)
            with patch.object(v, "inspect", return_value=manifest):
                self.assertEqual(v.verify(root, "tl2", False)["g05"], "smoke")
                with self.assertRaisesRegex(ValueError, "ineligible"):
                    v.approval(out, manifest)
                (out / "candidate.patch").write_text("")
                with self.assertRaisesRegex(ValueError, "variant or source"):
                    v.verify(root, "tl2", False)
            (out / "candidate.patch").write_text(diff)
            with patch.object(v, "inspect", return_value=manifest | {"hashes": {}}):
                with self.assertRaisesRegex(ValueError, "modified build"):
                    v.verify(root, "tl2", False)

    def test_wrong_elf_marker_before_running_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            artifact = dict(features=["explicit-layout", "pool-evaluation", "version32"],
                            profile={"test": False, "opt_level": "3"})
            v.write(out / "artifact.json", artifact)
            (out / "cargo.jsonl").touch()
            (out / "stm-bench").write_bytes(b"\x7fELF" + v.pool_source({}).encode())
            with patch.object(v.g05, "check_messages", return_value=artifact):
                with self.assertRaisesRegex(ValueError, "POOL_SOURCE"):
                    v.inspect(out, v.specification("tl2", False), {}, {})

    def test_compiled_candidate_and_profile_must_match(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            for name in v.EVIDENCE:
                (out / name).touch()
            artifact = dict(features=["explicit-layout", "pool-evaluation", "version32"],
                            profile={"test": False, "opt_level": "1"})
            (out / "artifact.json").write_text(json.dumps(artifact))
            marker = v.pool_source({})
            binary = out / "stm-bench"
            binary.write_bytes(b"\x7fELF" + marker.encode())
            spec = v.specification("baseline", False)
            conditions = f'revision={spec["revision"]}\nPROFILE="release"\nOPT_LEVEL="1"\n'
            metadata = dict(conditions=conditions, version64=True, version32=True, diagnostic=False,
                            binary_sha256=v.g05.sha256(binary))
            info = dict(candidate="baseline", pool_source=marker, build=metadata, build_id="d" * 64)
            record = dict(copied={}, tested={})
            with (patch.object(v.g05, "check_messages", return_value=artifact),
                  patch.object(v.g05, "writer_id_bits", return_value={"dctl-bounded-64": 64}),
                  patch.object(v.subprocess, "check_output", side_effect=lambda cmd: json.dumps(info))):
                self.assertEqual(v.inspect(out, spec, record, v.SMOKE)["build"], info)
                with self.assertRaisesRegex(ValueError, "modified executable"):
                    v.inspect(out, spec, record, v.SMOKE, "0" * 64)
                with self.assertRaisesRegex(ValueError, "profile"):
                    v.inspect(out, spec, record, {})
                info["candidate"] = "global"
                with self.assertRaisesRegex(ValueError, "identity"):
                    v.inspect(out, spec, record, v.SMOKE)

    def test_manual_review_requires_the_correct_elf(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            sha = "f" * 64
            manifest = dict(profile={}, hashes={"stm-bench": sha})
            for name in v.EVIDENCE:
                (out / name).touch()
            v.write(out / "manifest.json", manifest)
            review = out / "review.md"
            for text in (sha, "reviewed " + "0" * 64):
                review.write_text(text)
                with self.assertRaisesRegex(ValueError, "notes"):
                    v.approval(out, manifest)
            review.write_text("reviewed " + sha)
            self.assertEqual(v.approval(out, manifest)["result"], "pass")


if __name__ == "__main__":
    unittest.main()
