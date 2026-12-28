"""Check the bundled STAMP replay evidence without binaries or raw traces."""

import csv
from hashlib import sha256
import json
from pathlib import Path
from statistics import median
import unittest

if __package__:
    from . import capture, sensitivity, trials
else:
    import capture
    import sensitivity
    import trials


HERE = Path(__file__).resolve().parent
DATA = HERE / "data"
RUNS = {None: DATA, 17: DATA / "layout/17", 43: DATA / "layout/43"}
TABLES = ("blocks.csv", "medians.csv", "diagnostics.csv")
# Independent trace counts: link reduction, then (position hits, saved entries)
# for position, compact and pick, respectively. Both layouts preserve these.
EXPECTED = {
    "bayes-small": (3636, (80, 505), (80, 879), (80, 505)),
    "bayes-large": (42389, (904, 25331), (904, 32784), (904, 25331)),
    "yada-small": (1709218, (428, 13479), (4735, 5235490), (3816, 3948739)),
    "yada-large": (21857523, (4076, 136134), (60146, 65941424), (56256, 58433965)),
}
VARIANTS = ("baseline", "position", "compact", "pick", "reuse", "control", "link", "reuse_link")
CONDITIONS = [(case, layout) for case in EXPECTED for layout in ("dense", "permuted")]


def rows(name, folder=DATA):
    with (folder / name).open(encoding="utf-8", newline="") as stream:
        return list(csv.DictReader(stream))


def digest_json(record):
    return sha256((json.dumps(record, indent=2) + "\n").encode()).hexdigest()


