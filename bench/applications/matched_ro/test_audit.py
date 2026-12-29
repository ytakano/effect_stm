"""Synthetic folded transaction bodies for the updates STAMP audit."""
from importlib.util import module_from_spec, spec_from_file_location
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from bench.stamp import test_audit as original


class AliasAudit(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        directory = Path(cls.enterClassContext(tempfile.TemporaryDirectory()))
        source = directory/"bench/stamp/audit.py"
        source.parent.mkdir(parents=True)
        shutil.copyfile(original.audit.__file__, source)
        subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "-"], cwd=directory,
                       input=Path(__file__).with_name("audit.patch").read_bytes(), check=True)
        spec = spec_from_file_location("updates_audit", source)
        cls.audit = module_from_spec(spec)
        spec.loader.exec_module(cls.audit)
        base = original.audit.BACKENDS[-1]
        cls.split, cls.pair = (base.replace("History>", f"History<true, true, false, true, false, false, false{tail}>>")
                               for tail in (", true", ", true, true"))
        cls.audit.BACKENDS += (cls.split, cls.pair)

    def folded(self, app="intruder", tx="consumed", reverse=False):
        with patch.object(original, "audit", self.audit):
            data = original.fixture()
        prefix = f"<stm_bench::stamp::{app}::tx::{tx}::Call<".encode()
        names = [m[3] for m in self.audit.NM.finditer(data["symbols"]) if m[3].startswith(prefix)]
        visible, hidden = [next(n for n in names if b.encode() in n) for b in (self.split, self.pair)]
        if reverse:
            visible, hidden = hidden, visible
        entries = self.audit._entries(data["symbols"], self.audit.NM, {visible, hidden})
        old, new = (b"%x" % entries[name][0] for name in (hidden, visible))
        for kind in ("symbols", "link"):
            data[kind] = b"".join(line.replace(old, new) if hidden in line else line
                                  for line in data[kind].splitlines(True))
        bodies = data["assembly"].split(b"\n\n")
        data["assembly"] = b"\n\n".join(body.replace(b"call "+old+b" <", b"call "+new+b" <")
                                        for body in bodies if not body.startswith(old + b" <"))
        return data, visible, hidden

    def test_either_label_and_both_call_sites(self):
        for app, tx in (("intruder", "consumed"), ("kmeans", "load")):
            for reverse in (False, True):
                data, visible, hidden = self.folded(app, tx, reverse)
                result = self.audit._check(**data)
                self.assertEqual(result["direct_calls"], 168 + 2*21)
                for name in (visible, hidden):
                    broken = b"".join(line.replace(b"call ", b"nop ") if name in line else line
                                      for line in data["assembly"].splitlines(True))
                    with self.assertRaisesRegex(RuntimeError, "missing direct"):
                        self.audit._check(**dict(data, assembly=broken))

    def test_missing_labels_wrong_sizes_and_unrelated_bodies(self):
        data, visible, hidden = self.folded()
        for name in (visible, hidden):
            for fields in (("symbols",), ("link",), ("symbols", "link")):
                broken = {k: data[k].replace(name, b"other") for k in fields}
                with self.assertRaisesRegex(RuntimeError, "missing STAMP symbol"):
                    self.audit._check(**(data | broken))
        for field in ("symbols", "link"):
            data[field] = b"".join(line.replace(b" 80 ", b" 81 ") if hidden in line else line
                                   for line in data[field].splitlines(True))
        with self.assertRaisesRegex(RuntimeError, "missing STAMP disassembly"):
            self.audit._check(**data)
        # A different start cannot be justified by the visible label even
        # when the size and the hidden Store's direct target both agree.
        data, _, hidden = self.folded()
        addr = self.audit._entries(data["symbols"], self.audit.NM, {hidden})[hidden][0]
        for field in ("symbols", "link", "assembly"):
            data[field] = b"".join(line.replace(b"%x" % addr, b"deadbeef") if hidden in line else line
                                   for line in data[field].splitlines(True))
        with self.assertRaisesRegex(RuntimeError, "missing STAMP disassembly"):
            self.audit._check(**data)
        data, visible, _ = self.folded()
        with self.assertRaisesRegex(RuntimeError, "missing STAMP disassembly"):
            self.audit._check(**dict(data, assembly=data["assembly"].replace(visible, b"unknown")))
        data, _, _ = self.folded("intruder", "assemble")
        with self.assertRaisesRegex(RuntimeError, "missing STAMP disassembly"):
            self.audit._check(**data)
