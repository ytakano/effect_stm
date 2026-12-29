"""Compare reuse policies in balanced blocks and recheck the saved tables offline."""

import argparse
import csv
from hashlib import sha256
import io
import json
import os
from pathlib import Path
from statistics import median

if __package__:
    from . import probe
else:
    import probe


VARIANTS = (*probe.FEATURES, "control")
BASES = {"ordered": "speed", "always": "always_speed", "capacity": "capacity_speed"}
CONFIG = ("ordered", "reread", "reuse_mode", "reuse_min", "checksum")
SYNTHETIC = ("case", "n", "period", "read_cap", "requests")
GRAPH = ("mode", "pick", "compact", "transactions", "rounds")
COLUMNS = ("case", "mapping", "variant", *SYNTHETIC[1:], *GRAPH, *CONFIG)
TABLES = {
    "diagnostics.csv": (*COLUMNS, *sorted(probe.COUNTERS)),
    "blocks.csv": (*COLUMNS, "block", "order", "elapsed_ns", "ns", *BASES.values()),
    "medians.csv": ("case", "mapping", "variant", "ns", "speed", "speed_min", "speed_max", "wins",
                    "always_speed", "always_min", "always_max", "always_wins",
                    "capacity_speed", "capacity_min", "capacity_max", "capacity_wins"),
}


def orders():
    # Every position and every directed adjacent pair occurs twice.
    rotations = [tuple(VARIANTS[(i + k) % 5] for i in (0, 1, 4, 2, 3)) for k in range(5)]
    return rotations + [r[::-1] for r in rotations]


def compare(case, mapping, rows, dense):
    baseline = rows["ordered"]
    if baseline != rows["control"]:
        raise ValueError(f"{case}.{mapping}: inconsistent control diagnostics")
    fixed = probe.COUNTERS - {"revalidate", "revalidate_calls", "rereads", "scanned_entries"}
    for variant, row in rows.items():
        if any(row[k] != baseline[k] for k in fixed):
            raise ValueError(f"{case}.{mapping} {variant}: changed lookup or commit counts")
        if mapping == "permuted":
            # Slot permutation changes pending scans but preserves collisions modulo 64.
            if any(row[k] != dense[case][variant][k]
                   for k in probe.COUNTERS - {"pending", "scanned_entries"}):
                raise ValueError(f"{case} {variant}: inconsistent mappings")
    if mapping == "dense":
        dense[case] = rows
    if mapping != "synthetic" and any(rows["always"][k] != rows["capacity"][k]
                                      for k in probe.COUNTERS):
        raise ValueError(f"{case}.{mapping}: capacity differs from always")


def summarize(samples):
    for (case, mapping, variant), rows in samples.items():
        result = dict(case=case, mapping=mapping, variant=variant, ns=median(r["ns"] for r in rows))
        for key in BASES.values():
            values = [r[key] for r in rows]
            prefix = key.removesuffix("_speed")
            result[key] = median(values)
            result[prefix + "_min"] = min(values)
            result[prefix + "_max"] = max(values)
            result["wins" if key == "speed" else prefix + "_wins"] = sum(v > 1 for v in values)
        yield result


def schedule():
    groups = [(tuple(probe.CASES), "synthetic")]
    groups.extend(((case,), mapping) for case, mapping in probe.CONDITIONS)
    for diag in (True, False):
        for cases, mapping in groups:
            for block, order in enumerate([VARIANTS] if diag else orders()):
                yield cases, mapping, diag, block, order


def collect(invoke):
    """Use the same schedule for live invocations and replay of saved probe rows."""
    diagnostics, blocks, samples, dense = [], [], {}, {}
    for cases, mapping, diag, block, order in schedule():
        batch = {}
        for variant in order:
            binary = "ordered" if variant == "control" else variant
            rows = invoke(cases, mapping, binary, diag)
            batch[variant] = dict(zip(cases, rows, strict=True))
        if diag:
            for case in cases:
                compare(case, mapping, {v: batch[v][case] for v in order}, dense)
        for index, variant in enumerate(order):
            for case, raw in batch[variant].items():
                row = dict(raw, case=case, mapping=mapping, variant=variant)
                if mapping == "synthetic":
                    row["rounds"] = row["requests"]
                if diag:
                    diagnostics.append(row)
                    continue
                elapsed = row["elapsed_ns"]
                row.update(block=block, order=index, ns=elapsed / row["rounds"])
                for base, key in BASES.items():
                    row[key] = batch[base][case]["elapsed_ns"] / elapsed
                blocks.append(row)
                samples.setdefault((case, mapping, variant), []).append(row)
    return {"diagnostics.csv": diagnostics, "blocks.csv": blocks, "medians.csv": summarize(samples)}


