"""Cross-check distributed releases and repeat runs, then tabulate STAMP guardrails."""
import argparse
import csv
from decimal import Decimal, InvalidOperation
import gzip
from itertools import combinations, product
from pathlib import Path

from ..first_read import series, tables
from ..optimization.environment import disjoint
from ..records import decode, digest, require, unseal
from .view import ACTIVE, LAYOUTS


DATA = Path(__file__).resolve().parent/"data"
RECHECK = (("labyrinth", 1, 7), ("vacation", 0, 7))
ARMS = ("mutex", "ordered", "matched-ro", "pair-ro")
METRICS = ("speed", "p99", "success", "limit")


def read(path):
    return unseal(decode(gzip.decompress(path.read_bytes())))


def repeats(directory):
    """Use every process interval, including prefixes rejected by clock checks."""
    builds, intervals, boots = {}, [], set()
    for name in ("placement", "robust"):
        for suffix in ("", "-repeat"):
            data = read(directory/(name+suffix)/"samples.json.gz")
            build = data["build"]
            require(build and digest(build) == digest(builds.setdefault(name, build)), f"changed {name} build")
            env = data["environment"]
            require(series.sha256(env["boot"]) and len(data["samples"]) == env["processes"] > 0,
                    f"incomplete {name} evidence")
            boots.add(env["boot"])
            intervals.extend((s["raw"]["start"], s["raw"]["end"]) for s in data["samples"])
    require(len(boots) == 1, "different boots")
    disjoint(intervals)
    return builds["robust"]


def releases(directory, robust):
    libs = {k: robust["libraries"][k] for k in ("stm", "stm_backends")}
    require(all(map(series.sha256, libs.values())) and len(set(libs.values())) == 2, "wrong STM libraries")
    for name in ("alias", "mixed"):
        build = read(directory/name/"samples.json.gz")["build"]
        require(build["libraries"] == libs, f"different {name} libraries")

    cargo = robust["cargo"]
    short = read(directory/"short/samples.json.gz")
    require(short["candidate"] == "pair-ro" and digest(short["build"]) == digest(cargo),
            "different short release or candidate")
    artifacts = decode((directory/"updates/artifacts.json").read_bytes())
    require(set(artifacts) == set(cargo["layouts"]) == set(LAYOUTS) and cargo["study"] == "updates",
            "incomplete updates release")
    for layout in LAYOUTS:
        info, artifact = cargo["layouts"][layout], artifacts[layout]
        ids = {key: info[key+"_sha256"] for key in ("binary", "short")}
        require(all(map(series.sha256, (*ids.values(), info["release"])))
                and all(artifact[k] == v for k, v in ids.items())
                and artifact["generator"] == cargo["base"]["generator_sha256"]
                and digest(artifact["links"]) == cargo["links"], f"different updates release {layout}")
        pilot = decode(gzip.decompress((directory/f"private-pilot/{layout}.json.gz").read_bytes()))
        require(pilot["layout"] == layout and all(pilot[k] == v for k, v in ids.items()),
                f"different private pilot {layout}")
        for suite in ("pilot", "active", "recheck"):
            header = read(directory/suite/f"stamp-mutex/{layout}.json.gz")["header"]
            expected = dict(cargo["base"], binary_sha256=ids["binary"], short_sha256=ids["short"])
            require(header["layout"] == layout and header["suite"] == suite and header["candidate"] == "pair-ro"
                    and header["release"] == info["release"] and digest(header["build"]) == digest(expected),
                    f"different STAMP release {suite}/{layout}")


def rows(path):
    with path.open(encoding="utf-8", newline="") as source:
        reader = csv.DictReader(source)
        fields = reader.fieldnames
        require(fields and len(fields) == len(set(fields)), f"invalid columns in {path}")
        for row in reader:
            require(None not in row and None not in row.values() and row["suite"] == "stamp",
                    f"invalid condition in {path}")
            yield (row["app"], int(row["variant"]), int(row["workers"])), row


def guardrails(row):
    try:
        speed, p99, success, limit = values = tuple(Decimal(row[k]) for k in METRICS)
    except InvalidOperation as exc:
        raise ValueError("invalid metric") from exc
    require(all(v.is_finite() for v in values) and speed > 0 and p99 > 0
            and -1 <= success <= 1 and -1 <= limit <= 1, "invalid metric")
    return dict(speed_ok=speed >= Decimal(".97"), p99_ok=p99 <= Decimal("1.05"),
                success_ok=success >= Decimal("-.01"), limit_ok=limit <= Decimal(".01"))


def decision(directory, cases=ACTIVE):
    """Eligibility and the four per-layout checks are independent of a final adoption decision."""
    conditions, comparisons = {}, {}
    for case, row in rows(directory/"conditions.csv"):
        status, qualifying = row["status"], row["qualifying"].split()
        require(case not in conditions and status in ("eligible", "excluded", "hold")
                and bool(qualifying) == (status == "eligible") and set(qualifying) <= set(ARMS[1:])
                and len(set(qualifying)) == len(qualifying), f"invalid condition {case}")
        conditions[case] = row
    require(set(conditions) == set(cases), "wrong STAMP conditions")
    for case, row in rows(directory/"comparisons.csv"):
        key = case, row["layout"], row["left"], row["right"]
        require(key not in comparisons and row["n"] == "12", f"duplicate or incomplete comparison {key}")
        comparisons[key] = row
    expected = {(c, l, a, b) for c, l, (a, b) in product(cases, LAYOUTS, combinations(ARMS, 2))}
    require(set(comparisons) == expected, "wrong STAMP comparisons")
    report = []
    for case, layout, right in product(cases, LAYOUTS, ARMS[2:]):
        row = comparisons[case, layout, "ordered", right]
        checks = guardrails(row)
        report.append(dict(conditions[case], layout=layout, left="ordered", right=right, n=12,
                           **{k: row[k] for k in METRICS}, **checks, within_bounds=all(checks.values())))
    return tables.csv_bytes(report)


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--data", type=Path, default=DATA, help="root of the study directories and saved tables")
    cli.add_argument("--recheck", action="store_true", help="use the independent two-condition repeat")
    cli.add_argument("--out", type=Path, help="write a new CSV instead of checking the saved decision table")
    args = cli.parse_args(argv)
    releases(args.data, repeats(args.data))
    suite, cases = ("recheck", RECHECK) if args.recheck else ("active", ACTIVE)
    output = decision(args.data/suite/"eligibility", cases)
    if args.out:
        with args.out.open("xb") as stream:
            stream.write(output)
    else:
        root = args.data/"recheck" if args.recheck else args.data
        require(output == (root/"decision.csv").read_bytes(), "different decision table")
    print(f"Verified repeat intervals, releases and {len(cases)*len(LAYOUTS)*2} STAMP comparisons")


if __name__ == "__main__":
    main()
