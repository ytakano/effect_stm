"""Compare Intruder request p99 after the request controller verifies the portable runs."""
import argparse
from collections import defaultdict
from fractions import Fraction
from itertools import combinations, product
from pathlib import Path
from statistics import median

from ..first_read import eligibility, run, series, tables
from ..records import digest, integer, require
from . import check

CASES = (("intruder", 0, 7), ("intruder", 1, 7))
BLOCKS = range(1, 13)


def observation(row, arm):
    c, latency = row["counts"], row["latency"]
    calls, limits = c["calls"], c["limits"]
    require(integer(calls) and integer(limits) and calls > limits and c["units"] == c["success"] > 0,
            "invalid Intruder counts")
    commits = calls - limits
    if arm == "mutex":
        require(row["case"]["engine"] == "mutex" and c["attempts"] == c["conflicts"] == limits == 0
                and latency["all"] == latency["committed"] == latency["request"], "invalid Mutex request")
    else:
        require(row["case"]["engine"] == "ss" and row["details"]["effective_trial"] == arm
                and c["attempts"] - c["conflicts"] == commits and 8*limits <= c["conflicts"] <= 7*calls+limits,
                "inconsistent STM calls")
    if row["case"]["mode"] == "none":
        require(latency["request"]["n"] == 0 and latency["request"]["p99"] is None,
                "unexpected untimed requests")
        units = c["rounds"] * row["details"]["units_per_round"]
        require(units > 0 and c["round_ns"] > 0, "missing complete rounds")
        return eligibility._throughput(c, arm, Fraction(units, c["round_ns"]), Fraction(1),
                                       row["rate"], row["success_rate"])

    if not limits:
        require(latency["all"] == latency["committed"] == latency["request"], "different latency without limits")
    for kind, n in (("request", commits), ("committed", commits), ("all", calls)):
        stat = latency[kind]
        require(integer(stat["n"]) and stat["n"] == n and integer(stat["p99"]) and stat["p99"] > 0,
                "invalid p99 or sample count")
    require(latency["request"]["p99"] >= latency["committed"]["p99"], "request shorter than commit")
    return dict(request=latency["request"]["p99"], committed=latency["committed"]["p99"],
                p99=latency["all"]["p99"], timed_limit=Fraction(limits, calls))


def collect(records, layout, samples, inputs):
    # A rejected process invalidates even the successful arms in that batch.
    last = {r["id"][0]: r["id"][1] for r in records}
    batches, seen = set(), set()
    for record in records:
        index, retry, arm = record["id"]
        if retry != last[index]:
            continue
        require(integer(index) and index < 24 and arm in check.ARMS and record["raw"]["code"] == 0,
                "invalid final batch")
        require((index, arm) not in batches, "duplicate final batch")
        batches.add((index, arm))
        block = index//2 + 1
        for row in record["raw"]["data"]:
            spec = row["case"]
            case = spec["app"], spec["variant"], spec["workers"]
            key = case, index, arm
            require(case in CASES and key not in seen and spec["mode"] == ("none", "all")[index%2]
                    and spec["seed"] == 48+block, "wrong or duplicate request sample")
            seen.add(key)
            run.input_check(inputs, dict(spec, suite="stamp"), row["details"])
            samples[case][layout, arm, block].update(observation(row, arm))
    require(seen == set(product(CASES, range(24), check.ARMS)), "missing request samples")


def load(directory):
    samples = {case: defaultdict(dict) for case in CASES}
    inputs, settings, binaries, releases = {}, set(), set(), set()
    require({p.name for p in directory.glob("*.json.gz")} == {f"{l}.json.gz" for l in check.LAYOUTS},
            "wrong request layouts")
    for layout in check.LAYOUTS:
        data = check.read(directory/f"{layout}.json.gz")
        header = data["header"]
        build, release = header.pop("build"), header.pop("release")
        binary, short = build.pop("binary_sha256"), build.pop("short_sha256")
        require(header.pop("layout") == layout and header["format"] == "stamp-mutex-request-v1"
                and header["suite"] == "request" and header["candidate"] == "pair-ro" and header["blocks"] == 12
                and all(map(series.sha256, (binary, short, release, header["schedule"],
                                            build["source_sha256"], build["generator_sha256"]))),
                "wrong request header")
        settings.add(digest([header, build]))
        binaries.add(binary)
        releases.add(release)
        collect(data["records"], layout, samples, inputs)
    require(len(settings) == 1 and len(binaries) == len(releases) == len(check.LAYOUTS),
            "mixed or repeated request builds")
    return samples


def compare(samples, row):
    layout, left, right = row["layout"], row["left"], row["right"]
    pairs = [(samples[layout, left, b], samples[layout, right, b]) for b in BLOCKS]
    ratios = sorted(Fraction(b["request"], a["request"]) for a, b in pairs)
    committed = median(Fraction(b["committed"], a["committed"]) for a, b in pairs)
    delta = None if left == "mutex" else float(median(b["timed_limit"]-a["timed_limit"] for a, b in pairs))
    return dict(app=row["app"], variant=row["variant"], workers=row["workers"],
                layout=layout, left=left, right=right, n=len(pairs),
                left_request_p99_ns=median(a["request"] for a, _ in pairs),
                right_request_p99_ns=median(b["request"] for _, b in pairs),
                request_p99_low=float(ratios[2]), request_p99=float(median(ratios)),
                request_p99_high=float(ratios[9]), request_wins=sum(r < 1 for r in ratios),
                request_ties=ratios.count(1), all_p99=row["p99"], committed_p99=float(committed),
                all_limit_delta=delta, speed=row["speed"])


def report(root):
    conditions, comparisons, requests = [], [], []
    for (app, variant, workers), samples in load(root/"stamp-mutex").items():
        axes = dict(suite="stamp", app=app, variant=str(variant), workers=workers)
        rows = [dict(axes, **eligibility._compare(samples, layout, left, right))
                for left, right in combinations(check.ARMS, 2) for layout in check.LAYOUTS]
        status, qualifying = eligibility.classify(workers, rows)
        conditions.append(dict(axes, status=status, qualifying=qualifying))
        comparisons.extend(rows)
        requests.extend(compare(samples, row) for row in rows)
    for name, rows in (("conditions", conditions), ("comparisons", comparisons)):
        require(tables.csv_bytes(rows) == (root/f"eligibility/{name}.csv").read_bytes(), f"different {name}")
    return tables.csv_bytes(requests)


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--data", type=Path, default=check.DATA)
    cli.add_argument("--out", type=Path, help="write a new CSV instead of checking request/requests.csv")
    args = cli.parse_args(argv)
    root = args.data/"request"
    output = report(root)
    if args.out:
        with args.out.open("xb") as stream:
            stream.write(output)
    else:
        require(output == (root/"requests.csv").read_bytes(), "different requests.csv")


if __name__ == "__main__":
    main()
