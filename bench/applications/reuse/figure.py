"""Refresh or check the single-worker measurements in the reuse report."""

import argparse
import csv
from hashlib import sha256
import io
import json
from pathlib import Path
from statistics import median

if __package__:
    from . import measure, probe
else:
    import measure
    import probe


HERE = Path(__file__).resolve().parent
PAGE = HERE.parents[2] / "docs/reread_reuse.html"
MARKER = b'<script type="application/json" id="measurements">'
LAYOUTS = {"normal": None, "layout17": 17, "layout43": 43}
VARIANTS = {"initial": measure.VARIANTS,
            "phase": ("ordered", "always", "phase", "matched", "plain", "control")}
# Pin the four published manifests, including the distinction between runs
# with identical builds and different timing samples.
PROBES = {
    "first-probes": "081caa870ce96d3dba5715cb907d28b4cb4f0ce292e8241381fec446d85af173",
    "first-repeat": "155f04ac3b46431c880bb101a114debf3208bf930d898dc925e233169fbda880",
    "single-probes": "b06a0c7faa237d734f317ee31ff25ab10e4e5183169b0ee4177c79770b73bb26",
    "single-repeat": "bfba0146881d62c637a4681f50bc2a7126c8f87dd938a3fef32625e5cb6bbf18",
}
COUNTERS = ("revalidate", "rereads", "position_hits", "slot_hits")
ROUNDS = {(case, "synthetic"): spec[-1] for case, spec in probe.CASES.items()}
ROUNDS.update({(case, m): probe.ROUNDS[case] for case, m in probe.CONDITIONS})


def read(directory, name, hashes, *, combined=False):
    path = directory / (name + ".csv")
    data = path.read_bytes()
    if sha256(data).hexdigest() != hashes[path.name]:
        raise ValueError(f"changed table: {path}")
    rows = {}
    reader = csv.DictReader(io.StringIO(data.decode()), strict=True)
    if not reader.fieldnames or len(set(reader.fieldnames)) != len(reader.fieldnames):
        raise ValueError(f"invalid header: {path}")
    for row in reader:
        key = (row["case"], row["mapping"], row["variant"])
        if combined:
            key = (row["layout"], *key)
        if name == "blocks":
            key += (int(row["block"]),)
        if key in rows or None in row or None in row.values():
            raise ValueError(f"invalid or duplicate {path} row: {key}")
        rows[key] = row
    return rows


def layout(directory, seed, variants):
    info = json.loads((directory / "provenance.json").read_bytes(), object_pairs_hook=probe.unique)
    checksum = info.pop("checksum")
    if (sha256(measure.encode(info)).hexdigest() != checksum
            or info["cpu"] != 6 or info["build"]["seed"] != seed):
        raise ValueError(f"wrong layout or changed provenance: {directory}")
    diag, summaries, blocks = (read(directory, name, info["tables"])
                               for name in ("diagnostics", "medians", "blocks"))
    keys = {(c, m, v) for c, m in ROUNDS for v in variants}
    block_keys = {(*k, i) for k in keys for i in range(2 * len(variants))}
    if summaries.keys() != keys or diag.keys() != keys or blocks.keys() != block_keys:
        raise ValueError(f"incomplete measurements: {directory}")
    return diag, summaries, blocks


def paired(key, summary, blocks, count):
    case, mapping, _ = key[-3:]
    combined = len(key) == 4
    speeds, times = [], []
    for index in range(count):
        row = blocks[*key, index]
        elapsed = int(row["elapsed_ns"])
        baseline = int(blocks[*key[:-1], "ordered", index]["elapsed_ns"])
        rounds = int(row["rounds"])
        if min(elapsed, baseline) <= 0 or rounds != ROUNDS[case, mapping]:
            raise ValueError(f"invalid duration or rounds: {key} block {index}")
        speed, ns = baseline / elapsed, elapsed / rounds
        if speed != float(row["speed"]) or (not combined and ns != float(row["ns"])):
            raise ValueError(f"inconsistent block: {key} block {index}")
        speeds.append(speed)
        times.append(ns)
    speed, ns, wins = median(speeds), median(times), sum(s > 1 for s in speeds)
    if (speed != float(summary["speed"]) or wins != int(summary["wins"])
            or (not combined and ns != float(summary["ns"]))):
        raise ValueError(f"inconsistent summary: {key}")
    return round(speed, 5), round(ns, 1), wins


