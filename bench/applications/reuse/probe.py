"""Build and validate fixed-store SS-STM synthetic and graph probes."""

import argparse
from array import array
from functools import cache
import json
import os
from pathlib import Path
import subprocess
import sys

HERE = Path(__file__).resolve().parent
if __package__ and "." in __package__:
    from ..selection.graph import trials
else:
    sys.path.insert(0, str(HERE.parent))
    from selection.graph import trials

digest, unique = trials.digest, trials.unique
ROUNDS, CONDITIONS, COUNTERS = trials.ROUNDS, trials.CONDITIONS, trials.COUNTERS
FEATURES = dict(ordered="ss-ordered", always="ss-ordered,ss-reread",
                capacity="ss-reuse-capacity", prefix="ss-reuse-prefix")
PROGRAMS = ("probe", "replay")
REFERENCE = trials.HERE / "data/provenance.json"


def sources():
    return dict(probe=digest(HERE / "probe.rs"), script=digest(HERE / "probe.py"),
                reference=digest(REFERENCE), **trials.sources())


def adapt_replay():
    code = (trials.HERE / "replay.rs").read_text()
    edits = [
        ("SS_COMPACT, SS_ORDERED, SS_PICK,", "SS_ORDERED, SS_REUSE_MODE, SS_REUSE_MIN,"),
        ("const N: usize", "const SS_PICK: bool = false;\nconst SS_COMPACT: bool = false;\nconst N: usize"),
        ('"mode":"{mode}"', '"reuse_mode":"{SS_REUSE_MODE}","reuse_min":{SS_REUSE_MIN},"mode":"{mode}"'),
    ]
    for old, new in edits:
        if code.count(old) != 1:
            raise ValueError("unexpected replay source")
        code = code.replace(old, new)
    return code


def hashes(folder):
    return {f"{program}-{variant}": digest(folder / f"{program}-{variant}")
            for program in PROGRAMS for variant in FEATURES}


def build(source, output, seed=None):
    if seed is not None and not 1 <= seed < 2**31:
        raise ValueError("invalid layout seed")
    output = output.resolve()
    output.mkdir(parents=True)
    replay = output / "replay.rs"
    replay.write_text(adapt_replay())
    record = dict(sources=sources(), features=FEATURES, seed=seed,
                  backend=digest(source / "crates/stm-backends/src/ss_stm.rs"),
                  lib=digest(source / "crates/stm-backends/src/lib.rs"),
                  lock=digest(source / "Cargo.lock"),
                  rustc=subprocess.check_output(["rustc", "+stable", "-vV"], text=True),
                  cargo=subprocess.check_output(["cargo", "+stable", "-V"], text=True).strip())
    for variant, feature in FEATURES.items():
        target = output / f"target-{variant}"
        flags = ["stm/macros", "stm/explicit-layout", "stm-backends/version64"]
        flags.extend(f"stm-backends/{f}" for f in feature.split(","))
        subprocess.run(["cargo", "+stable", "build", "--release", "--locked", "-p", "stm",
                        "-p", "stm-backends", "--no-default-features", "--features", ",".join(flags)],
                       cwd=source, env={**os.environ, "CARGO_TARGET_DIR": str(target)}, check=True)
        deps = target / "release/deps"
        cmd = ["rustc", "+stable", "--edition=2024", "-O", "-D", "warnings", "-L", f"dependency={deps}"]
        for crate in ("stm", "stm_spi", "stm_backends"):
            [lib] = deps.glob(f"lib{crate}-*.rlib")
            cmd.extend(["--extern", f"{crate}={lib}"])
        if seed is not None:
            cmd.extend(["-C", f"link-arg=-Wl,--shuffle-sections=.text.*={seed}"])
        test = target / "test"
        subprocess.run([*cmd, replay, "--test", "-o", test], check=True)
        subprocess.run([test], check=True)
        for path in (replay, HERE / "probe.rs"):
            subprocess.run([*cmd, path, "-o", output / f"{path.stem}-{variant}"], check=True)
        synthetic(output, variant, True)
    if record["sources"] != sources() or replay.read_text() != adapt_replay():
        raise ValueError("changed probe source during build")
    record["binaries"] = hashes(output)
    (output / "build.json").write_text(json.dumps(record, indent=2) + "\n")


