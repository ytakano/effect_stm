"""Synthetic STAMP blocks only. No timing or release binaries required."""
import csv
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

if __package__:
    from . import timing as t
else:
    import timing as t

from bench.applications.records import encode, seal
from bench.stamp import runner


def sample(number, matrix=False):
    candidate = "matched" if matrix else "always"
    builds = {"ordered": "a"*64, candidate: "b"*64}
    pair = dict(block="sample", stage="matrix-stamp" if matrix else "vacation",
                comparison=candidate, pairs="12" if matrix else "6",
                left="ordered", right=candidate, suite="stamp", app="vacation", input="1",
                method="ss", workers="1", pair=str(number), first="left" if number%2 else "right",
                input_sha256="c"*64, speed="2.0")
    group = dict(rows=[], hashes=[], binding=dict(builds={}))
    for side, rate, rounds, work, reset in (("left", 10, 2, 600, 250), ("right", 20, 4, 800, 100)):
        case = dict(app="vacation", variant=1, workers=1, engine="ss", seed=number, mode="none",
                    series="throughput" if matrix else "probe",
                    pair=dict(comparison=candidate, number=number, side=side))
        counts = dict(units=rate, success=rate, attempts=rate, calls=rate, conflicts=0, limits=0,
                      rounds=rounds, round_ns=work, reset_ns=reset)
        group["rows"].append(dict(case=case, details=dict(input_sha256=pair["input_sha256"]),
            counts=counts, workers=[dict(counts=counts.copy(), elapsed_ns=1000)], rate=rate))
        group["hashes"].append(builds[pair[side]])
        group["binding"]["builds"][side] = dict(binary_sha256=builds[pair[side]])
        pair.update({side+"_"+k: str(counts[k]) for k in t.TOTALS})
        pair[side+"_rate"] = str(rate)
    if number%2 == 0:
        group["rows"].reverse()
        group["hashes"].reverse()
    return pair, group, builds


class Timing(unittest.TestCase):
    def test_coordinator_and_ratio_even_if_right_ran_first(self):
        for number in (1, 2):
            row = t.timing(*sample(number))
            self.assertEqual((row["left_reset_fraction"], row["right_reset_fraction"]), (.25, .1))
            self.assertEqual(row["round_speed"], 1.5)
        pair, group, builds = sample(1)
        row = group["rows"][0]
        for counts in (row["counts"], row["workers"][0]["counts"]):
            counts.update(rounds=0, round_ns=0, reset_ns=0)
        self.assertIsNone(t.timing(pair, group, builds)["round_speed"])

    def test_rejects_changed_pair_or_evidence(self):
        for matrix in (False, True):
            with self.assertRaisesRegex(ValueError, "foreign case"):
                t.timing(*sample(1, matrix), matrix=not matrix)
        for key, value in (("left_calls", "7"), ("right_rate", "11"), ("app", "kmeans"),
                           ("input_sha256", "z"*64), ("right", "ordered"), ("speed", "3")):
            pair, group, builds = sample(1)
            pair[key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                t.timing(pair, group, builds)
        for change in ("order", "duplicate", "elapsed"):
            pair, group, builds = sample(1)
            if change == "order":
                group["rows"].reverse()
            elif change == "duplicate":
                group["rows"][1]["case"]["pair"]["side"] = "left"
            else:
                group["rows"][0]["workers"][0]["elapsed_ns"] = 849
            with self.subTest(change=change), self.assertRaises(ValueError):
                t.timing(pair, group, builds)

    def test_block_receipt_and_coverage(self):
        for matrix in (False, True):
            with self.subTest(matrix=matrix):
                self.check_block(matrix)

    def check_block(self, matrix):
        root = Path(self.enterContext(TemporaryDirectory())).resolve()
        folder = root/"sample"
        folder.mkdir()
        pair, _, builds = sample(1, matrix)
        evidence = dict(builds={v: dict(info=dict(binary_sha256=sha)) for v, sha in builds.items()})
        preflight = root/"preflight.json"
        preflight.write_text(encode(seal(dict(evidence=evidence))))
        n = int(pair["pairs"])
        runner.seal(folder/"options.gz", dict(stage=pair["stage"], comparison=pair["comparison"],
                                              pairs=n, long=matrix))
        pairs = []
        for i in range(n):
            pair, group, _ = sample(i+1, matrix)
            pairs.append(pair)
            group["binding"]["preflight"] = t.file_hash(preflight)
            runner.seal(folder/f"group-{2*i:03}.gz", group)
            for row in group["rows"]:
                row["case"]["mode"] = "all"
                if matrix:
                    row["case"]["series"] = "latency"
            runner.seal(folder/f"group-{2*i+1:03}.gz", group)
        runner.seal(folder/"complete.gz", t.receipt(folder))
        block = {k: pair[k] for k in t.LABELS}
        block["receipt"] = t.file_hash(folder/"complete.gz")

        def write(name, rows):
            with (root/name).open("w", newline="") as fp:
                writer = csv.DictWriter(fp, tuple(rows[0]))
                writer.writeheader()
                writer.writerows(rows)

        write("blocks.csv", [block])
        write("pairs.csv", pairs if matrix else [*pairs, dict(pair, suite="short", app="read8")])
        self.assertEqual(len(t.collect(root, root, matrix=matrix)), n)
        with self.assertRaisesRegex(ValueError, "wrong .* block"):
            t.collect(root, root, matrix=not matrix)
        for rows in (pairs[:-1], pairs+[pair]):
            write("pairs.csv", rows)
            with self.assertRaises(ValueError):
                t.collect(root, root, matrix=matrix)
        write("pairs.csv", pairs)
        (folder/"group-000.gz").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "block receipt"):
            t.collect(root, root, matrix=matrix)


if __name__ == "__main__":
    unittest.main()
