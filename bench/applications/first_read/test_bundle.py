"""Check the offline comparisons across independent layout runs."""
import gzip
import unittest

from ..records import decode, digest, encode
from . import bundle, design
from .test_tables import fixture


class CounterPairs(unittest.TestCase):
    def test_pair_within_blocks_before_taking_medians(self):
        info = fixture("pmu", 12)
        for row in info["results"]:
            i = (row["plan"]["block"] - 1) % 4
            for sample in row["results"]:
                calls = sample["calls"]
                if sample["arm"] == "ordered":
                    sample["counts"]["cycles"] = calls * (i + 1)
                elif sample["arm"] == "fast":
                    sample["counts"]["cycles"] = calls * (2, 8, 3, 1)[i]
                    sample["counts"]["cache-misses"] = calls
        singles, pairs = bundle.paired_counters(info)
        self.assertEqual(len(pairs), 6 * len(design.conditions("pmu")))
        # Both arms have median 2.5, but their paired ratios are 2, 4, 1 and 0.25.
        self.assertEqual([r["cycles"] for r in singles[:2]], [2.5, 2.5])
        row = pairs[0]
        self.assertEqual((row["left"], row["right"]), ("ordered", "fast"))
        self.assertEqual((row["cycles"], row["cycles_low"], row["cycles_high"]), (1.5, .25, 4))
        self.assertEqual((row["cycles_delta"], row["cycles_lower"]), (.5, 3))
        self.assertEqual(row["cache-misses_delta"], 1)
        self.assertNotIn("cache-misses", row)


class Bundle(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.data = cls.layout_data("single")

    @staticmethod
    def layout_data(study):
        artifacts = {layout: dict(binary=digest([layout, "stamp"]), short=digest([layout, "short"]),
                                  generator="a"*64, links={"cc": "b"*64})
                     for layout in design.LAYOUTS}
        data = {"artifacts.json": encode(artifacts).encode()}
        for i, (layout, stage) in enumerate(bundle.cases(study)):
            info = fixture(stage, 12, study)
            info.update(layout=layout, header=digest([layout, stage]), binary=artifacts[layout]["binary"],
                        short=artifacts[layout]["short"])
            info["environment"].update(boot="same boot", kernel="same kernel", worker_cpus="2,4,6,8,10,12,14")
            for row in info["results"]:
                for sample in row["results"]:
                    sample["start"] += i * 10**12
                    sample["end"] += i * 10**12
            data[f"{layout}-{stage}.json.gz"] = bundle.compact(info)
        return data

    def render_with(self, name, info):
        changed = gzip.compress(encode(info).encode(), compresslevel=1)
        return bundle.render(self.data | {name: changed}, "single")

    def test_complete_layouts_and_redacted_boot_id(self):
        info = decode(gzip.decompress(self.data["normal-pmu.json.gz"]))
        self.assertEqual(info["environment"]["boot"], digest("same boot"))
        tables = bundle.render(self.data, "single")
        self.assertEqual({name: len(data.splitlines()) - 1 for name, data in tables.items()},
                         {"comparisons.csv": 3*22*6, "counters.csv": 3*7*4, "counter-pairs.csv": 3*7*6})

    def test_required_stages_for_every_layout(self):
        for study in ("compact", "combine", "early", "bound", "isolated"):
            arms, pairs = (4, 6) if study == "isolated" else (6, 15)
            data = self.layout_data(study)
            tables = bundle.render(data, study)
            self.assertEqual({name: len(raw.splitlines()) - 1 for name, raw in tables.items()},
                             {"comparisons.csv": 3*24*pairs, "counters.csv": 3*7*arms,
                              "counter-pairs.csv": 3*7*pairs})
            for layout in design.LAYOUTS:
                for stage in ("pmu", "synth", "screen", "contend"):
                    incomplete = data.copy()
                    del incomplete[f"{layout}-{stage}.json.gz"]
                    with self.subTest(study=study, layout=layout, stage=stage), self.assertRaisesRegex(
                            ValueError, "layout stage"):
                        bundle.render(incomplete, study)
        for study in ("single", "leading"):
            self.assertEqual(bundle.cases(study), tuple((layout, stage) for layout in design.LAYOUTS
                                                        for stage in ("pmu", "synth", "screen")))
            with self.subTest(study=study), self.assertRaisesRegex(ValueError, "layout stage"):
                bundle.render(self.data | {"normal-contend.json.gz": b""}, study)

    def test_missing_stage_or_incompatible_artifacts(self):
        for name in ("layout17-synth.json.gz", "artifacts.json"):
            data = self.data.copy()
            del data[name]
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "missing"):
                bundle.render(data, "single")
        with self.assertRaisesRegex(ValueError, "layout stage"):
            bundle.render(self.data | {"normal-pilot.json.gz": self.data["normal-synth.json.gz"]}, "single")
        for field, error in (("layout", "missing layout"), ("binary", "duplicate binary"),
                             ("generator", "linker inputs"), ("links", "linker inputs")):
            artifacts = decode(self.data["artifacts.json"])
            if field == "layout":
                del artifacts["layout43"]
            else:
                artifacts["layout43"][field] = artifacts["normal"]["binary"]
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, error):
                bundle.render(self.data | {"artifacts.json": encode(artifacts).encode()}, "single")

    def test_mixed_sessions_and_layouts(self):
        name = "normal-synth.json.gz"
        for field, value, error in (("layout", "layout17", "experiment"), ("study", "leading", "experiment"),
                                    ("blocks", 4, "blocks"), ("short", "e"*64, "layout binary"),
                                    ("header", digest(["normal", "pmu"]), "duplicate session"),
                                    ("boot", "c"*64, "hardware"), ("source", "f"*64, "builds")):
            info = decode(gzip.decompress(self.data[name]))
            target = info["environment"] if field == "boot" else info
            target[field] = value
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, error):
                self.render_with(name, info)

    def test_overlap_across_individually_valid_stages(self):
        name = "normal-synth.json.gz"
        info = decode(gzip.decompress(self.data[name]))
        info["results"][0]["results"][0].update(start=0, end=160_000_000)
        with self.assertRaisesRegex(ValueError, "overlapping RAW intervals"):
            self.render_with(name, info)

    def test_different_inputs_across_individually_valid_layouts(self):
        name = "layout17-screen.json.gz"
        info = decode(gzip.decompress(self.data[name]))
        for row in info["results"]:
            if row["plan"]["spec"]["app"] == "labyrinth":
                for sample in row["results"]:
                    sample["input_sha256"] = "f"*64
        with self.assertRaisesRegex(ValueError, "different STAMP input"):
            self.render_with(name, info)
