"""Count same-cell commits and forwarded-read comparisons in fused graph replays.

Run with python3 -B -m bench.applications.first_read.opportunities FORMATS EXTRA_FORMATS.
The CSV describes one successful serial lap, without timing or retries. Only the
four original inputs have a second (dense) mapping in the published experiment.
The replay's fixed write capacity (256 >= 16) enables tail-first reads even for
short logs. Misses and writes have unchanged comparison counts and are excluded.
"""

import argparse
import csv
from hashlib import sha256
from pathlib import Path
import struct
import sys

from ..records import decode, encode, require
from ..selection.graph import capture, sensitivity
from ..selection.graph.encode import MAX, SLOTS, WRITE, WRITES


HERE = Path(__file__).resolve().parent
GRAPH = HERE.parent / "selection/graph/data"
EXTRA = HERE.parent / "reuse/data/extra"
MAX_BYTES = 64 * 1024 * 1024
MAX_MANIFEST = 1024 * 1024
CHECKS = ("transactions", "slot_first", "slot_hits", "cas_attempts", "finalize",
          "revalidate", "saved", "checksum")


def scan(data):
    """Parse replay.rs words without expanding the trace into Python objects."""
    require(4 <= len(data) <= MAX_BYTES and len(data) % 4 == 0, "invalid trace size")
    words = (word for word, in struct.iter_unpack("<I", data))
    transactions = next(words)
    require(1 <= transactions <= min(1_000_000, (len(data) - 4) // 8), "invalid transaction count")
    last = [0] * SLOTS
    early = [0] * SLOTS
    operations = reads = forwarded = slot_first = slot_hits = 0
    forwarded_single = forwarded_tail = forwarded_other = 0
    both_hit_comparisons = tail_hit_comparisons = 0
    cas_attempts = finalize = revalidate = saved = checksum = 0
    read_only = one_write = update = update_operations = 0
    try:
        for _ in range(transactions):
            length, split = next(words), next(words)
            observed, pending = set(), {}
            last_read = -1
            for i in range(length):
                word = next(words)
                slot = word & (WRITE - 1)
                if slot >= SLOTS:
                    raise ValueError("slot outside fixed store")
                operations += 1
                if word & WRITE:
                    # Overwriting a cell preserves its one-based insertion position.
                    pending.setdefault(slot, len(pending) + 1)
                    if len(pending) > WRITES:
                        raise ValueError("write capacity exceeded")
                    last[slot] = SLOTS + operations
                    continue
                last_read = i
                reads += 1
                if last[slot]:
                    checksum += last[slot]
                else:
                    early[slot] += 1
                # A forwarded value adds no new dependency, even after a blind write.
                position = pending.get(slot)
                if position is not None:
                    forwarded += 1
                    both_hit_comparisons += position
                    if len(pending) == 1:
                        forwarded_single += 1
                        tail_hit_comparisons += 1
                    elif position == len(pending):
                        forwarded_tail += 1
                        tail_hit_comparisons += 1
                    else:
                        forwarded_other += 1
                        tail_hit_comparisons += position + 1
                    continue
                revalidate += len(observed)
                if slot in observed:
                    slot_hits += 1
                    saved += len(observed)
                else:
                    observed.add(slot)
            require(split == MAX or split <= last_read, "split without subsequent read")
            slot_first += len(observed)
            cas_attempts += len(pending)
            if not pending:
                read_only += 1
                continue
            # Historical baseline counts even the entries locked by this transaction.
            finalize += len(observed)
            if len(pending) == 1:
                one_write += 1
                if observed == pending.keys():
                    update += 1
                    update_operations += length
    except StopIteration as error:
        raise ValueError("truncated transaction") from error
    require(next(words, None) is None, "trailing trace data")
    # The previous lap's last write initializes each written cell.
    checksum += sum(n * (last[i] or i + 1) for i, n in enumerate(early))
    return dict(transactions=transactions, commit_read_only=read_only, commit_one_write=one_write,
                commit_update=update, operations=operations, update_operations=update_operations,
                reads=reads, forwarded=forwarded, slot_first=slot_first, slot_hits=slot_hits,
                cas_attempts=cas_attempts, finalize=finalize, revalidate=revalidate, saved=saved,
                checksum=checksum, forwarded_single=forwarded_single, forwarded_tail=forwarded_tail,
                forwarded_other=forwarded_other, both_hit_comparisons=both_hit_comparisons,
                tail_hit_comparisons=tail_hit_comparisons)


def checked(path, reference):
    with path.open("rb") as stream:
        data = stream.read(MAX_BYTES + 1)
    require(sha256(data).hexdigest() == reference["sha256"], f"{path}: wrong input hash")
    counts = scan(data)
    for key in CHECKS:
        require(counts[key] == reference[key], f"{path}: inconsistent {key}")
    # Checksums can differ by mapping because untouched slots start at slot + 1.
    del counts["checksum"]
    return counts


def rows(folder, published, cases, *, dense):
    expected = decode((published / "provenance.json").read_bytes())["inputs"]
    with (folder / "inputs.json").open("rb") as stream:
        raw = stream.read(MAX_MANIFEST + 1)
    require(len(raw) <= MAX_MANIFEST, f"{folder}: oversized manifest")
    names = ({f"{case}.{layout}" for case in cases for layout in ("dense", "permuted")}
             if dense else set(cases))
    require(expected.keys() == names and encode(decode(raw)) == encode(expected), f"{folder}: changed input manifest")
    if dense:
        with (published / "access.csv").open() as stream:
            access = {r["case"]: r for r in csv.DictReader(stream) if r["view"] == "fused" and r["site"] == "all"}
    for case in cases:
        ref = expected[f"{case}.permuted" if dense else case]
        counts = checked(folder / f"{case}.permuted.bin", ref)
        dense_hash = ""
        if dense:
            other = expected[f"{case}.dense"]
            dense_hash = other["sha256"]
            require(checked(folder / f"{case}.dense.bin", other) == counts,
                    f"{case}: inconsistent mapping counts")
            r = access[case]
            require(other["source_sha256"] == ref["source_sha256"] == r["sha256"]
                    and counts["commit_read_only"] == int(r["read_only"])
                    and counts["reads"] == int(r["reads"]) and counts["forwarded"] == int(r["forwarded"])
                    and counts["operations"] == int(r["reads"]) + int(r["writes"]),
                    f"{case}: inconsistent fused access profile")
        del counts["revalidate"], counts["saved"]
        yield dict(case=case, **counts, permuted_sha256=ref["sha256"], dense_sha256=dense_hash)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("formats", type=Path)
    cli.add_argument("extra_formats", type=Path)
    args = cli.parse_args()
    try:
        results = [*rows(args.formats, GRAPH, capture.CASES, dense=True),
                   *rows(args.extra_formats, EXTRA, sensitivity.CASES, dense=False)]
    except (OSError, ValueError, KeyError) as error:
        cli.error(str(error))
    writer = csv.DictWriter(sys.stdout, fieldnames=results[0], lineterminator="\n")
    writer.writeheader()
    writer.writerows(results)


if __name__ == "__main__":
    main()
