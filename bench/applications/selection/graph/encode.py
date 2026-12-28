"""Encode fused STAMP traces and independent one-pass replay expectations."""

import argparse
import hashlib
import json
from pathlib import Path
import struct

if __package__:
    from . import profile_access as profile
else:
    import profile_access as profile


SLOTS = 1024
WRITES = 256
WRITE = 1 << 31
MAX = (1 << 32) - 1
LAYOUTS = {
    "dense": range(SLOTS),
    "permuted": tuple((i * 433 + 197) % SLOTS for i in range(SLOTS)),
}


def fuse(ops, split):
    if split is not None and ops[split][0] != "R":
        raise ValueError("split must point to a read")
    words = []
    marker = MAX
    for i, (kind, cell, _) in enumerate(ops):
        if cell >= SLOTS:
            raise ValueError("store capacity exceeded")
        if i == split:
            marker = len(words)
        if not profile.should_fuse(ops, i, split):
            words.append(cell | (WRITE if kind == "W" else 0))
    return words, marker


def encode(path, case, meta):
    rows, markers = profile.profile(path, case, meta)
    summary = next(r for r in markers if r["view"] == "fused")
    row = next(r for r in rows if r["view"] == "fused" and r["site"] == "all")
    operations = row["reads"] + row["writes"]
    if (row["transactions"] > MAX or operations > MAX - SLOTS
            or row["max_r"] > SLOTS or row["max_w"] > WRITES):
        raise ValueError(f"{case}: replay capacity exceeded")

    data = {key: bytearray(struct.pack("<I", row["transactions"])) for key in LAYOUTS}
    digest = hashlib.sha256()
    last_write = [0] * SLOTS
    before_write = [0] * SLOTS
    checksum = index = cas = 0
    with path.open("rb") as stream:
        for line in stream:
            digest.update(line)
            _, ops, split = profile.decode(line, case.split("-")[0])
            words, marker = fuse(ops, split)
            cas += len({word for word in words if word & WRITE})
            for word in words:
                if word & WRITE:
                    last_write[word ^ WRITE] = SLOTS + 1 + index
                elif last_write[word]:
                    checksum += last_write[word]
                else:
                    before_write[word] += 1
                index += 1
            for key, layout in LAYOUTS.items():
                mapped = [(word & WRITE) | layout[word & (WRITE - 1)] for word in words]
                data[key].extend(struct.pack(f"<{len(words) + 2}I", len(words), marker, *mapped))
    if digest.hexdigest() != row["sha256"] or index != operations:
        raise ValueError(f"{case}: changed capture or inconsistent fusion")

    result = {}
    for key, layout in LAYOUTS.items():
        # A read preceding the first write sees the previous lap's last
        # write, or its mapped slot + 1 if this slot is never written.
        initial = sum(n * (last_write[i] or layout[i] + 1) for i, n in enumerate(before_write))
        result[f"{case}.{key}"] = (data[key], dict(
            sha256=hashlib.sha256(data[key]).hexdigest(),
            source_sha256=row["sha256"], transactions=row["transactions"],
            slot_first=row["first_reads"], slot_hits=row["rereads"],
            revalidate=row["read_entries"], saved=row["saved_entries"],
            finalize=row["commit_entries"], cas_attempts=cas, checksum=checksum + initial,
            suffix_rereads=summary["suffix_rereads"], suffix_saved=summary["suffix_saved"],
            initial_2a=summary["initial_2a"], initial_saved=summary["initial_saved"],
        ))
    return result


def run(source, output):
    if output.exists():
        raise FileExistsError(output)
    cases = profile.load_manifest(source)["cases"]
    binaries = {}
    for case in profile.CASES:
        binaries.update(encode(source / f"{case}.jsonl", case, cases[case]))
    output.mkdir(parents=True)
    inputs = {}
    for name, (data, meta) in binaries.items():
        (output / f"{name}.bin").write_bytes(data)
        inputs[name] = meta
    (output / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        run(args.source, args.output)
    except (OSError, ValueError) as error:
        parser.error(str(error))
