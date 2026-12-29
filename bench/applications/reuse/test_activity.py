"""Synthetic complete-round diagnostics. No binaries or CPU pinning required."""
import csv
import io
from pathlib import Path
import unittest
from unittest.mock import patch

if __package__:
    from . import activity as a
else:
    import activity as a


def counters(app, name):
    _, r, w, _ = a.audit.LAYOUTS[app]
    # Two non-position repeats at lengths 2 and 16 (or 7 in the small context).
    lengths = [2, min(r, 16)]
    reused = {"ordered": [], "phase": [], "matched": lengths, "plain": lengths[:1],
              "always": lengths, "capacity": lengths if r >= 16 else [],
              "prefix": [n for n in lengths if n >= 16]}[name]
    first = max(lengths)
    d = dict.fromkeys(a.FIELDS, 0)
    d.update(read_cap=r, write_cap=w, slot_calls=first+3, slot_first=first, slot_hits=3,
             position_hits=1, rereads=1+len(reused), slot_entries=3, revalidate_calls=first+2-len(reused),
             revalidate_entries=first*(first-1)//2 + sum(lengths)-sum(reused))
    d.update(validations=d["revalidate_calls"], scanned_entries=d["revalidate_entries"]+3)
    return d


def fixture(features=a.FEATURES):
    builds, batches = {}, {}
    for name in features:
        flags = dict(position=True, ordered=True, reread=name == "always", index="none",
                     selective=False, prefetch=False, reuse="off" if name in ("ordered", "always") else name)
        builds[name] = dict(flags, source_sha256="a"*64)
        batches[name] = []
        for case in a.CASES:
            app = case["app"]
            d = dict(flags, **{"build_"+k: v for k, v in flags.items()}, reuse_min=16,
                     source_sha256="a"*64, input_sha256="b"*64, backend="ss", units_per_round=1,
                     version_groups=0, grouped_words=0, reset_calls=a.audit.LAYOUTS[app][0],
                     activity=counters(app, name))
            c = dict(rounds=1, units=1, success=1, calls=1, attempts=1, conflicts=0, limits=0, retried=0)
            batches[name].append(dict(case=case, details=d, counts=c, workers=[dict(counts=c, drained_calls=0)]))
    return batches, builds


class Activity(unittest.TestCase):
    def test_phase_evidence_and_flags(self):
        self.assertEqual(a.patches(False), ("experiment.patch", "activity.patch"))
        builds = fixture(a.PHASE)[1]
        for name, info in builds.items():
            info.update(reuse_min=16, generator_sha256="b"*64, build="release", binary_sha256=name)
        with (patch.object(a.paired, "source_digest", return_value="a"*64),
              patch.object(a.paired, "identity", side_effect=lambda path: builds[path.parents[1].name])):
            proof = a.evidence(Path("root"), phase=True)
            self.assertEqual(proof["features"], a.PHASE)
            self.assertEqual(tuple(proof["patches"]), ("experiment.patch", "phase.patch", "activity.patch"))
            builds["matched"]["reuse"] = "plain"
            with self.assertRaisesRegex(ValueError, "wrong diagnostic"):
                a.evidence(Path("root"), phase=True)

    def test_phase_plain_misses_and_all_hits(self):
        batches, builds = fixture(a.PHASE)
        rows = list(csv.DictReader(io.StringIO(a.table(batches, builds, phase=True).decode())))
        self.assertEqual(len(rows), 32)
        for row in rows:
            expected = {"ordered": 0, "phase": 0, "matched": 2, "plain": 1}
            self.assertEqual(int(row["extra_rereads"]), expected[row["variant"]])
        with self.assertRaisesRegex(ValueError, "missing variant"):
            a.table(batches, builds)
        data = {name: counters("vacation", name) for name in a.PHASE}
        data["plain"] = data["matched"].copy()
        a.compare("vacation", data)
        for field in ("scanned_entries", "revalidate_entries"):
            data["plain"][field] += 1
        with self.assertRaisesRegex(ValueError, "position-miss"):
            a.compare("vacation", data)
        for name in ("phase", "matched"):
            data = {k: counters("vacation", k) for k in a.PHASE}
            data[name] = data["plain"]
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "wrong phase"):
                a.compare("vacation", data)

    def test_fixed_prefetch_is_distinct_from_reuse(self):
        rows = {name: counters("intruder", name) for name in a.FEATURES}
        for d in rows.values():
            # The first two distinct reads omit validations of length 0 and 1.
            d["prefetched"] = 2
            d["revalidate_calls"] -= 2
            d["validations"] -= 2
            d["revalidate_entries"] -= 1
            d["scanned_entries"] -= 1
        a.compare("intruder", rows)
        rows["always"]["prefetched"] += 1
        with self.assertRaisesRegex(ValueError, "inconsistent activity"):
            a.compare("intruder", rows)
        # Account for the extra hint as an alias instead of an initial read.
        rows["always"]["rereads"] -= 1
        for name in ("ordered", "capacity", "prefix"):
            d = rows[name]
            d["prefetched"] += 1
            d["revalidate_calls"] -= 1
            d["validations"] -= 1
            d["revalidate_entries"] -= 2
            d["scanned_entries"] -= 2
        with self.assertRaisesRegex(ValueError, "wrong reuse policy"):
            a.compare("intruder", rows)

    def test_missed_reuses_cost_between_one_and_fifteen_each(self):
        for cost in (0, 1, 15, 16):
            rows = {name: counters("vacation", name) for name in a.FEATURES}
            # Preserve all other identities and save 16 entries in prefix.
            for name in ("ordered", "prefix"):
                rows[name]["revalidate_entries"] += cost-2
                rows[name]["scanned_entries"] += cost-2
            with self.subTest(cost=cost):
                if cost in (1, 15):
                    a.compare("vacation", rows)
                else:
                    with self.assertRaisesRegex(ValueError, "short-prefix"):
                        a.compare("vacation", rows)

    def test_all_inputs_and_policies(self):
        result = a.table(*fixture()).decode()
        rows = list(csv.DictReader(io.StringIO(result)))
        self.assertEqual(len(rows), 32)
        for row in rows:
            small = row["app"] == "intruder"
            expected = {"ordered": 0, "always": 2, "capacity": 0 if small else 2, "prefix": 0 if small else 1}
            self.assertEqual(int(row["extra_rereads"]), expected[row["variant"]])
            if row["variant"] == "prefix":
                self.assertEqual(int(row["saved_entries"]), 0 if small else 16)

    def test_threshold_and_non_applicable_build(self):
        for app, invalid, source in [("intruder", "capacity", "always"), ("vacation", "prefix", "always"),
                                     ("labyrinth", "capacity", "ordered")]:
            data = {name: counters(app, name) for name in a.FEATURES}
            data[invalid] = data[source]
            with self.subTest(app=app), self.assertRaises(ValueError):
                a.compare(app, data)

    def test_rejects_changed_counts_inputs_and_partial_applications(self):
        for field, value in [("input_sha256", "c"*64), ("success", 0), ("attempts", 2),
                             ("rounds", 0), ("build_reuse", "off"), ("scanned_entries", 1),
                             ("position_hits", 4), ("slot_calls", 0), ("cas_attempts", 3)]:
            batches, builds = fixture()
            row = batches["prefix"][0]
            section, = [part for part in (row["counts"], row["details"], row["details"]["activity"])
                        if field in part]
            section[field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                a.table(batches, builds)
        batches["prefix"].pop()
        with self.assertRaises(ValueError):
            a.table(batches, builds)


if __name__ == "__main__":
    unittest.main()
