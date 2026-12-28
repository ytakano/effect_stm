"""Exercise the preflight gate without executing any measurement program."""
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from unittest import TestCase, main
from unittest.mock import patch

from bench.applications.records import decode, encode, seal
import gate
import screen


class Gate(TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.receipt = self.root/"preflight.json"
        self.run = self.enterContext(patch("gate.subprocess.run"))
        self.enterContext(patch("gate.print"))
        for filename in ("comparison.json", "filtered.json"):
            (self.root/filename).write_text("same contents")

    def preflight(self, variants, code=0, driver="filtered"):
        log = "".join(f"{self.root}/bin/{v}/stm-bench 100 one-round checks passed\n" for v in variants)
        self.run.return_value = subprocess.CompletedProcess([], code, stdout=log)
        gate.launch(driver, self.root, "preflight")

    def test_pass_and_forward(self):
        self.preflight(screen.VARIANTS, driver="screen")
        for stage in ("synthetic", "main", "direct", "guard", "confirm"):
            gate.launch("screen", self.root, stage)
            self.assertEqual(self.run.call_args.args[0][-3:], [screen.HERE/"screen.py", self.root, stage])
        gate.launch("screen", self.root, "main", ["aa"])
        self.assertEqual(self.run.call_args.args[0][-2:], ["main", "aa"])

    def test_filtered_run(self):
        self.preflight(("baseline", screen.TRIPLE))
        gate.launch("filtered", self.root, "run")
        self.assertEqual(self.run.call_args.args[0][-3:], [screen.HERE/"filtered.py", self.root, "run"])

    def test_failed_retry_invalidates_success(self):
        variants = ("baseline", screen.TRIPLE)
        self.preflight(variants)
        with self.assertRaises(subprocess.CalledProcessError):
            self.preflight(variants, code=1)
        for wrong in (variants[:1], variants[::-1], ("baseline", "ordered"), variants+variants):
            with self.assertRaises(ValueError):
                self.preflight(wrong)
            self.assertFalse(self.receipt.exists())
        self.run.reset_mock()
        with self.assertRaises(ValueError):
            gate.launch("filtered", self.root, "run")
        self.run.assert_not_called()

    def test_reject_wrong_driver_stale_build_and_modified_receipt(self):
        self.preflight(("baseline", screen.TRIPLE))
        self.run.reset_mock()
        with self.assertRaises(ValueError):
            gate.launch("screen", self.root, "synthetic")
        manifest = self.root/"filtered.json"
        manifest.write_text("changed")
        with self.assertRaises(ValueError):
            gate.launch("filtered", self.root, "run")
        manifest.write_text("same contents")
        self.receipt.write_text(self.receipt.read_text().replace("100 one-round", "99 one-round"))
        with self.assertRaises(ValueError):
            gate.launch("filtered", self.root, "run")
        self.run.assert_not_called()

    def test_no_retroactive_preflight(self):
        (self.root/"quick").mkdir()
        with self.assertRaises(ValueError):
            self.preflight(screen.VARIANTS, driver="screen")
        self.run.assert_not_called()
        self.assertFalse(self.receipt.exists())

    def test_unrelated_and_modified_records_survive_retry(self):
        self.preflight(screen.VARIANTS, driver="screen")
        foreign = self.receipt.read_text()
        self.run.reset_mock()
        for text in ("unrelated", "[]", encode(seal(dict(owner="another tool"))), foreign,
                     encode(dict(decode(foreign), driver="filtered"))):
            self.receipt.write_text(text)
            with self.assertRaises(ValueError):
                self.preflight(("baseline", screen.TRIPLE))
            self.assertEqual(self.receipt.read_text(), text)
        self.run.assert_not_called()

    def test_symlinks_survive_retry(self):
        self.preflight(("baseline", screen.TRIPLE))
        target = self.receipt.rename(self.root/"target")
        original = target.read_bytes()
        self.receipt.symlink_to(target)
        self.run.reset_mock()
        for stage in ("preflight", "run"):
            with self.assertRaises(ValueError):
                gate.launch("filtered", self.root, stage)
            self.assertEqual(self.receipt.readlink(), target)
            self.assertEqual(target.read_bytes(), original)
        target.rename(self.root/"moved")
        with self.assertRaises(ValueError):
            gate.launch("filtered", self.root, "preflight")
        self.assertEqual(self.receipt.readlink(), target)
        self.run.assert_not_called()


if __name__ == "__main__":
    main()
