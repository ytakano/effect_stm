from copy import deepcopy
from html.parser import HTMLParser
from pathlib import Path
from shutil import copyfile, copytree
from tempfile import TemporaryDirectory
from unittest import TestCase, main

import report


class Page(HTMLParser):
    def __init__(self):
        super().__init__()
        self.links = set()
        self.ids = []
        self.rows = []
        self.external = []

    def handle_starttag(self, tag, attrs):
        fields = dict(attrs)
        if "id" in fields:
            self.ids.append(fields["id"])
        if "href" in fields:
            self.links.add(fields["href"])
        if tag == "tr" and "data-candidate" in fields:
            self.rows.append(fields)
        if "src" in fields or tag == "link":
            self.external.append(tag)


class Archive(TestCase):
    def test_can_reproduce_and_navigate_the_archive(self):
        page = Page()
        text = report.render()
        self.assertEqual(report.RESULT.read_text(encoding="utf-8"), text)
        page.feed(text)
        self.assertEqual(len(page.ids), len(set(page.ids)))
        self.assertEqual(page.external, [])
        for link in page.links:
            if link.startswith("#"):
                self.assertIn(link[1:], page.ids)
            else:
                path, _, section = link.partition("#")
                target = report.RESULT.parent/path
                self.assertTrue(target.is_file(), link)
                if section:
                    self.assertIn("## "+section, target.read_text(encoding="utf-8").splitlines())
        self.assertEqual(len(page.rows), 48)
        self.assertEqual(sum(r["data-status"] == "stop" for r in page.rows), 12)
        self.assertEqual({r["data-candidate"] for r in page.rows}, set(report.CANDIDATES))
        self.assertIn("#filter", page.links)
        self.assertIn(report.BASE+"data/filtered/pairs.csv", page.links)
        self.assertIn(report.BASE+"data/resources/footprint.csv", page.links)

    def test_cannot_pool_initial_and_repeated_pairs(self):
        tables = {k: report.read(k) for k in ("pairs", "medians", "decisions")}
        report.check_screen(tables)
        for table, key, value in [("pairs", "first", "right"), ("pairs", "p99", "nan"),
                                  ("medians", "speed", "1.9"), ("decisions", "screen", "stop"),
                                  ("decisions", "issues", "limit"), ("decisions", "pairs", "12")]:
            with self.subTest(table=table, key=key):
                changed = deepcopy(tables)
                changed[table][0][key] = value
                with self.assertRaises(ValueError):
                    report.check_screen(changed)

    def test_filtered_repeats_and_their_control_are_separate(self):
        tables = {k: report.read("filtered/"+k) for k in ("pairs", "medians", "decisions")}
        report.check_screen(tables, filtered=True)
        self.assertEqual(sum(row["screen"] == "stop" for row in tables["decisions"]), 4)
        self.assertEqual(sum(row["pairs"] == "12" for row in tables["decisions"]), 5)
        for table, key, value in [("pairs", "comparison", "aa"), ("pairs", "stage", "main"),
                                  ("medians", "left", report.ABC), ("decisions", "speed_hi", "2.0"),
                                  ("decisions", "pairs", "6"), ("decisions", "aa", "speed")]:
            with self.subTest(table=table, key=key):
                changed = deepcopy(tables)
                changed[table][-1][key] = value
                with self.assertRaises(ValueError):
                    report.check_screen(changed, filtered=True)
        with self.assertRaises(ValueError):
            report.check_screen(tables)

    def test_archive_rejects_swapping_control_pairs_with_their_medians(self):
        with TemporaryDirectory() as temp:
            directory = Path(temp)
            copytree(report.HERE/"data", directory/"data")
            copyfile(report.HERE/"data.sha256", directory/"data.sha256")
            report.verify_archive(directory)
            for name in ("pairs.csv", "medians.csv"):
                files = [directory/"data"/sub/name for sub in ("", "filtered")]
                original = [file.read_bytes().splitlines(keepends=True) for file in files]
                controls = [[line for line in rows if line.startswith(b"main-aa,")] for rows in original]
                for i, file in enumerate(files):
                    # The two median tables have different headers. Preserve
                    # the comparison and stage columns in the main table.
                    replacement = controls[1-i]
                    if name == "medians.csv":
                        target = b",aa,main," if i == 0 else b","
                        token = b"," if i == 0 else b",aa,main,"
                        prefix = b"main-aa,baseline,baseline"
                        replacement = [line.replace(prefix+token, prefix+target) for line in replacement]
                    file.write_bytes(b"".join([original[i][0], *replacement,
                        *(line for line in original[i][1:] if not line.startswith(b"main-aa,"))]))
            for sub in ("", "filtered"):
                tables = {k: report.read(k, directory/"data"/sub) for k in ("pairs", "medians", "decisions")}
                report.check_screen(tables, filtered=bool(sub))
            with self.assertRaisesRegex(ValueError, "changed archive member"):
                report.verify_archive(directory)

    def test_validate_diagnostic_sides(self):
        tables = {k: report.read(k) for k in ("within/pairs", "tail")}
        report.check_extras(tables)
        for table, key, value in [("tail", "right_ns", "1000000"), ("within/pairs", "right_mode", "bc"),
                                  ("within/pairs", "speed", "1.5"), ("within/pairs", "p99_first", "left"),
                                  ("within/pairs", "success", "0.1"), ("within/pairs", "p99_first", "invalid"),
                                  ("within/pairs", "right_units", "0")]:
            with self.subTest(table=table, key=key):
                changed = deepcopy(tables)
                changed[table][0][key] = value
                with self.assertRaises(ValueError):
                    report.check_extras(changed)


if __name__ == "__main__":
    main()
