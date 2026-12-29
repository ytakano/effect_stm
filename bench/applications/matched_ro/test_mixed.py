"""Exercise mixed-input replay without building or running the benchmark."""
import importlib.util
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

HERE = Path(__file__).resolve().parent


class Mixed(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temporary = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temporary.cleanup)
        root = Path(temporary.name)
        for name in ("alias.rs", "alias.py"):
            shutil.copyfile(HERE/name, root/name)
        subprocess.run(["patch", "-s", "-p4", "--batch", "--fuzz=0", "-i", HERE/"mixed.patch"],
                       cwd=root, check=True)
        spec = importlib.util.spec_from_file_location("bench.applications.matched_mixed.alias", root/"alias.py")
        cls.mixed = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.mixed)

    def test_patterns_and_replay(self):
        cases = {
            "alternating": (100000, 100001, 10000200000, 2661109778456076965),
            "random-half": (99849, 99848, 9960663204, 10475967077199184090),
            "random-eighth": (24907, 24908, 2485074684, 15323053052762738546),
        }
        jobs = list(self.mixed.jobs())
        self.assertEqual(len(jobs), 864)
        for pattern, (matches, last, total, fingerprint) in cases.items():
            job = next(j for j in jobs if j["pattern"] == pattern and j["mode"] == "time")
            data = dict(arm=job["arm"], src=0, pattern=pattern, commits=200000, attempts=200000,
                        conflicts=0, elapsed_ns=1000000, sum=total, matches=matches,
                        values=[matches, last]+[0]*63, fingerprint=fingerprint)
            raw = dict(data=data, error="", perf="")
            self.assertEqual(self.mixed.check(job, raw, 2000000), dict(rate=200000000))
            for change in (dict(matches=matches+1), dict(sum=total+1), dict(fingerprint=fingerprint+1),
                           dict(pattern="other"), dict(values=[matches, last+1]+[0]*63)):
                with self.subTest(pattern=pattern, change=change), self.assertRaises(ValueError):
                    self.mixed.check(job, dict(raw, data=dict(data, **change)), 2000000)