# (reads per pass, cycle length, read capacity, timed requests)
CASES = {
    **{f"{kind}-{n}": (n, n // divisor, n, count)
       for kind, divisor in (("unique", 1), ("cycle", 2))
       for n, count in ((8, 60000), (15, 30000), (16, 30000), (64, 3000))},
    "wide-unique-8": (8, 8, 64, 60000),
    "wide-cycle-8": (8, 4, 64, 60000),
    "tail-16": (16, 15, 16, 30000),
    "tail-17": (17, 16, 17, 30000),
    "tail-64": (64, 63, 64, 3000),
    "few-64": (64, 4, 64, 9000),
    "exact-64": (64, 16, 64, 6000),
    "pending-64": (64, 32, 64, 1500),
    "ascending-64": (64, 64, 128, 600),
    "duplicate-64": (64, 32, 128, 600),
}


@cache
def prefix_counts(path):
    """Count fallback hits with at least 16 observations in a pinned input."""
    words = array("I")
    words.frombytes(path.read_bytes())
    if sys.byteorder != "little":
        words.byteswap()
    if not words or words.itemsize != 4:
        raise ValueError("invalid trace words")
    index = 1
    reused = saved = 0
    for _ in range(words[0]):
        if index + 2 > len(words):
            raise ValueError("truncated transaction header")
        length = words[index]
        index += 2  # Ignore the split in normal mode.
        if index + length > len(words):
            raise ValueError("truncated transaction body")
        seen, written = set(), set()
        for word in words[index:index + length]:
            if word & (1 << 31):
                written.add(word ^ (1 << 31))
            elif word not in written:
                if word in seen and len(seen) >= 16:
                    reused += 1
                    saved += len(seen)
                seen.add(word)
        index += length
    if index != len(words):
        raise ValueError("trailing trace words")
    return reused, saved


def preflight(build_dir, inputs_dir):
    manifest = build_dir / "build.json"
    build_info = json.loads(manifest.read_bytes(), object_pairs_hook=unique)
    if (build_info["sources"] != sources() or build_info["features"] != FEATURES
            or build_info["binaries"] != hashes(build_dir)
            or (build_dir / "replay.rs").read_text() != adapt_replay()):
        raise ValueError("changed build")
    published = json.loads(REFERENCE.read_bytes(), object_pairs_hook=unique)
    if digest(inputs_dir / "inputs.json") != published["inputs_sha256"]:
        raise ValueError("changed graph inputs")
    prefix = {}
    for name, expected in published["inputs"].items():
        path = inputs_dir / f"{name}.bin"
        if digest(path) != expected["sha256"]:
            raise ValueError(f"changed graph trace {name}")
        reused, saved = prefix_counts(path.resolve())
        prefix[name] = dict(rereads=reused, saved=saved)
    return dict(build=build_info, build_sha256=digest(manifest), prefix=prefix,
                inputs=published["inputs"], inputs_sha256=published["inputs_sha256"])


def check(row, ref, variant, diag):
    if variant not in FEATURES:
        raise ValueError("invalid variant")
    ref.update(ordered=True, reread=variant == "always", reuse_min=16,
               reuse_mode=variant if variant in ("capacity", "prefix") else "off")
    metrics = COUNTERS if diag else {"elapsed_ns"}
    if (not isinstance(row, dict) or row.keys() != ref.keys() | metrics
            or any(type(row[k]) is not type(v) or row[k] != v for k, v in ref.items())
            or any(type(row[k]) is not int or row[k] < 0 for k in metrics)
            or (not diag and not row["elapsed_ns"])):
        raise ValueError(f"{variant}: invalid output {row}")


def check_synthetic(row, case, variant, diag):
    n, p, cap, count = CASES[case]
    requests = 1 if diag else count
    update = case in ("ascending-64", "duplicate-64")
    pending = case == "pending-64"
    if update:
        visits = n // p
        # Each request advances every data cell by the same number of visits.
        checksum = requests * (n * (p + 1) + n * (visits - 1) // 2 + n * visits * (requests - 1))
    else:
        checksum = requests * (n % p + 1)
    check(row, dict(case=case, n=n, period=p, read_cap=cap, requests=requests,
                    checksum=checksum), variant, diag)
    if not diag:
        return
    # In both updates all unpredicted revisits see at least 64 observations.
    reuse = (variant == "always" or (variant == "capacity" and cap >= 16)
             or (variant == "prefix" and p >= 16))
    first = n + p if update else p
    hits = 2 * n if update else n - p
    positions = min(2 * p + 1, 2 * n) if update else 0
    reused = hits if reuse else positions
    revalidate = first * (first - 1) // 2
    if not reuse:
        if update:
            # A duplicate follows a fresh key on lap one. On lap two only
            # the first key after the unique pairs is still in position.
            revalidate += sum(p + i + 1 for i in range(p, n))
            revalidate += max(0, n - p - 1) * first
        else:
            revalidate += (n - p) * p
    if update:
        # Keys and data collide modulo 64. Fresh data scan the whole prefix.
        # A duplicate reads the key's original partner. After lap two's
        # first misprediction, only keys still need a shared lookup.
        slot = p * p + sum(2 * (i % p + 1) for i in range(p, n)) + positions
        slot += sum(p + i + 1 + int(2 * i < first) for i in range(p + 1, n))
        pending_entries = (n - p) * (n - p + 1)
        link = p
    else:
        slot = sum(i % p + 1 for i in range(p, n))
        pending_entries = n * n if pending else 0
        link = p * (p + 1) // 2 if pending else 0
    expected = dict(slot_first=first, slot_hits=hits, position_hits=positions, rereads=reused,
                    slot=slot, pending=pending_entries, link=link,
                    revalidate=revalidate, revalidate_calls=first + hits - reused,
                    cas_attempts=p if update else n if pending else 0,
                    finalize=first if update or pending else 0,
                    loop_prepared=0, loop_extensions=0, prefetched=0)
    scanned = sum(row[k] for k in ("slot", "pending", "link", "revalidate", "finalize"))
    if any(row[k] != v for k, v in expected.items()) or scanned != row["scanned_entries"]:
        raise ValueError(f"{case} {variant}: inconsistent diagnostics {row}")


def synthetic(build_dir, variant, diag):
    if variant not in FEATURES:
        raise ValueError("invalid synthetic variant")
    raw = subprocess.check_output([build_dir / f"probe-{variant}", "diag" if diag else "time"])
    rows = [json.loads(line, object_pairs_hook=unique) for line in raw.splitlines()]
    for case, row in zip(CASES, rows, strict=True):
        check_synthetic(row, case, variant, diag)
    return rows


def check_graph(row, case, mapping, variant, diag, prefix=None):
    name = f"{case}.{mapping}"
    expected = json.loads(REFERENCE.read_bytes(), object_pairs_hook=unique)["inputs"][name]
    rounds = 1 if diag else ROUNDS[case]
    check(row, dict(pick=False, compact=False, mode="normal", rounds=rounds,
                    transactions=expected["transactions"], checksum=expected["checksum"]),
          variant, diag)
    if diag:
        rules = {"ordered": "baseline", "always": "reuse", "capacity": "reuse", "prefix": "prefix"}
        trials.check_diag(row, expected, rules[variant])
        if row["position_hits"]:
            raise ValueError("normal replay used a position prediction")
        if variant == "prefix":
            actual = dict(rereads=row["rereads"], saved=expected["revalidate"] - row["revalidate"])
            if actual != prefix:
                raise ValueError(f"{name}: wrong prefix reuse")


def graph(build_dir, inputs_dir, variant, case, mapping, diag):
    if variant not in FEATURES or (case, mapping) not in CONDITIONS:
        raise ValueError("invalid replay condition")
    path = inputs_dir / f"{case}.{mapping}.bin"
    prefix = None
    if diag and variant == "prefix":
        reused, saved = prefix_counts(path.resolve())
        prefix = dict(rereads=reused, saved=saved)
    rounds = 1 if diag else ROUNDS[case]
    raw = subprocess.check_output([build_dir / f"replay-{variant}", path,
                                   "normal", "diag" if diag else "time", str(rounds)])
    row = json.loads(raw, object_pairs_hook=unique)
    check_graph(row, case, mapping, variant, diag, prefix)
    return row


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["build"])
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--seed", type=int)
    args = parser.parse_args()
    build(args.source, args.output, args.seed)
