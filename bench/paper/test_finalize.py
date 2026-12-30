import contextlib
import io
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from . import finalize
from .archive import inspect, read, record_round, save
from .report import export
from .test_stats import row


class Finalization(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name)
        self.root = self.base/"smoke"
        self.published = self.base/"published"
        self.data = {"summary.csv": [dict(x=3)]}
        save(self.root/"manifest.gz", dict(stage="smoke", format=2))
        r = row(2, 4) | dict(case=dict(mode="tx"), status="complete", traces=["evidence"])
        record_round(self.root, dict(ordinal=0, row=r))
        self.bins, = (self.root/"histograms").glob("*.gz")
        self.hist = read(self.bins)
        self.permanent = self.root/"rounds"/"000000.gz"

    def finish(self, verify=False):
        with patch.object(finalize, "reconstruct", return_value=self.data), \
                contextlib.redirect_stdout(io.StringIO()):
            finalize.finish(self.base, "smoke", self.published, verify)

    def publish(self):
        with contextlib.redirect_stdout(io.StringIO()):
            export(self.data, self.published)

    def test_check_before_cleanup_and_resume(self):
        self.publish()
        original = self.permanent.read_bytes()
        self.finish()
        self.assertFalse(self.bins.exists())
        self.assertEqual(original, self.permanent.read_bytes())
        with self.assertRaisesRegex(ValueError, "finalized"):
            inspect(self.root)
        self.finish(verify=True)
        save(self.bins, self.hist)
        with self.assertRaisesRegex(ValueError, "interrupted"):
            self.finish(verify=True)
        self.finish()
        self.assertFalse(self.bins.exists())
        self.permanent.write_bytes(b"bad")
        with self.assertRaisesRegex(ValueError, "changed evidence"):
            self.finish(verify=True)

    def test_no_deletion_with_unknown_files_or_wrong_result(self):
        self.publish()
        result = self.published/"summary.csv"
        result.write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "recomputation"):
            self.finish()
        self.publish()
        extra = self.bins.with_name("unrelated.gz")
        extra.write_bytes(b"other")
        with self.assertRaisesRegex(ValueError, "unrecognized"):
            self.finish()
        self.assertFalse((self.root/"seal.gz").exists())
        self.assertEqual(extra.read_bytes(), b"other")
        self.assertEqual(read(self.bins), self.hist)

    def test_interrupted_cleanup_requires_the_same_publication(self):
        self.publish()
        self.finish()
        save(self.bins, self.hist)
        (self.published/"summary.csv").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "changed publication"):
            self.finish()
        self.assertTrue(self.bins.exists())
