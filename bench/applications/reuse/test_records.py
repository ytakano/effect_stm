"""Recheck the published probes and independently reduce the paired screening tables."""

from collections import defaultdict
from contextlib import contextmanager
import csv
from datetime import datetime
from fractions import Fraction
from hashlib import sha256
from itertools import combinations, pairwise
import json
from math import isclose, isfinite
from operator import itemgetter
import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from . import activity, confirm, extra, first_probe, measure, short_layout
else:
    import activity
    import confirm
    import extra
    import first_probe
    import measure
    import short_layout

from bench.applications.optimization import stats

DATA = Path(__file__).resolve().parent / "data"
MATRIX = stats.SHORT
CANDIDATES = ("always", "capacity", "prefix")
CONDITIONS = {
    ("main", "stamp", "labyrinth", "1", "ss", "7"),
    ("vacation", "stamp", "vacation", "1", "ss", "7"),
    ("guard", "stamp", "intruder", "1", "ss", "5"),
    ("guard", "stamp", "kmeans", "0", "ss", "1"),
    ("guard", "stamp", "kmeans", "0", "ss", "3"),
    ("guard", "stamp", "labyrinth", "0", "ss", "3"),
    ("guard", "stamp", "labyrinth", "0", "ss-grouped", "3"),
    ("guard", "stamp", "labyrinth", "1", "ss-grouped", "7"),
    *(("guard", "short", app, "", "ss-grouped", workers)
      for app in ("hot-inc", "private-inc", "read8") for workers in ("1", "7")
      if (app, workers) != ("hot-inc", "7")),
}
METRICS = ("speed", "p99", "success", "limit")
condition = itemgetter("stage", "suite", "app", "input", "method", "workers")
labels = itemgetter("stage", "comparison", "left", "right", "pairs")


def table(name, directory):
    with (directory / f"{name}.csv").open(newline="") as stream:
        reader = csv.DictReader(stream, strict=True)
        rows = list(reader)
        if (not rows or len(set(reader.fieldnames)) != len(reader.fieldnames)
                or any(None in row or None in row.values() for row in rows)):
            raise ValueError(f"invalid table {name}")
        return rows


def breaches(row):
    failed = {"speed": float(row["speed"]) < .97, "p99": float(row["p99"]) > 1.05}
    if row["suite"] == "stamp":
        failed.update(success=float(row["success"]) < -.01, limit=float(row["limit"]) > .01)
    return " ".join(key for key, miss in failed.items() if miss)


@contextmanager
def restore_driver(name, *patches):
    """Rebuild the version used for timing without modifying earlier drivers."""
    with TemporaryDirectory() as tmp:
        target = Path(tmp) / "bench/applications/reuse"
        target.mkdir(parents=True)
        for script in (f"{name}.py", f"test_{name}.py"):
            shutil.copyfile(DATA.parent / script, target / script)
        env = dict(os.environ, PYTHONPATH=os.pathsep.join(map(str, (DATA.parent, DATA.parents[3]))),
                   GIT_CEILING_DIRECTORIES=str(Path(tmp).parent))
        for patch_file in patches:
            subprocess.run(["git", "apply", "--no-index", "--whitespace=error", str(DATA.parent / patch_file)],
                           cwd=tmp, env=env, check=True)
        yield target / f"{name}.py", tmp, env


COMPILER_CONTROL = ("first-layout.patch", "single-layout.patch", "cross.patch")


class Records(unittest.TestCase):
    def index(self, rows, key):
        result = {key(r): r for r in rows}
        self.assertEqual(len(rows), len(result), "duplicate record")
        return result


