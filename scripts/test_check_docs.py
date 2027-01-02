"""Regression tests for the local documentation graph."""

from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from check_docs import check


class GuideLinks(unittest.TestCase):
    def validate(self, pages):
        with TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for name, body in pages.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(body, encoding="utf-8")
            return check({root / name for name in pages}, root)

    def test_headings_and_reports(self):
        errors = self.validate({
            "README.md": "[Guide](docs/#api-の使い方-1)\n[Report](report.html#sample)",
            "docs/README.md": "# `API` の使い方\n## API の使い方\n[Home](../README.md)",
            "report.html": '<section class="figure" id="sample"></section>',
        })
        self.assertEqual(errors, [])

    def test_missing_file_and_anchor(self):
        errors = self.validate({
            "README.md": "[Missing](lost.md)\n[Moved](#obsolete)\n"
                         "`[sample](ignored.md)`\n```rust\n[example](ignored.md)\n```",
        })
        self.assertEqual(errors, [
            "README.md:1: missing target lost.md",
            "README.md:2: missing anchor #obsolete",
        ])

    def test_archive_does_not_replace_an_index(self):
        errors = self.validate({
            "README.md": "[History](plan/README.md)",
            "plan/README.md": "[Old](archive/old.md)",
            "plan/archive/old.md": "[Guide](../../guide.md)",
            "guide.md": "[Self](guide.md)",
        })
        self.assertEqual(errors, ["guide.md: unreachable from README.md"])

    def test_package_links_to_main(self):
        base = "https://github.com/ytakano/effect_stm"
        errors = self.validate({
            "README.md": f"[Crate]({base}/tree/main/crates/stm)",
            "crates/stm/README.md": (
                f"[Guide]({base}/blob/main/docs/guide.md#usage)\n"
                f"[Missing]({base}/blob/main/docs/old.md)\n"
                f"[Historical]({base}/blob/v0.1/docs/old.md)"
            ),
            "docs/guide.md": "## Usage",
        })
        self.assertEqual(errors, [
            f"crates/stm/README.md:2: missing target {base}/blob/main/docs/old.md",
        ])


if __name__ == "__main__":
    unittest.main()