def phase_diagnostics(initial):
    """Match the new policies to the independently checked initial probe counts."""
    expected = {}
    for case, mapping in ROUNDS:
        for variant in VARIANTS["phase"]:
            base = "always" if variant in ("always", "matched", "plain") else "ordered"
            row = initial[case, mapping, base].copy()
            row.update(variant=variant, reread=str(variant == "always"),
                       reuse_mode=variant if variant in ("phase", "matched", "plain") else "off")
            if variant == "plain" and case == "duplicate-64":
                # Only the second lap predicts positions. Plain skips reuse on misses.
                misses = int(row["n"]) - int(row["period"]) - 1
                extra = misses * int(row["slot_first"])
                for field, delta in (("rereads", -misses), ("revalidate_calls", misses),
                                     ("revalidate", extra), ("scanned_entries", extra)):
                    row[field] = str(int(row[field]) + delta)
            expected[case, mapping, variant] = row
    return expected


def probe_records(study, phase):
    directory = HERE / "data" / study
    info = json.loads((directory / "provenance.json").read_bytes(), object_pairs_hook=probe.unique)
    if info.pop("checksum") != PROBES[study] or sha256(measure.encode(info)).hexdigest() != PROBES[study]:
        raise ValueError(f"wrong published probe: {study}")
    diag, summaries, blocks = (read(directory, name, info["tables"], combined=True)
                               for name in ("diagnostics", "medians", "blocks"))
    candidate = study.split("-")[0]
    variants = ("ordered", "matched", candidate, "control")
    keys = {(layout, c, m, v) for layout in LAYOUTS for c, m in ROUNDS for v in variants}
    if (diag.keys() != keys or summaries.keys() != keys
            or blocks.keys() != {(*key, i) for key in keys for i in range(8)}):
        raise ValueError(f"incomplete measurements: {study}")
    for case, mapping in ROUNDS:
        for variant in variants:
            base = "matched" if variant == candidate else variant
            reference = phase[case, mapping, base]
            counts = {k: int(reference[k]) for k in COUNTERS}
            values = []
            for layout in LAYOUTS:
                key = layout, case, mapping, variant
                if diag[key] != dict(reference, layout=layout, variant=variant):
                    raise ValueError(f"inconsistent diagnostics: {study} {key}")
                values.append(paired(key, summaries[key], blocks, 8))
            speed, ns, wins = zip(*values, strict=True)
            yield dict(study=study, case=case, mapping=mapping, variant=variant,
                       speed=speed, ns=ns, wins=wins, **counts)


def payload():
    data = []
    reference = None
    for study, variants in VARIANTS.items():
        root = HERE / "data" if study == "initial" else HERE / "data/phase"
        count = 2 * len(variants)
        records = {}
        for name, seed in LAYOUTS.items():
            directory = root / name
            if study == "initial":
                measure.check(directory)
            diag, summaries, blocks = layout(directory, seed, variants)
            if reference is None:
                reference = diag
            if diag != reference:
                raise ValueError(f"inconsistent diagnostics: {directory}")
            if name == "normal":
                for c, m in dict.fromkeys((c, m) for c, m, _ in summaries):
                    for v in variants:
                        counts = {k: int(diag[c, m, v][k]) for k in COUNTERS}
                        records[c, m, v] = dict(study=study, case=c, mapping=m, variant=v,
                                                speed=[], ns=[], wins=[], **counts)
            for key, record in records.items():
                values = paired(key, summaries[key], blocks, count)
                for field, value in zip(("speed", "ns", "wins"), values, strict=True):
                    record[field].append(value)
        data.extend(records.values())
        if study == "initial":
            reference = phase_diagnostics(reference)
    for study in PROBES:
        data.extend(probe_records(study, reference))
    # All names come from fixed case and policy lists.
    return json.dumps(data, allow_nan=False, separators=(",", ":")).encode()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args(argv)
    page = PAGE.read_bytes()
    before, _, tail = page.partition(MARKER)
    old, end, after = tail.partition(b"</script>")
    if page.count(MARKER) != 1 or not end or b"<" in old:
        raise ValueError("missing, duplicate or invalid measurements script")
    new = payload()
    if old != new:
        if args.check:
            raise SystemExit("measurements differ from the published CSVs")
        PAGE.write_bytes(before + MARKER + new + end + after)


if __name__ == "__main__":
    main()