class PublishedRecords(Records):
    def test_short_relinks(self):
        directory = DATA / "short-layout"
        short_layout.check(directory)
        binaries = json.loads((directory / "provenance.json").read_bytes())["binaries"]
        builds = self.index(table("binaries", DATA / "phase/screen"), itemgetter("variant"))
        self.assertEqual(binaries["original"],
                         {v: builds[v]["short"] for v in ("ordered", "phase", "matched")})
        self.assertEqual(binaries["original"], binaries["normal"])
        for variant in binaries["original"]:
            self.assertEqual(len({b[variant] for b in binaries.values()}), 3)
            link = json.loads((directory / f"{variant}.json").read_bytes())
            self.assertEqual(link["variant"], variant)
            self.assertTrue(link["objects"])
            for digest in link["objects"]:
                self.assertRegex(digest, r"^[0-9a-f]{64}$")
            self.assertEqual(link["linked"], {k: v[variant] for k, v in binaries.items()
                                              if k != "original"})

    def test_first_relinks(self):
        self.check_relinks("first", first_probe.BACKEND)

    def test_single_relinks(self):
        source = json.loads((DATA / "single/source.json").read_bytes())
        self.check_relinks("single", source["production"]["crates/stm-backends/src/ss_stm.rs"])
        self.assertNotEqual(source["backend"], first_probe.BACKEND)
        links = [json.loads((DATA / variant / "matched.json").read_bytes())["linked"]
                 for variant in ("first", "single")]
        self.assertTrue(set(links[0].values()).isdisjoint(links[1].values()))

    def test_compiler_controls(self):
        folder = DATA / "single"
        builds = self.index(table("binaries", folder / "screen"), itemgetter("variant"))
        links = {}
        for name, path, variant in (("ordered", DATA / "short-layout/ordered.json", "ordered"),
                                    ("generated", folder / "generated.json", "ordered"),
                                    ("single", folder / "matched.json", "matched")):
            link = json.loads(path.read_bytes())
            self.assertEqual(link["variant"], variant)
            self.assertTrue(link["objects"])
            for digest in link["objects"]:
                self.assertRegex(digest, r"^[0-9a-f]{64}$")
            self.assertEqual(link["linked"].keys(), set(short_layout.LAYOUTS[1:]))
            if name != "ordered":
                self.assertEqual(link["linked"]["normal"], builds[variant]["short"])
            links[name] = link["linked"]
        self.assertEqual(len({h for group in links.values() for h in group.values()}), 9)
        expected = {layout: {name: group["normal" if layout == "original" else layout]
                             for name, group in links.items()} for layout in short_layout.LAYOUTS}
        with restore_driver("short_layout", *COMPILER_CONTROL) as (driver, tmp, env):
            for engine in ("ss-grouped", "ss"):
                directory = folder / engine
                info = json.loads((directory / "provenance.json").read_bytes())
                self.assertEqual(info["binaries"], expected)
                self.assertEqual(info["settings"]["engine"], engine)
                subprocess.run([sys.executable, "-B", str(driver), "check", str(directory), "--engine", engine],
                               cwd=tmp, env=env, check=True)

    def test_copies_in_one_block(self):
        def read_files(path):
            return json.loads((path / "files.json").read_bytes(), object_pairs_hook=measure.probe.unique)

        folder = DATA / "single"
        original, fresh = folder / "copies", folder / "new-copies"
        groups, files = {original: read_files(original)}, read_files(fresh)
        names = ("screen", "matrix")
        variants = {"ordered": "ordered", "single": "matched"}
        self.assertEqual(files.keys(), {f"{i}-{v}" for i in range(8) for v in variants})
        fresh_ids = {(r["device"], r["inode"]) for r in files.values()}
        self.assertEqual(len(fresh_ids), 16)
        self.assertTrue(fresh_ids.isdisjoint((r["device"], r["inode"]) for r in groups[original].values()))
        self.assertEqual(len({r["path_bytes"] for r in files.values()}), 1)
        for i in range(4):
            groups[fresh / str(i)] = {f"{name}-{v}": files[f"{2*i+j}-{v}"]
                                      for j, name in enumerate(names) for v in variants}
        for name in names:
            builds = self.index(table("binaries", folder / name), itemgetter("variant"))
            for label, variant in variants.items():
                hashes = {group[f"{side}-{label}"]["sha256"] for group in groups.values() for side in names}
                self.assertEqual(hashes, {builds[variant]["short"]})
        recordings = set()
        with restore_driver("short_layout", *COMPILER_CONTROL, "copies.patch") as (driver, tmp, env):
            for group, expected in groups.items():
                for engine in ("ss-grouped", "ss"):
                    directory = group / engine
                    info = json.loads((directory / "provenance.json").read_bytes())
                    self.assertEqual(info["binaries"], expected)
                    self.assertEqual(info["settings"]["engine"], engine)
                    recordings.add(info["files"]["raw.jsonl"])
                    self.check_copy_ratios(directory)
                    subprocess.run([sys.executable, "-B", str(driver), "check", str(directory), "--engine", engine],
                                   cwd=tmp, env=env, check=True)
        self.assertEqual(len(recordings), 10)

    def check_copy_ratios(self, directory):
        key = itemgetter("case", "left", "right")
        medians = self.index(table("medians", directory), key)
        blocks = self.index(table("blocks", directory), lambda r: (key(r), int(r["block"])))
        self.assertEqual((len(medians), len(blocks)), (18, 576))
        for pair, result in medians.items():
            ratios = []
            for i in range(32):
                row = blocks[pair, i]
                ratio = int(row["left_ns"]) / int(row["right_ns"])
                self.assertEqual(float(row["speed"]), ratio)
                ratios.append(ratio)
            self.assertEqual(float(result["speed"]), median(ratios), pair)
            self.assertEqual(int(result["wins"]), sum(r > 1 for r in ratios), pair)

    def test_generated_single_read_sites(self):
        rows = table("sites", DATA / "single")
        by_call = self.index(rows, itemgetter("source", "transaction"))
        self.assertEqual(len(by_call), 28)
        self.assertEqual({r["read_single"] for r in rows}, {"0", "1"})
        self.assertEqual({(Path(src).stem, name) for (src, name), row in by_call.items()
                          if row["read_single"] == "1"},
                         {("kmeans", "add"), ("kmeans", "load"), ("intruder", "consumed"),
                          ("bank", "increment"), ("bank", "read_one")})
        for source in {r["source"] for r in rows}:
            path = DATA.parents[3] / source
            actual = {name for src, name in by_call if src == source}
            declared = {line.strip().split("(", 1)[0].split()[-1]
                        for line in path.read_text().splitlines()
                        if line.strip().startswith("pub transaction ")}
            self.assertEqual(actual, declared, source)

    def check_relinks(self, candidate, backend):
        directory = DATA / candidate
        previous = short_layout.unseal(short_layout.decode(
            (DATA / "short-layout/provenance.json").read_bytes()))
        current = short_layout.unseal(short_layout.decode((directory / "provenance.json").read_bytes()))
        identity = json.loads((directory / "source.json").read_bytes())
        self.assertEqual(identity["backend"], backend)
        self.assertEqual(identity["patch"], short_layout.file_hash(DATA.parent / f"{candidate}.patch"))
        self.assertEqual(identity["driver_patch"], short_layout.file_hash(DATA.parent / f"{candidate}-layout.patch"))
        self.assertEqual(identity["driver"], current["driver"])
        self.assertEqual(identity["link"], short_layout.file_hash(directory / "matched.json"))
        self.assertEqual(current["settings"], previous["settings"])
        self.assertEqual(current["sources"], previous["sources"])
        binaries, old = current["binaries"], previous["binaries"]
        link = json.loads((directory / "matched.json").read_bytes())
        self.assertEqual(link["variant"], "matched")
        self.assertTrue(link["objects"])
        for digest in link["objects"]:
            self.assertRegex(digest, r"^[0-9a-f]{64}$")
        self.assertTrue(set(link["linked"].values()).isdisjoint(
            digest for group in old.values() for digest in group.values()))
        self.assertEqual(link["linked"], {k: v[candidate] for k, v in binaries.items() if k != "original"})
        for layout, group in binaries.items():
            for name in ("ordered", "matched"):
                self.assertEqual(group[name], old[layout][name])
        variants = ("ordered", "matched", candidate, "control")
        pairs = (("ordered", "control"), ("ordered", "matched"), ("ordered", candidate), ("matched", candidate))
        with patch.multiple(short_layout, VARIANTS=variants, PAIRS=pairs):
            short_layout.check_builds(binaries)
            tables = short_layout.tables(short_layout.from_csv(directory / "blocks.csv"))
        self.assertEqual(set(current["files"]), {*tables, "raw.jsonl"})
        for name, expected in tables.items():
            self.assertEqual((directory / name).read_bytes(), expected)
            self.assertEqual(current["files"][name], sha256(expected).hexdigest())

    def test_first_probes(self):
        for name in ("first-probes", "first-repeat"):
            first_probe.check(DATA / name)
        self.check_probe_repeat("first")

    def check_probe_repeat(self, variant):
        original, repeat = (DATA / f"{variant}-{kind}" for kind in ("probes", "repeat"))
        self.assertNotEqual((original / "blocks.csv").read_bytes(), (repeat / "blocks.csv").read_bytes())
        self.assertEqual((original / "diagnostics.csv").read_bytes(), (repeat / "diagnostics.csv").read_bytes())
        info = [json.loads((d / "provenance.json").read_bytes()) for d in (original, repeat)]
        for field in ("cpu", "driver", "phase", variant):
            self.assertEqual(info[0][field], info[1][field])

    def test_single_probes(self):
        source = json.loads((DATA / "single/source.json").read_bytes())
        patch_file = DATA.parent / "single-probes.patch"
        self.assertEqual(source["probe_patch"], short_layout.file_hash(patch_file))
        with restore_driver("first_probe", patch_file.name) as (driver, tmp, env):
            old = json.loads((DATA / "first-probes/provenance.json").read_bytes())["first"]
            original = {h for build in old.values() for h in build["binaries"].values()}
            for name in ("single-probes", "single-repeat"):
                directory = DATA / name
                record = json.loads((directory / "provenance.json").read_bytes())
                self.assertEqual(record["driver"], short_layout.file_hash(driver))
                for build in record["single"].values():
                    self.assertEqual(build["production"], source["production"])
                    self.assertTrue(original.isdisjoint(build["binaries"].values()))
                subprocess.run([sys.executable, "-B", str(driver), "check", str(directory)],
                               cwd=tmp, env=env, check=True)
        self.check_probe_repeat("single")

    def test_synthetic_confirmation(self):
        confirm.check(DATA / "confirm")

    def test_extra_replays(self):
        directory = DATA / "extra"
        extra.check(directory)
        inputs = json.loads((directory / "provenance.json").read_bytes())["inputs"]
        # Pin the complete conversion metadata from the six prepared traces.
        self.assertEqual(sha256(confirm.encode(inputs)).hexdigest(),
                         "db988b5208949fbc7be4bf86751ec4959b17f8ea0a7b93f489c2c319975ef384")

    def check_activity(self, directory, features):
        rows = self.index(table("activity", directory), itemgetter("app", "input", "variant"))
        cases = {(case["app"], str(case["variant"])) for case in activity.CASES}
        self.assertEqual(rows.keys(), {(app, i, v) for app, i in cases for v in features})
        outcomes = itemgetter("input_sha256", "units", "success", "calls", "attempts")
        for app, i in cases:
            group = {v: rows[app, i, v] for v in features}
            self.assertEqual(len({outcomes(r) for r in group.values()}), 1)
            counters = {v: {k: int(r[k]) for k in activity.FIELDS} for v, r in group.items()}
            activity.compare(app, counters)
            baseline = counters["ordered"]["revalidate_entries"]
            for variant, row in group.items():
                self.assertRegex(row["input_sha256"], r"^[0-9a-f]{64}$")
                self.assertEqual((row["seed"], row["workers"]), ("1", "1"))
                self.assertTrue(0 <= int(row["success"]) <= int(row["units"]))
                self.assertTrue(int(row["attempts"]) == int(row["calls"]) > 0)
                d = counters[variant]
                self.assertEqual(int(row["extra_rereads"]), d["rereads"] - d["position_hits"])
                self.assertEqual(int(row["saved_entries"]), baseline - d["revalidate_entries"])
        return rows

    def test_activity(self):
        self.check_activity(DATA, activity.FEATURES)

    def test_phase_activity(self):
        initial = self.index(table("activity", DATA), itemgetter("app", "input", "variant"))
        phase = self.check_activity(DATA / "phase", activity.PHASE)
        # Check the prediction for these eight inputs separately from the
        # general rule, which permits plain to miss some shared revisits.
        equivalent = {"ordered": "ordered", "phase": "ordered", "matched": "always", "plain": "always"}
        for (app, i, variant), row in phase.items():
            expected = initial[app, i, equivalent[variant]]
            self.assertEqual(row, dict(expected, variant=variant), (app, i, variant))

    def test_layouts(self):
        previous = DATA.parents[1] / "selection/graph/data"
        opportunities = {r["case"]: r for r in table("opportunity", previous) if r["function"] == "all"}
        prefix_counts = {"bayes-small": 38, "bayes-large": 7245, "yada-small": 71334, "yada-large": 902305}
        self.assertEqual(opportunities.keys(), prefix_counts.keys())
        # Compare short and oversized contexts, the L=15/16 boundary and a two-pass update.
        synthetic = {"cycle-8": (0, 4, 0, 0), "wide-cycle-8": (0, 4, 4, 0),
                     "tail-16": (0, 1, 1, 0), "tail-17": (0, 1, 1, 1),
                     "duplicate-64": (65, 128, 128, 128)}
        binaries = set()
        for name, seed in (("normal", None), ("layout17", 17), ("layout43", 43)):
            directory = DATA / name
            measure.check(directory)
            info = json.loads((directory / "provenance.json").read_bytes())
            self.assertEqual(info["cpu"], 6)
            build = info["build"]
            self.assertEqual(build.pop("seed"), seed)
            files = build.pop("binaries")
            self.assertEqual(files.keys(), {f"{p}-{v}" for p in ("probe", "replay")
                                            for v in ("ordered", *CANDIDATES)})
            binaries.update(files.values())
            if seed is None:
                common = build
                for key in ("backend", "lib", "lock", "rustc", "cargo"):
                    self.assertTrue(common[key])
            self.assertEqual(build, common)
            self.assertEqual(info["tables"]["diagnostics.csv"],
                             measure.probe.digest(DATA / "normal/diagnostics.csv"))
            key = itemgetter("case", "mapping", "variant")
            diag = self.index(table("diagnostics", directory), key)
            medians = self.index(table("medians", directory), key)
            for case, expected in synthetic.items():
                counts = tuple(int(diag[case, "synthetic", v]["rereads"]) for v in ("ordered", *CANDIDATES))
                self.assertEqual(counts, expected, (name, case))
            for case, source in opportunities.items():
                for mapping in ("dense", "permuted"):
                    baseline = int(diag[case, mapping, "ordered"]["revalidate"])
                    for variant in CANDIDATES:
                        row = diag[case, mapping, variant]
                        counts = prefix_counts[case] if variant == "prefix" else int(source["rereads"])
                        saved = int(source["at_least_16" if variant == "prefix" else "saved"])
                        self.assertEqual(int(row["rereads"]), counts)
                        self.assertEqual(baseline - int(row["revalidate"]), saved)
                        if case.endswith("-large"):
                            speed = float(medians[case, mapping, variant]["speed"])
                            self.assertGreaterEqual(speed, 1.05, (name, case, mapping, variant))
        self.assertEqual(len(binaries), 24)