def render(name, rows):
    stream = io.StringIO()
    writer = csv.DictWriter(stream, TABLES[name], lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)
    return stream.getvalue().encode()


def encode(obj):
    return (json.dumps(obj, indent=2, allow_nan=False) + "\n").encode()


def run(build, inputs, output):
    cpus = os.sched_getaffinity(0)
    if len(cpus) != 1:
        raise ValueError("pin to one CPU with taskset")
    driver = probe.digest(Path(__file__))
    record = probe.preflight(build, inputs)
    output.mkdir(parents=True)

    def invoke(cases, mapping, binary, diag):
        if cpus != os.sched_getaffinity(0):
            raise ValueError("CPU changed")
        if mapping == "synthetic":
            return probe.synthetic(build, binary, diag)
        return [probe.graph(build, inputs, binary, cases[0], mapping, diag)]

    tables = collect(invoke)
    if (record != probe.preflight(build, inputs) or driver != probe.digest(Path(__file__))
            or cpus != os.sched_getaffinity(0)):
        raise ValueError("measurement inputs, driver or CPU changed")
    record.update(cpu=next(iter(cpus)), driver=driver, tables={})
    for name, rows in tables.items():
        data = render(name, rows)
        with (output / name).open("xb") as stream:
            stream.write(data)
        record["tables"][name] = sha256(data).hexdigest()
    record["checksum"] = sha256(encode(record)).hexdigest()
    (output / "provenance.json").write_bytes(encode(record))
    check(output)


def decode(row, keys):
    raw = {}
    for key in keys:
        value = row[key]
        if key in ("case", "mode", "reuse_mode"):
            raw[key] = value
        elif key in ("ordered", "reread", "pick", "compact"):
            if value not in ("True", "False"):
                raise ValueError(f"invalid {key}")
            raw[key] = value == "True"
        else:
            raw[key] = int(value)
    return raw


def check(output):
    record = json.loads((output / "provenance.json").read_bytes(), object_pairs_hook=probe.unique)
    reference = json.loads(probe.REFERENCE.read_bytes(), object_pairs_hook=probe.unique)
    checksum = record.pop("checksum")
    if (checksum != sha256(encode(record)).hexdigest()
            or record["driver"] != probe.digest(Path(__file__))
            or record["build"]["sources"] != probe.sources()
            or record["build"]["features"] != probe.FEATURES
            or record["build_sha256"] != sha256(encode(record["build"])).hexdigest()
            or record["inputs"] != reference["inputs"]
            or record["inputs_sha256"] != reference["inputs_sha256"]
            or record["prefix"].keys() != record["inputs"].keys()
            or type(record["cpu"]) is not int or record["cpu"] < 0):
        raise ValueError("inconsistent provenance")
    data = {name: (output / name).read_bytes() for name in TABLES}
    if record["tables"] != {k: sha256(v).hexdigest() for k, v in data.items()}:
        raise ValueError("changed tables")
    readers = {diag: csv.DictReader(io.StringIO(data[name].decode()))
               for diag, name in ((True, "diagnostics.csv"), (False, "blocks.csv"))}

    def replay(cases, mapping, binary, diag):
        fields = SYNTHETIC if mapping == "synthetic" else GRAPH
        keys = (*fields, *CONFIG, *(probe.COUNTERS if diag else ("elapsed_ns",)))
        rows = []
        for case in cases:
            row = next(readers[diag], None)
            if row is None:
                raise ValueError("missing probe row")
            raw = decode(row, keys)
            if mapping == "synthetic":
                probe.check_synthetic(raw, case, binary, diag)
            else:
                prefix = record["prefix"][f"{case}.{mapping}"]
                probe.check_graph(raw, case, mapping, binary, diag, prefix)
            rows.append(raw)
        return rows

    # Rebuilding every byte checks labels, order, block membership, derived
    # columns and row counts, including fields unused by one of the two probes.
    for name, rows in collect(replay).items():
        if data[name] != render(name, rows):
            raise ValueError(f"inconsistent {name}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    measure = commands.add_parser("run")
    measure.add_argument("build", type=Path)
    measure.add_argument("inputs", type=Path)
    measure.add_argument("output", type=Path)
    commands.add_parser("check").add_argument("output", type=Path)
    args = parser.parse_args()
    if args.command == "run":
        run(args.build, args.inputs, args.output)
    else:
        check(args.output)
