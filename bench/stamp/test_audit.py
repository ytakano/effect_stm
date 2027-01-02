"""Regression checks for the STAMP release evidence, without a build dependency."""

import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import audit
else:
    import audit


def fixture(inline=False):
    names, edges = audit._expected()
    if inline:
        names = {name for name in names if not name.startswith(b"<stm_bench::stamp::kmeans::tx::add::")}
        for targets in edges.values():
            targets.intersection_update(names)
    starts = {name: 0x1000 + i * 0x100 for i, name in enumerate(sorted(names))}
    rows, symbols, bodies = [], [], []
    for name, address in starts.items():
        rows.append(f"{address:x} {address:x} 80 1 ".encode() + name + b" (.llvm.17)\n")
        symbols.append(f"{address:x} 80 t ".encode() + name + b"\n")
        bodies.append(f"{address:x} <".encode() + name + b">:\n")
        bodies.append(f" {address:x}: push %rbp\n".encode())
        for i, target in enumerate(sorted(edges.get(name, ()))):
            bodies.append(f" {address + 1 + 5*i:x}: call {starts[target]:x} <".encode() + target + b">\n")
        bodies.append(b"\n")
    tree = (b"stm-bench v0\neffect-stm-core v0\neffect-stm-spi v0\n"
            b"effect-stm-backends v0\neffect-stm-delegation v0\n")
    return dict(tree=tree, link=b"".join(rows), symbols=b"".join(symbols), assembly=b"".join(bodies))


class Evidence(unittest.TestCase):
    def test_matrix_and_edges(self):
        data = fixture()
        self.assertEqual(audit._check(**data), {"entries": 300, "direct_calls": 168})
        self.assertIn(b"::vacation::tx::reserve::Call<stm_backends::global::GlobalLock, 147456", data["symbols"])
        self.assertIn(b"::run_report::<stm_bench::stamp::labyrinth::tx::copy_grid::Call", data["symbols"])

    def test_inlining_keeps_typed_delegation_and_map_agreement(self):
        data = fixture(inline=True)
        self.assertEqual(audit._check(**data), {"entries": 292, "direct_calls": 160})
        data["link"] = fixture()["link"]
        with self.assertRaises(RuntimeError):
            audit._check(**data)

    def test_legacy_names_only_for_historical_baseline(self):
        data = fixture()
        data["tree"] = b"stm-bench v0\nstm v0\nstm-spi v0\nstm-backends v0\nstm-delegation v0\n"
        with self.assertRaisesRegex(RuntimeError, "incomplete STAMP dependency tree"):
            audit._check(**data)
        self.assertEqual(audit._check(**data, legacy=True)["entries"], 300)

    def test_forbidden_dependencies_and_empty_evidence(self):
        data = fixture()
        for key in data:
            for extra in (b"stm-reference v0", b"effect-stm-macros v0",
                          b"libstm_compiler-abcd.rlib", b"stm_ir::Instruction"):
                with self.subTest(key=key, extra=extra), self.assertRaises(RuntimeError):
                    audit._check(**{**data, key: data[key] + extra})
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                audit._check(**{**data, key: b""})

    def test_stale_missing_or_duplicate_evidence(self):
        data = fixture()
        for key, invalid in (
                ("tree", data["tree"].replace(b"effect-stm-delegation", b"other")),
                ("link", data["link"].replace(b" 80 ", b" 81 ", 1)),
                ("symbols", data["symbols"] + data["symbols"].splitlines()[0]),
                ("symbols", data["symbols"].replace(b"::kmeans::", b"::missing::", 1)),
                ("assembly", data["assembly"].replace(b"call ", b"nop ", 1)),
                ("assembly", data["assembly"].replace(b"1000: push", b"1001: push", 1)),
                ("assembly", data["assembly"].replace(b"::intruder::", b"::missing::", 1))):
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                audit._check(**{**data, key: invalid})

    def test_missing_or_changing_artifact(self):
        data = fixture()
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "stm-bench"
            with self.assertRaises(RuntimeError):
                audit.audit(binary)
            binary.write_bytes(b"first")
            binary.with_suffix(".map").write_bytes(data["link"])

            def changed(tool, *args, **kwargs):
                if tool == "objdump":
                    binary.write_bytes(b"second")
                return {"cargo": data["tree"], "nm": data["symbols"], "objdump": data["assembly"]}[tool]

            with patch.object(audit, "_run", side_effect=changed), self.assertRaisesRegex(RuntimeError, "changed"):
                audit.audit(binary)


if __name__ == "__main__":
    unittest.main()
