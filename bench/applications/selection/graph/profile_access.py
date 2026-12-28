"""Count logical STAMP accesses and model successful unhinted SS-STM reads.

Each distinct address represents one cell. No prefetch, position predictions,
conflicts or capacity limits are simulated. The split is a hypothetical decision
at function/loop entry, with B=0. Saved entries assume every eligible reread
can reuse its original version. These counts are not measured 2a/2b differences.
"""

import argparse
from collections import defaultdict
import csv
import hashlib
import json
import re
from dataclasses import asdict, dataclass, fields
from pathlib import Path

if __package__:
    from . import capture
else:
    import capture

REVISION = capture.REVISION
SITES = {
    "bayes": {386, 481, 1189, 1202, 1267, 1288, 1296, 1317, 1326, 1348,
              1385, 1414, 1425, 1437, 1451},
    "yada": {207, 215, 228, 233, 246, 254},
}
MARKER = {"bayes": 1414, "yada": 228}
CASES = tuple(capture.CASES)
VIEWS = ("raw", "fused")
FUNCTION = re.compile(r"[A-Za-z_][A-Za-z_0-9]*")


def should_fuse(ops, i, split):
    kind, cell, function = ops[i]
    return (i > 0 and i != split and kind == "R" and function == "TMlist_iter_next"
            and ops[i - 1] == ["R", cell, "TMlist_iter_hasNext"])


@dataclass
class Split:
    transactions: int = 0
    with_pending: int = 0
    with_duplicate: int = 0
    sum_l: int = 0
    max_l: int = 0
    sum_d: int = 0
    max_d: int = 0
    suffix_rereads: int = 0
    suffix_entries: int = 0
    suffix_saved: int = 0
    initial_2a: int = 0
    initial_saved: int = 0
    early_2a: int = 0
    early_saved: int = 0

    def add(self, length, duplicate, pending, rereads, entries, saved):
        self.transactions += 1
        self.with_pending += pending
        self.with_duplicate += duplicate is not None
        self.sum_l += length
        self.max_l = max(self.max_l, length)
        self.sum_d += duplicate or 0
        self.max_d = max(self.max_d, duplicate or 0)
        self.suffix_rereads += rereads
        self.suffix_entries += entries
        self.suffix_saved += saved
        if duplicate is not None and not pending:
            self.initial_2a += 1
            self.initial_saved += saved
            if 0 < duplicate <= length and length - duplicate > duplicate:
                self.early_2a += 1
                self.early_saved += saved


@dataclass
class Opportunity:
    rereads: int = 0
    saved: int = 0
    prewrite_saved: int = 0
    separated_saved: int = 0
    at_least_8: int = 0
    at_least_16: int = 0
    at_least_32: int = 0
    at_least_64: int = 0
    at_least_128: int = 0

    def add(self, length, pending, separated):
        self.rereads += 1
        self.saved += length
        if not pending:
            self.prewrite_saved += length
        if separated:
            self.separated_saved += length
        if length >= 8:
            self.at_least_8 += length
        if length >= 16:
            self.at_least_16 += length
        if length >= 32:
            self.at_least_32 += length
        if length >= 64:
            self.at_least_64 += length
        if length >= 128:
            self.at_least_128 += length


@dataclass
class Access:
    transactions: int = 0
    read_only: int = 0
    reads: int = 0
    writes: int = 0
    first_reads: int = 0
    rereads: int = 0
    forwarded: int = 0
    tx_first: int = 0
    tx_reread: int = 0
    tx_forwarded: int = 0
    max_r: int = 0
    max_w: int = 0
    read_entries: int = 0
    saved_entries: int = 0
    commit_entries: int = 0

    def observe(self, ops, split, stats, *, fuse, opportunities=None):
        seen, pending = set(), set()
        writes = rereads = forwarded = entries = saved = 0
        duplicate = None
        previous_read = None
        for i, (kind, cell, function) in enumerate(ops):
            if i == split:
                prefix = (len(seen), duplicate, bool(pending))
                prior_rereads, prior_entries, prior_saved = rereads, entries, saved
            if kind == "W":
                previous_read = None
                pending.add(cell)
                writes += 1
                continue
            # Keep the original indices, so removed reads before the marker
            # do not move its logical boundary. Never fuse across the marker.
            if fuse and should_fuse(ops, i, split):
                continue
            separated = cell != previous_read
            previous_read = cell
            if cell in pending:
                forwarded += 1
                continue
            entries += len(seen)
            if cell in seen:
                if duplicate is None:
                    duplicate = len(seen)
                rereads += 1
                saved += len(seen)
                if opportunities is not None:
                    opportunities[function].add(len(seen), pending, separated)
            else:
                seen.add(cell)

        if split is not None:
            stats.add(*prefix, rereads - prior_rereads, entries - prior_entries,
                      saved - prior_saved)

        self.transactions += 1
        self.read_only += not writes
        self.reads += len(seen) + rereads + forwarded
        self.writes += writes
        self.first_reads += len(seen)
        self.rereads += rereads
        self.forwarded += forwarded
        self.tx_first += bool(seen)
        self.tx_reread += bool(rereads)
        self.tx_forwarded += bool(forwarded)
        self.max_r = max(self.max_r, len(seen))
        self.max_w = max(self.max_w, len(pending))
        self.read_entries += entries
        self.saved_entries += saved
        # The commit scan visits locked entries too, skipping their version load.
        if writes:
            self.commit_entries += len(seen)


