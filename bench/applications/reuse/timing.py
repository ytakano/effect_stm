"""Supplement an already verified screen with worker 0's completed rounds and resets.

The round speed ratio excludes resets and incomplete rounds. It is not used
for screening. A pair without a complete round on either side has no ratio.
"""
import argparse
import csv
from operator import itemgetter
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from bench.applications.records import decode, file_hash, require, unseal
from bench.applications.reread.quick import receipt
from bench.stamp.runner import read

LABELS = ("block", "stage", "comparison", "left", "right", "pairs")
KEY = ("suite", "app", "input", "method", "workers", "pair")
TOTALS = ("units", "success", "calls", "attempts", "conflicts", "limits")
TIMES = ("rounds", "round_ns", "reset_ns")


def table(path):
    with path.open(newline="") as fp:
        reader = csv.DictReader(fp, strict=True)
        rows = list(reader)
        require(rows and len(reader.fieldnames) == len(set(reader.fieldnames))
                and all(None not in row and None not in row.values() for row in rows), f"invalid {path}")
        return rows


def timing(pair, group, builds, *, matrix=False):
    number, workers = int(pair["pair"]), int(pair["workers"])
    first = "left" if number % 2 else "right"
    require(pair["first"] == first and 1 <= number <= int(pair["pairs"]), "wrong pair order")
    sides = ("left", "right") if first == "left" else ("right", "left")
    result = {k: pair[k] for k in (*LABELS, *KEY, "first", "input_sha256", "speed")}
    for side, row, sha in zip(sides, group["rows"], group["hashes"], strict=True):
        expected = dict(app=pair["app"], variant=int(pair["input"]), workers=workers, mode="none",
                        engine=pair["method"], series="throughput" if matrix else "probe", seed=number,
                        pair=dict(comparison=pair["comparison"], number=number, side=side))
        require(row["case"] == expected and row["details"]["input_sha256"] == pair["input_sha256"]
                and group["binding"]["builds"][side]["binary_sha256"] == sha == builds[pair[side]],
                "foreign case, input or binary")
        counts, records = row["counts"], row["workers"]
        require(len(records) == workers > 0 and float(pair[side+"_rate"]) == row["rate"] > 0
                and all(int(pair[side+"_"+k]) == counts[k] for k in TOTALS)
                and all(sum(w["counts"][k] for w in records) == counts[k] for k in (*TOTALS, *TIMES)),
                "different worker totals or rate")
        # Only the coordinator accumulates these two non-overlapping intervals.
        elapsed = records[0]["elapsed_ns"]
        require(all(type(counts[k]) is int and counts[k] >= 0 and counts[k] == records[0]["counts"][k]
                    for k in TIMES) and (counts["rounds"] == 0) == (counts["round_ns"] == 0)
                and elapsed > 0 and counts["round_ns"] + counts["reset_ns"] <= elapsed,
                "invalid coordinator times")
        result.update({side+"_"+k: counts[k] for k in TIMES})
        result[side+"_elapsed_ns"] = elapsed
        result[side+"_reset_fraction"] = counts["reset_ns"]/elapsed
    require(float(pair["speed"]) == float(pair["right_rate"])/float(pair["left_rate"]), "wrong speed ratio")
    a, b = result["left_rounds"], result["right_rounds"]
    result["round_speed"] = result["left_round_ns"]*b/(result["right_round_ns"]*a) if a and b else None
    return result


def collect(root, exported, *, matrix=False):
    preflight = root/"preflight.json"
    evidence = unseal(decode(preflight.read_bytes()))["evidence"]
    builds = {k: v["info"]["binary_sha256"] for k, v in evidence["builds"].items()}
    groups, seen = {}, set()
    for block in table(exported/"blocks.csv"):
        name = block["block"]
        folder = root/name
        require(folder.resolve() == folder and root in folder.parents and block["receipt"] not in seen,
                "foreign or duplicate block")
        seen.add(block["receipt"])
        complete = folder/"complete.gz"
        require(block["receipt"] == file_hash(complete) and read(complete) == receipt(folder),
                "changed block receipt")
        options = read(folder/"options.gz")
        stage = options["stage"]
        if matrix:
            require(stage in ("matrix-stamp", "matrix-short") and options["pairs"] == 12
                    and options["comparison"] in ("ordered-aa", "matched"), "wrong matrix block")
        else:
            require(stage in ("main", "vacation", "guard"), "wrong screen block")
        require(options["long"] is (stage == "matrix-stamp")
                and all(block[k] == str(options[k]) for k in ("stage", "comparison", "pairs")),
                "different screening options")
        groups[name] = block, {}
        for path in sorted(folder.glob("group-*.gz")):
            group = read(path)
            case = group["rows"][0]["case"]
            if case["mode"] == "all":
                require(case["series"] == ("latency" if matrix else "probe"), "wrong latency series")
                continue
            key = ("stamp", case["app"], str(case["variant"]), case["engine"],
                   str(case["workers"]), str(case["pair"]["number"]))
            require(group["binding"]["preflight"] == file_hash(preflight) and key not in groups[name][1],
                    "different preflight or duplicate group")
            groups[name][1][key] = path
    result = []
    for pair in table(exported/"pairs.csv"):
        require(pair["block"] in groups and pair["suite"] in ("stamp", "short"), "unknown pair")
        block, paths = groups[pair["block"]]
        require(all(block[k] == pair[k] for k in LABELS), "different block labels")
        if matrix:
            require(block["stage"] == "matrix-" + pair["suite"], "wrong matrix suite")
        if pair["suite"] == "stamp":
            path = paths.pop(itemgetter(*KEY)(pair), None)
            require(path is not None, "missing or duplicate STAMP pair")
            result.append(timing(pair, read(path), builds, matrix=matrix))
    require(result and not any(paths for _, paths in groups.values()), "unmatched STAMP observations")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("root", "exported", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--matrix", action="store_true", help="use the separate 12-pair matrix export")
    args = parser.parse_args()
    rows = collect(args.root.resolve(), args.exported, matrix=args.matrix)
    with args.output.open("x", newline="") as fp:
        writer = csv.DictWriter(fp, tuple(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


if __name__ == "__main__":
    main()