class Published(unittest.TestCase):
    def test_provenance(self):
        files = [DATA / name for name in ("manifest.json", "access.csv", "split.csv",
                                          "opportunity.csv", "sensitivity.csv")]
        files.extend(folder / name for folder in RUNS.values() for name in (*TABLES, "provenance.json"))
        self.assertCountEqual((HERE / "data.sha256").read_text().splitlines(),
                              [f"{capture.digest(p)}  {p.relative_to(HERE).as_posix()}" for p in files])
        manifest = json.loads((DATA / "manifest.json").read_bytes())
        base = json.loads((DATA / "provenance.json").read_bytes())
        self.assertEqual(manifest["revision"], capture.REVISION)
        self.assertEqual(manifest["driver"], {f: capture.digest(HERE / f)
                                             for f in ("capture.py", "trace.c", "trace.h")})
        self.assertEqual(base["build"]["sources"], trials.sources())
        self.assertEqual(base["build"]["features"], trials.FEATURES)
        self.assertEqual(set(base["inputs"]), {f"{c}.{m}" for c, m in CONDITIONS})
        for case, mapping in CONDITIONS:
            source = manifest["cases"][case]
            self.assertEqual(source["args"], capture.CASES[case].split())
            self.assertIs(source["complete"], True)
            entry = base["inputs"][f"{case}.{mapping}"]
            self.assertEqual(entry["source_sha256"], source["sha256"])
            self.assertEqual(entry["transactions"], source["transactions"])
        seen = set()
        for seed, folder in RUNS.items():
            record = json.loads((folder / "provenance.json").read_bytes())
            self.assertEqual(record["tables"], {f: capture.digest(folder / f) for f in TABLES})
            for key in ("build", "inputs"):
                self.assertEqual(record[key + "_sha256"], digest_json(record[key]))
            self.assertEqual(record["inputs"], base["inputs"])
            self.assertEqual(record["inputs_sha256"], base["inputs_sha256"])
            binaries = record["build"]["binaries"]
            self.assertEqual(binaries.keys(), trials.FEATURES.keys())
            for digest in binaries.values():
                self.assertRegex(digest, r"^[0-9a-f]{64}$")
                self.assertNotIn(digest, seen)
                seen.add(digest)
            if seed is not None:
                self.assertEqual((folder / "diagnostics.csv").read_bytes(),
                                 (DATA / "diagnostics.csv").read_bytes())
                self.assertEqual(record["build"], dict(base["build"], binaries=binaries,
                                 seed=seed, base_build_sha256=base["build_sha256"]))

    def test_sensitivity(self):
        table = rows("sensitivity.csv")
        self.assertEqual(len(table), 6)
        self.assertEqual([(r["case"], r["args"]) for r in table], list(sensitivity.CASES.items()))
        for row in table:
            self.assertRegex(row["sha256"], r"^[0-9a-f]{64}$")
            saved = int(row["saved_entries"])
            self.assertTrue(0 <= saved <= int(row["read_entries"]))
            for key in ("separated_saved", "prewrite_saved", "at_least_16", "initial_saved"):
                self.assertTrue(0 <= int(row[key]) <= saved)
            self.assertTrue(0 <= int(row["initial_2a"]) <= int(row["marker_transactions"])
                            <= int(row["transactions"]))

    def test_diagnostics_and_paired_times(self):
        for seed, folder in RUNS.items():
            with self.subTest(seed=seed):
                self.check_run(folder)

    def check_run(self, folder):
        inputs = json.loads((folder / "provenance.json").read_bytes())["inputs"]
        blocks, summaries, diag = (rows(name, folder) for name in TABLES)
        labels = [(c, m, v) for c, m in CONDITIONS for v in VARIANTS]
        for table in (diag, summaries):
            self.assertEqual([(r["case"], r["mapping"], r["variant"]) for r in table], labels)
        self.assertEqual(len(blocks), 512)
        for index, (case, mapping) in enumerate(CONDITIONS):
            entry = inputs[f"{case}.{mapping}"]
            start = 8 * index
            counts = {}
            for r in diag[start:start + 8]:
                values = {key: int(r[key]) for key in trials.COUNTERS}
                trials.check_diag(values, entry, r["variant"])
                self.assertEqual(int(r["checksum"]), entry["checksum"])
                counts[r["variant"]] = values
            trials.compare_diagnostics(case, counts, entry, None)
            base = counts["baseline"]
            reduction, *pairs = EXPECTED[case]
            for variant in ("link", "reuse_link"):
                self.assertEqual(base["link"] - counts[variant]["link"], reduction)
            for variant, pair in zip(("position", "compact", "pick"), pairs, strict=True):
                row = counts[variant]
                self.assertEqual((row["position_hits"], base["revalidate"] - row["revalidate"]), pair)

            times = {v: [] for v in VARIANTS}
            rounds = trials.ROUNDS[case]
            for block in range(8):
                offset = 64 * index + 8 * block
                batch = blocks[offset:offset + 8]
                base_time = int(next(r["elapsed_ns"] for r in batch if r["variant"] == "baseline"))
                for order, r in enumerate(batch):
                    variant = VARIANTS[(block + (0, 1, 7, 2, 6, 3, 5, 4)[order]) % 8]
                    self.assertEqual((r["case"], r["mapping"], r["variant"], int(r["block"]),
                                      int(r["order"]), int(r["rounds"])),
                                     (case, mapping, variant, block, order, rounds))
                    elapsed = int(r["elapsed_ns"])
                    self.assertGreater(elapsed, 0)
                    self.assertEqual(float(r["ns"]), elapsed / rounds)
                    self.assertEqual(float(r["speed"]), base_time / elapsed)
                    times[variant].append(elapsed)
            for r in summaries[start:start + 8]:
                elapsed = times[r["variant"]]
                self.assertEqual(float(r["ns"]), median(t / rounds for t in elapsed))
                for ref, prefix in (("baseline", ""), ("position", "position_")):
                    ratios = [a / b for a, b in zip(times[ref], elapsed, strict=True)]
                    self.assertEqual(float(r[prefix + "speed"]), median(ratios))
                    self.assertEqual(int(r[prefix + "wins"]), sum(x > 1 for x in ratios))
                    bounds = prefix or "speed_"
                    self.assertEqual(float(r[bounds + "min"]), min(ratios))
                    self.assertEqual(float(r[bounds + "max"]), max(ratios))


if __name__ == "__main__":
    unittest.main()