def total(sites):
    return Access(**{
        field.name: (max if field.name.startswith("max_") else sum)(
            getattr(row, field.name) for row in sites.values()
        )
        for field in fields(Access)
    })


def unique(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate JSON key")
    return obj


def decode(line, app):
    tx = json.loads(line, object_pairs_hook=unique)
    if not isinstance(tx, dict) or tx.keys() != {"site", "ops", "split"}:
        raise ValueError("invalid transaction fields")
    site, ops, split = tx["site"], tx["ops"], tx["split"]
    if type(site) is not int or site not in SITES[app] or not isinstance(ops, list):
        raise ValueError("invalid site or operation list")
    if split is not None and (site != MARKER[app] or type(split) is not int
                              or not 0 <= split < len(ops)):
        raise ValueError("invalid split")
    next_cell = 0
    for i, op in enumerate(ops):
        if not isinstance(op, list) or len(op) != 3:
            raise ValueError(f"invalid operation at {i}")
        kind, cell, function = op
        if (kind not in ("R", "W") or type(cell) is not int or not 0 <= cell <= next_cell
                or not isinstance(function, str) or not FUNCTION.fullmatch(function)):
            raise ValueError(f"invalid operation at {i}")
        if cell == next_cell:
            next_cell += 1
    if split is not None and not any(ops[i][0] == "R" for i in range(split, len(ops))):
        raise ValueError("split without subsequent read")
    return site, ops, split


def profile(path, case, meta, *, opportunities=None):
    if not isinstance(meta, dict) or meta.get("complete") is not True:
        raise ValueError(f"{case}: incomplete capture")
    app = case.split("-")[0]
    digest = hashlib.sha256()
    sites = {view: {} for view in VIEWS}
    markers = {view: Split() for view in VIEWS}
    with path.open("rb") as stream:
        for number, line in enumerate(stream, 1):
            digest.update(line)
            try:
                site, ops, split = decode(line, app)
            except ValueError as exc:
                raise ValueError(f"{path}:{number}: {exc}") from exc
            for view in VIEWS:
                if site not in sites[view]:
                    sites[view][site] = Access()
                fused = view == "fused"
                sites[view][site].observe(ops, split, markers[view], fuse=fused,
                                          opportunities=opportunities if fused else None)
    if not sites["raw"]:
        raise ValueError(f"{case}: empty capture")
    totals = {view: total(rows) for view, rows in sites.items()}
    for key in ("transactions", "reads", "writes"):
        if type(meta.get(key)) is not int or meta[key] != getattr(totals["raw"], key):
            raise ValueError(f"{case}: {key} mismatch")
    if meta.get("sha256") != digest.hexdigest():
        raise ValueError(f"{case}: sha256 mismatch")

    access_rows, split_rows = [], []
    for view in VIEWS:
        label = {"case": case, "view": view}
        for site, row in [("all", totals[view]), *sorted(sites[view].items())]:
            access_rows.append({**label, "site": site, **asdict(row), "sha256": meta["sha256"]})
        split_rows.append({**label, "site": MARKER[app], **asdict(markers[view]),
                           "sha256": meta["sha256"]})
    return access_rows, split_rows


def load_manifest(source):
    manifest = json.loads((source / "manifest.json").read_bytes(), object_pairs_hook=unique)
    if (not isinstance(manifest, dict) or manifest.get("revision") != REVISION
            or not isinstance(manifest.get("cases"), dict)
            or manifest["cases"].keys() != set(CASES)
            or {p.stem for p in source.glob("*.jsonl")} != set(CASES)):
        raise ValueError("unexpected revision or case set")
    for case, args in capture.CASES.items():
        meta = manifest["cases"][case]
        if not isinstance(meta, dict) or meta.get("args") != args.split():
            raise ValueError(f"{case}: capture arguments mismatch")
    return manifest


def run(source, output):
    if output.exists():
        raise FileExistsError(output)
    manifest = load_manifest(source)
    access, splits, functions = [], [], []
    for case in CASES:
        by_function = defaultdict(Opportunity)
        rows, markers = profile(source / f"{case}.jsonl", case, manifest["cases"][case],
                                opportunities=by_function)
        access.extend(rows)
        splits.extend(markers)
        overall = Opportunity(**{
            f.name: sum(getattr(row, f.name) for row in by_function.values())
            for f in fields(Opportunity)
        })
        for name, row in [("all", overall), *sorted(by_function.items())]:
            functions.append({"case": case, "function": name, **asdict(row)})
    output.mkdir(parents=True)
    for name, rows in (("access", access), ("split", splits), ("opportunity", functions)):
        with (output / f"{name}.csv").open("x", encoding="utf-8", newline="") as stream:
            writer = csv.DictWriter(stream, rows[0].keys(), lineterminator="\n")
            writer.writeheader()
            writer.writerows(rows)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        run(args.source, args.output)
    except (OSError, ValueError) as error:
        parser.error(str(error))
