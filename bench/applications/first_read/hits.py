"""Count the actual hint paths during complete, untimed STAMP rounds."""
import argparse
import os
from pathlib import Path
import subprocess

from bench.stamp import audit, paired, runner
from ..records import decode, encode, file_hash, integer, require, seal, unseal
from . import design, observe, tables


ARMS = design.ARMS["leading"]
CASES = [dict(app=app, variant=v, seed=1, mode="none", series="first-counts", engine="ss", workers=1)
         for app in ("labyrinth", "kmeans", "intruder", "vacation") for v in range(2)]
SCANS = ("slot_entries", "pending_entries", "link_entries", "revalidate_entries", "finalize_entries")
KEYS = ("reads", "read_single", "read_leading", "read_first", "read_after_hint_miss",
        "commit_calls", "commit_read_only", "commit_one_write", "commit_update",
        "read_cap", "write_cap", "slot_calls", "slot_first", "slot_hits", "position_hits", "rereads",
        *SCANS, "revalidate_calls", "finalize_calls", "prefetched", "cas_attempts", "scanned_entries", "validations")
VARIABLE = {"read_first", "rereads", "revalidate_calls", "revalidate_entries", "scanned_entries", "validations"}


def verify_counts(app, variant, arm, counts, d, details):
    require(set(d) == set(KEYS) and all(integer(n) and n < 2**64 for n in d.values()), "invalid counter")
    require(counts["rounds"] == 1 and counts["units"] == observe.UNITS[app][variant] == details["units_per_round"]
            and counts["conflicts"] == counts["limits"] == 0, "not a serial round")
    require((d["read_cap"], d["write_cap"]) == audit.LAYOUTS[app][1:3], "wrong log size")
    require(d["commit_calls"] == counts["calls"]
            and d["commit_update"] <= d["commit_one_write"] <= d["commit_calls"] - d["commit_read_only"]
            and d["finalize_calls"] == d["commit_calls"] - d["commit_read_only"], "invalid commit paths")
    require(d["slot_calls"] == d["slot_first"] + d["slot_hits"] <= d["reads"]
            and d["slot_calls"] == d["revalidate_calls"] + d["rereads"] + d["prefetched"]
            and d["position_hits"] <= d["rereads"] <= d["slot_hits"]
            and d["rereads"] == d["position_hits" if arm == "ordered" else "slot_hits"]
            and d["scanned_entries"] == sum(d[k] for k in SCANS)
            and d["validations"] == d["revalidate_calls"] + d["finalize_calls"], "invalid scans")
    single, leading = d["read_single"], d["read_leading"]
    first = single if arm in ("single", "leading", "split", "wide") else 0
    if arm in ("leading", "wide"):
        first += leading
    require(d["read_first"] == first and d["read_after_hint_miss"] == 0
            and single + leading <= min(counts["calls"], d["reads"]), "unexpected hint path")
    # The oracle is for coverage of these frozen inputs. No name reaches the STM policy.
    if app == "kmeans":
        epochs = (4, 3)[variant]
        k = (40, 15)[variant]
        claims = (2048 + 2)//3 - 1
        require(single == epochs*(claims + 2) and leading == epochs*(2048 + k)
                and counts["calls"] == epochs*(2048 + claims + 2 + k) + (epochs-1)*(k+1),
                "wrong K-means dispatch counts")
        # Only chunk claims and publishing the change count update one cell.
        # Reading that count and aggregating each cluster are read-only.
        require(d["commit_update"] == d["commit_one_write"] == epochs*(claims + 1)
                and d["commit_read_only"] == epochs*(k + 1), "wrong K-means commit counts")
    else:
        require(single == int(app == "intruder"), "unexpected single-read frequency")
        if app == "intruder":
            packets = details["packets_per_round"]
            require(leading == 2*packets+1 and counts["calls"] == 3*packets+2
                    and d["prefetched"] == 2*packets, "wrong Intruder dispatch counts")
        elif app == "labyrinth":
            copies = (12, 27)[variant] * details["searches"]
            require(leading == counts["units"] + 1 + copies, "wrong Labyrinth dispatch counts")
        else:
            require(app == "vacation" and 0 < leading == details["delete_requests"] and counts["calls"] == 4096,
                    "wrong Vacation dispatch counts")


def results(record):
    build = record["build"]
    require(set(record["arms"]) == set(ARMS), "incomplete diagnostic")
    expected = {}
    result = []
    for arm in ARMS:
        rows = record["arms"][arm]
        require([r["case"] for r in rows] == CASES, "missing or reordered diagnostic")
        for row in rows:
            c, d, counts = row["case"], row["details"], row["counts"]
            paired.check_row(row, {k: v for k, v in build.items() if k != "reuse"})
            observe._trial(d, arm, True, build)
            observe._stamp_counts(row)
            app, variant = c["app"], c["variant"]
            activity = d["activity"]
            verify_counts(app, variant, arm, counts, activity, d)
            keys = (app, variant)
            signature = (d["input_sha256"], [counts[k] for k in observe.COUNTERS],
                         {k: v for k, v in activity.items() if k not in VARIABLE})
            require(expected.setdefault(keys, signature) == signature, "different serial execution")
            if arm != "ordered":
                workload = {k: activity[k] for k in VARIABLE if k != "read_first"}
                require(expected.setdefault((keys, "reuse"), workload) == workload, "changed validation work")
            result.append(dict(app=app, input=variant, arm=arm, calls=counts["calls"], units=counts["units"],
                               searches=d.get("searches"), packets_per_round=d.get("packets_per_round"),
                               delete_requests=d.get("delete_requests"),
                               input_sha256=d["input_sha256"], **{k: activity[k] for k in KEYS}))
    return tables.csv_bytes(result)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("binary", type=Path)
    cli.add_argument("out", type=Path)
    cli.add_argument("--check", action="store_true")
    args = cli.parse_args()
    build = paired.identity(args.binary)
    require(paired.source_digest() == build["source_sha256"], "diagnostic source differs")
    path = args.out/"raw.json"
    if args.check:
        record = unseal(decode(path.read_bytes()))
    else:
        args.out.mkdir(parents=True)
        record = dict(build=build, arms={})
        for arm in ARMS:
            rows = subprocess.check_output([args.binary, "stamp", "smoke"], input=runner.packed([0, CASES]),
                                           timeout=300, env=dict(os.environ, EFFECT_STM_TRIAL=arm))
            record["arms"][arm] = decode(rows)
        path.write_text(encode(seal(record))+"\n")
    require(record["build"] == build and file_hash(args.binary) == build["binary_sha256"], "binary changed")
    csv = results(record)
    if args.check:
        require((args.out/"hits.csv").read_bytes() == csv, "altered counts")
    else:
        (args.out/"hits.csv").write_bytes(csv)


if __name__ == "__main__":
    main()