class InitialScreen(Records):
    directory = DATA / "screen"
    conditions = CONDITIONS
    candidates = CANDIDATES
    comparisons = ("ordered-aa", *CANDIDATES)
    features = measure.probe.FEATURES
    confirmations = {"vacation": ("ordered-aa", *CANDIDATES)}

    def rows(self, name):
        return table(name, self.directory)

    def test_builds_and_windows(self):
        builds = self.index(self.rows("binaries"), itemgetter("variant"))
        self.assertEqual(builds.keys(), {"ordered", *self.candidates})
        for key in ("source", "generator", "preflight", "stamp", "short", "build"):
            values = {r[key] for r in builds.values()}
            for value in values:
                self.assertRegex(value, r"^[0-9a-f]{64}$")
            self.assertEqual(len(values), 4 if key in ("stamp", "short", "build") else 1)
        for variant, row in builds.items():
            features = self.features[variant].split(",")
            self.assertEqual(row["features"].split(), ["stm-backends/" + f for f in features])
            self.assertEqual(row["reuse"], "off" if variant in ("ordered", "always") else variant)
            self.assertEqual(row["reread"], str(variant == "always"))
            self.assertEqual((row["reuse_min"], row["checks"]), ("16", "100"))
        comparisons = {"ordered-aa": ("ordered", "ordered"),
                       **{v: ("ordered", v) for v in self.candidates},
                       **{f"{a}-{b}": (a, b) for a, b in combinations(self.candidates, 2)}}
        blocks = self.rows("blocks")
        self.assertEqual(len({r["environment"] for r in blocks}), 1)
        self.assertEqual(len({r["receipt"] for r in blocks}), len(blocks))
        windows = []
        for row in blocks:
            self.assertEqual((row["left"], row["right"]), comparisons[row["comparison"]])
            self.assertIn(row["pairs"], ("6", "12"))
            for key in ("receipt", "environment"):
                self.assertRegex(row[key], r"^[0-9a-f]{64}$")
            a, b = (datetime.fromisoformat(row[k]) for k in ("start", "end"))
            self.assertLess(a, b)
            self.assertEqual(float(row["seconds"]), (b - a).total_seconds())
            windows.append((a, b))
        for first, second in pairwise(sorted(windows)):
            self.assertLessEqual(first[1], second[0])

    def test_reserve_has_no_extra_hits(self):
        main = {r["block"]: labels(r) for r in self.rows("blocks") if r["stage"] == "main"}
        if not main:
            self.assertFalse((self.directory / "reserve.csv").exists())
            return
        rows = self.index(self.rows("reserve"), itemgetter("block", "side"))
        self.assertEqual(rows.keys(), {(b, s) for b in main for s in ("left", "right")})
        for (block, side), row in rows.items():
            self.assertEqual(labels(row), main[block])
            self.assertEqual(row["variant"], row[side])
            hits = int(row["position_hits"])
            self.assertGreaterEqual(hits, 3 * int(row["successful_words"]))
            self.assertGreater(int(row["successful_words"]), 0)
            self.assertEqual(hits, int(row["rereads"]))
            self.assertEqual(hits, int(row["slot_hits"]))
            self.assertEqual(int(row["scanned_entries"]), sum(int(row[k + "_entries"]) for k in
                             ("slot", "group", "link", "pending", "revalidate", "finalize")))

    def check_pair(self, row, inputs):
        number = int(row["pair"])
        order = ("left", "right") if number % 2 else ("right", "left")
        self.assertEqual((row["first"], row["p99_first"]), order)
        short = row["suite"] == "short"
        if short:
            self.assertEqual(row["input_sha256"], "")
        else:
            seeded = row["app"] in ("intruder", "vacation")
            key = row["app"], row["input"], number if seeded else None
            digest = row["input_sha256"]
            self.assertRegex(digest, r"^[0-9a-f]{64}$")
            self.assertEqual(inputs.setdefault(key, digest), digest)
        observations = []
        for side in ("left", "right"):
            rate, latency = (float(row[f"{side}_{k}"]) for k in ("rate", "p99_ns"))
            self.assertTrue(all(isfinite(v) and v > 0 for v in (rate, latency)))
            units, success, calls, attempts, conflicts, limits, sampled = (
                int(row[f"{side}_{k}"]) for k in
                ("units", "success", "calls", "attempts", "conflicts", "limits", "latency_calls"))
            self.assertTrue(units > 0 and calls > 0 and sampled > 0)
            self.assertTrue(0 <= success <= units and 0 <= limits <= calls)
            self.assertEqual(attempts, calls - limits + conflicts)
            self.assertTrue(calls + 7 * limits <= attempts <= 8 * calls)
            if short:
                self.assertGreater(success, 0)
                self.assertEqual({calls, units, sampled, success + limits}, {200_000 * int(row["workers"])})
                if (row["app"], row["workers"]) != ("hot-inc", "7"):
                    self.assertEqual((limits, conflicts), (0, 0))
            observations.append((rate, latency, Fraction(success, units), Fraction(limits, calls)))
        a, b = observations
        expected = (b[0] / a[0], b[1] / a[1], float(b[2] - a[2]), float(b[3] - a[3]))
        for key, value in zip(METRICS, expected, strict=True):
            # Short runs derive speed from integer elapsed times before printing rates.
            self.assertTrue(isclose(float(row[key]), value, rel_tol=1e-15), (key, row, value))

    def test_pair_series(self):
        blocks = self.index(self.rows("blocks"), itemgetter("block"))
        samples, inputs = defaultdict(list), {}
        for row in self.rows("pairs"):
            self.assertIn(condition(row), self.conditions)
            self.assertEqual(labels(row), labels(blocks[row["block"]]))
            self.check_pair(row, inputs)
            samples[row["block"], condition(row)].append(row)
        self.assertEqual({b for b, _ in samples}, set(blocks))
        medians = self.index(self.rows("medians"), lambda r: (r["block"], condition(r)))
        self.assertEqual(samples.keys(), medians.keys())
        for key, rows in samples.items():
            summary = medians[key]
            self.assertEqual(labels(summary), labels(blocks[key[0]]))
            n = int(summary["pairs"])
            self.assertEqual([int(r["pair"]) for r in rows], list(range(1, n + 1)))
            for metric in (*METRICS, "left_rate", "right_rate", "left_p99_ns", "right_p99_ns"):
                values = sorted(float(r[metric]) for r in rows)
                mid = (values[n // 2 - 1] + values[n // 2]) / 2
                self.assertEqual(float(summary[metric]), mid, (key, metric))
                if metric in METRICS:
                    for bound, rank in (("low", 2), ("high", -3)):
                        actual = summary[f"{metric}_{bound}"]
                        self.assertEqual(float(actual) if actual else None, values[rank] if n == 12 else None)
                    percent = metric in ("speed", "p99")
                    field = metric + ("_pct" if percent else "_pp")
                    self.assertEqual(float(summary[field]), 100 * (mid - int(percent)))
            self.assertEqual(summary["misses"], breaches(summary))

    def test_stamp_timing(self):
        key = itemgetter("block", "app", "input", "method", "workers", "pair")
        pairs = self.index([r for r in self.rows("pairs") if r["suite"] == "stamp"], key)
        if not pairs:
            self.assertFalse((self.directory / "timing.csv").exists())
            return
        times = self.index(self.rows("timing"), key)
        self.assertEqual(pairs.keys(), times.keys())
        shared = itemgetter("suite", "first", "input_sha256", "speed")
        for identity, row in times.items():
            pair = pairs[identity]
            self.assertEqual(labels(row), labels(pair))
            self.assertEqual(shared(row), shared(pair))
            durations = []
            for side in ("left", "right"):
                rounds, work, reset, elapsed = (int(row[f"{side}_{k}"]) for k in
                                                ("rounds", "round_ns", "reset_ns", "elapsed_ns"))
                self.assertTrue(elapsed > 0 and min(rounds, work, reset) >= 0 and work + reset <= elapsed)
                self.assertEqual(rounds == 0, work == 0)
                self.assertEqual(float(row[side + "_reset_fraction"]), reset / elapsed)
                durations.append(Fraction(work, rounds) if rounds else None)
            left, right = durations
            if left is None or right is None:
                self.assertEqual(row["round_speed"], "")
            else:
                self.assertEqual(float(row["round_speed"]), float(left / right))

    def test_decisions(self):
        groups = defaultdict(dict)
        for row in self.rows("medians"):
            key = condition(row), row["comparison"]
            n = int(row["pairs"])
            self.assertNotIn(n, groups[key])
            groups[key][n] = row
        required = {(c, v) for c in CONDITIONS for v in self.comparisons}
        missing = required - {key for key, trials in groups.items() if 6 in trials}
        self.assertFalse(missing, missing)
        for case in CONDITIONS:
            for name in self.confirmations.get(case[0], ()):
                self.assertEqual(set(groups[case, name]), {6, 12}, (case, name))
        # Favorable drift in the control also triggers fresh measurements.
        # This coverage check is separate from the one-sided decision rules.
        for (case, name), trials in groups.items():
            if 6 not in trials:
                continue
            control = groups[case, "ordered-aa"]
            aa = control[6]
            drift = (breaches(aa) or float(aa["speed"]) > 1.03 or float(aa["p99"]) < .95
                     or abs(float(aa["success"])) > .01 or abs(float(aa["limit"])) > .01)
            if case[1] == "short" or drift or breaches(trials[6]):
                for comparison, series in (("ordered-aa", control), (name, trials)):
                    self.assertIn(12, series, (case, comparison))
                    self.assertNotEqual(series[6]["block"], series[12]["block"], (case, comparison))
        results = self.index(self.rows("decisions"), lambda r: (condition(r), r["comparison"]))
        self.assertEqual(results.keys(), groups.keys())
        for key, trials in groups.items():
            control = groups[key[0], "ordered-aa"]
            result = results[key]
            initial = breaches(trials[6]) if 6 in trials else ""
            aa = breaches(control[6])
            repeat = breaches(control[12]) if 12 in control else ""
            self.assertEqual((result["initial"], result["aa_initial"], result["aa_repeat"]),
                             (initial, aa, repeat))
            latest = trials[max(trials)]
            self.assertEqual(result["pairs"], latest["pairs"])
            for field in METRICS:
                self.assertEqual(float(result[field]), float(latest[field]))
            final = breaches(latest)
            self.assertEqual(result["misses"], final)
            expected = "miss" if final else "maintained"
            if (aa and 12 not in control) or ((initial or aa) and 12 not in trials):
                expected = "recheck"
            if repeat:
                expected = "hold"
            if 6 not in trials:
                expected = "incomplete"
            self.assertEqual(result["status"], expected, key)


class PhaseScreen(InitialScreen):
    directory = DATA / "phase/screen"
    candidates = ("phase", "matched", "plain")
    comparisons = ("ordered-aa", *candidates)
    confirmations = dict.fromkeys(("main", "vacation"),
                                  ("ordered-aa", "phase", "matched", "phase-matched"))
    features = dict(ordered="ss-ordered", phase="ss-read-phase",
                    matched="ss-reuse-match", plain="ss-reuse-plain")


class SingleScreen(PhaseScreen):
    directory = DATA / "single/screen"
    comparisons = ("ordered-aa", "matched")
    confirmations = dict.fromkeys(("main", "vacation"), comparisons)

    def test_single_binaries(self):
        actual = self.index(self.rows("binaries"), itemgetter("variant"))
        previous = self.index(table("binaries", PhaseScreen.directory), itemgetter("variant"))
        self.assertEqual({row["comparison"] for row in self.rows("blocks")}, set(self.comparisons))
        for key in ("source", "generator", "stamp", "short"):
            self.assertNotEqual(actual["matched"][key], previous["matched"][key])
        matched = json.loads((DATA / "single/matched.json").read_bytes())["linked"]["normal"]
        self.assertEqual(actual["matched"]["short"], matched)


class Matrix(PhaseScreen):
    directory = DATA / "matrix"
    screen = PhaseScreen.directory
    condition_count = 12 if MATRIX == stats.SHORT else 60
    short_blocks = 2
    conditions = {("matrix-" + suite, suite, app, "" if i is None else str(i), method, str(workers))
                  for suite, app, i, method, workers in MATRIX}

    def test_builds_and_windows(self):
        super().test_builds_and_windows()
        original = self.index(table("binaries", self.screen), itemgetter("variant"))
        for row in self.rows("binaries"):
            old = original[row["variant"]]
            self.assertNotEqual(row["preflight"], old["preflight"])
            self.assertEqual(row, dict(old, preflight=row["preflight"]))

    def test_decisions(self):
        def interval(row):
            best, worst = row.copy(), row.copy()
            for metric in METRICS:
                lo, hi = row[metric + "_low"], row[metric + "_high"]
                best[metric], worst[metric] = (hi, lo) if metric in ("speed", "success") else (lo, hi)
            return "reject" if breaches(best) else "hold" if breaches(worst) else "pass"

        summaries = self.index(self.rows("medians"), lambda r: (condition(r), r["comparison"]))
        self.assertEqual(len(self.conditions), self.condition_count)
        self.assertEqual(summaries.keys(), {(c, v) for c in self.conditions for v in ("ordered-aa", "matched")})
        self.assertEqual({r["pairs"] for r in summaries.values()}, {"12"})
        self.assertEqual(len({r["block"] for r in summaries.values() if r["suite"] == "short"}), self.short_blocks)
        results = self.index(self.rows("decisions"), condition)
        self.assertEqual(results.keys(), self.conditions)
        for case, row in results.items():
            aa, ab = summaries[case, "ordered-aa"], summaries[case, "matched"]
            control, candidate = breaches(aa), breaches(ab)
            precise, state = interval(aa) == "pass", interval(ab)
            self.assertEqual((row["comparison"], row["pairs"]), ("matched", "12"))
            self.assertEqual((row["aa_misses"], row["misses"]), (control, candidate))
            self.assertEqual((row["aa_precise"], row["candidate_interval"]), (str(precise), state))
            self.assertEqual(row["median_status"], "hold" if control else "reject" if candidate else "pass")
            self.assertEqual(row["interval_status"], state if precise else "hold")


class SingleMatrix(Matrix):
    directory = DATA / "single/matrix"
    screen = SingleScreen.directory


class SingleFocus(SingleMatrix):
    directory = DATA / "single/focus"
    condition_count = 3
    short_blocks = 0
    conditions = {("matrix-stamp", "stamp", app, i, "ss", "7")
                  for app, i in (("labyrinth", "1"), ("vacation", "0"), ("vacation", "1"))}

    def rows(self, name):
        rows = super().rows(name)
        if name == "pairs":
            rows.sort(key=lambda r: int(r["pair"]))
        return rows

    def test_builds_and_windows(self):
        super().test_builds_and_windows()
        self.assertCountEqual(self.rows("binaries"), table("binaries", SingleMatrix.directory))
        blocks = self.index(self.rows("blocks"), itemgetter("comparison"))
        self.assertEqual({k: r["block"] for k, r in blocks.items()},
                         {"ordered-aa": "focus-ordered-aa", "matched": "focus-matched"})
        self.assertLessEqual(datetime.fromisoformat(blocks["ordered-aa"]["end"]),
                             datetime.fromisoformat(blocks["matched"]["start"]))

    def test_fresh_full_duration_blocks(self):
        previous = [row for study in (SingleScreen, SingleMatrix, SingleMatrixRepeat)
                    for row in table("blocks", study.directory)]
        blocks = self.rows("blocks")
        self.assertLessEqual(max(datetime.fromisoformat(r["end"]) for r in previous),
                             min(datetime.fromisoformat(r["start"]) for r in blocks))
        for field in ("block", "receipt"):
            self.assertTrue({r[field] for r in previous}.isdisjoint(r[field] for r in blocks))
        # Three conditions, twelve pairs, two modes and two sides at two seconds each.
        for row in blocks:
            self.assertGreaterEqual(float(row["seconds"]), 144 * 2)
        # Worker 0 reports the last checkpoint within the deadline.
        for row in self.rows("timing"):
            for side in ("left", "right"):
                elapsed = int(row[side + "_elapsed_ns"])
                self.assertTrue(150_000_000 < elapsed <= 2_000_000_000, (row, side))


class MatrixRepeat(Matrix):
    directory = DATA / "matrix-repeat"
    base = Matrix.directory

    def test_fresh_blocks_on_identical_binaries(self):
        self.assertEqual(self.rows("binaries"), table("binaries", self.base))
        original = table("blocks", self.base)
        repeats = self.rows("blocks")
        self.assertLessEqual(max(datetime.fromisoformat(r["end"]) for r in original),
                             min(datetime.fromisoformat(r["start"]) for r in repeats))
        for field in ("block", "receipt"):
            self.assertTrue({r[field] for r in original}.isdisjoint(r[field] for r in repeats))


class SingleMatrixRepeat(MatrixRepeat):
    directory = DATA / "single/matrix-repeat"
    screen = SingleScreen.directory
    base = SingleMatrix.directory


if __name__ == "__main__":
    unittest.main()
