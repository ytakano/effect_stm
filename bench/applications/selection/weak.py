"""One release per feature combination. Collect inside the application measurement lock."""
from pathlib import Path
import subprocess

from bench.applications.optimization import build as shared
from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.runner import save
from bench.stamp import runner

if __package__:
    from . import challenge
else:
    import challenge

PROBE = Path(__file__).resolve().with_suffix(".rs")
VARIANTS = ("ordered", "adaptive", "range", "adaptive-range")
COMPARISONS = (("ordered", "adaptive"), ("ordered", "range"),
               ("adaptive", "adaptive-range"), ("ordered", "adaptive-range"))
CASES = ([(name, m, m) for m in (8, 14, 15, 64, 216) for name in ("insert", "delete")] +
         [(name, 64, 64) for name in ("ascending", "descending", "shuffled", "duplicate",
                                     "reverse", "reverse-duplicate")])
COUNTS = (*challenge.base.COUNTS, "reads", "writes", "checksum")
UPDATES = challenge.driver("guarded")


def shift(name, m, requests, lower):
    # Orient either shift so that the new element arrives at the front.
    cells = list(range(1, 66+m))
    tail = cells[64:]
    if name == "insert":
        tail[-1] = 0
    else:
        tail.reverse()
    # Each original element contributes until it leaves the m-element source
    # slice. Each later insertion contributes once at each position it reaches.
    checksum = sum(v*min(requests, m-i) for i, v in enumerate(tail))
    for age in range(1, min(requests, m+1)):
        count = requests-age
        checksum += 999*count + count*(count-1)//2
    final = [999+requests-1-i for i in range(min(requests, m+1))]
    final += tail[:m+1-len(final)]
    cells[64:] = final if name == "insert" else final[::-1]
    d = dict.fromkeys(challenge.base.COUNTS, 0)
    # The first destination is fresh. Later writes find the preceding source
    # at positions 1..m. Beyond 64 reads every new slot collides in the mask.
    scan = m+1 < 16 or (name == "insert" and not lower)
    d.update(slot_first=m, slot=sum(range(64, m)), pending=m*m if scan else 0,
             link=m*(m+1)//2, revalidate=m*(m-1)//2, revalidate_calls=m,
             finalize=m, cas_attempts=m+1)
    d["scanned_entries"] = sum(d[k] for k in ("pending", "link", "slot", "revalidate", "finalize"))
    return cells, checksum, d


def pending(name, lower):
    # Keys themselves live above all written destinations. Reading a data cell
    # and then writing it makes two identical searches before a new insertion.
    keys = challenge.base.keys(challenge.REVERSE.get(name, name))
    writes = {}
    total = 0
    for key in keys[::-1] if name in challenge.REVERSE else keys:
        if writes and key <= max(writes) and (not lower or key >= min(writes)):
            total += 2*writes.get(key, len(writes))
        writes.setdefault(key, len(writes)+1)
    return total


def expected(case, variant, diagnostic):
    require(case in CASES and variant in VARIANTS, "unknown weakness probe")
    name, n, stop = case
    lower, adaptive = variant.endswith("range"), variant.startswith("adaptive")
    if name in ("insert", "delete"):
        reads, writes = n, n+1
        requests = 1 if diagnostic else 12_000_000//(n*n)
        cells, checksum, counts = shift(name, n, requests, lower)
    else:
        # The current adaptive implementation uses the guarded static cursor
        # for updates. The workload needs only the first two 64-cell arrays.
        row = UPDATES.expected(case, "static" if adaptive else "ordered", diagnostic)
        reads, writes = 128, 64
        requests, cells, checksum = row["requests"], row["cells"][:128], row["checksum"]
        counts = {}
        if diagnostic:
            counts = {k: row[k] for k in challenge.base.COUNTS}
            cost = pending(name, lower)
            counts["scanned_entries"] += cost-counts["pending"]
            counts["pending"] = cost
    return {"case": name, "n": n, "stop": stop, "reads": reads, "writes": writes, "ordered": True,
            "position": True, "static": adaptive, "adaptive": adaptive, "loop_prefetch": adaptive,
            "range": lower, "index": "none", "reread": False, "selective": False, "requests": requests,
            "checksum": checksum, "cells": cells, **(counts if diagnostic else {})}


def executable(root, variant):
    require(variant in VARIANTS, "unknown weakness variant")
    return root/"weak-bin"/variant


def release(root, variant):
    source = root/"source.json"
    require(unseal(decode(source.read_bytes()))["archive"] == file_hash(root/"source.tar.gz"),
            "changed weak source archive")
    return dict(source=file_hash(source), variant=variant, probe=file_hash(PROBE))


def binding(root, sides):
    builds = {}
    for variant in sides:
        exe = executable(root, variant)
        meta = exe.with_suffix(".json")
        saved = unseal(decode(meta.read_bytes()))
        current = dict(**release(root, variant), executable=file_hash(exe))
        require(all(saved[k] == v for k, v in current.items()), "changed weak probe or source")
        builds[variant] = file_hash(meta)
    return dict(builds=builds, model=file_hash(__file__), helper=file_hash(challenge.__file__),
                driver=file_hash(challenge.base.__file__))


def driver():
    module = challenge.fresh()
    module.CASES, module.COUNTS, module.VARIANTS = CASES, COUNTS, VARIANTS
    module.expected, module.executable, module.binding = expected, executable, binding
    return module


def libraries(root, variant):
    deps = Path("target")/root.name/variant/"release/deps"
    backend = {"ss-stm", "ss-position", "ss-ordered", "version64", "version-groups"}
    if variant.startswith("adaptive"):
        backend.update(("ss-static", "ss-adaptive", "ss-loop-prefetch"))
    if variant.endswith("range"):
        backend.add("ss-range")
    args, hashes = ["-L", f"dependency={deps}"], {}
    for name, required in (("stm", {"explicit-layout", "macros", "version-groups"}),
                           ("stm_backends", backend)):
        [lib] = deps.glob(f"lib{name}-*.rlib")
        ident = lib.stem[3:].replace("_", "-")
        fingerprint = deps.parent/".fingerprint"/ident/f"lib-{name}.json"
        enabled = decode(decode(fingerprint.read_bytes())["features"])
        require(set(enabled)-{"default"} == required, f"wrong {name} features for {variant}")
        hashes.update({str(p): file_hash(p) for p in (lib, fingerprint)})
        args.extend(["--extern", f"{name}={lib}"])
    return args, hashes


def diagnose(root, variant):
    result = subprocess.run([executable(root, variant), "diag"], stdout=subprocess.PIPE, check=True,
                            timeout=120, pass_fds=runner.PASS_FDS)
    rows = [decode(line) for line in result.stdout.splitlines()]
    driver().check(rows, variant, True)
    return rows


def build(root, variant):
    exe = executable(root, variant)
    exe.parent.mkdir(parents=True, exist_ok=True)
    meta = exe.with_suffix(".json")
    identity = release(root, variant)
    require(shared.freeze(root) == identity["source"], "release source mismatch")
    args, hashes = libraries(root, variant)
    cmd = ["rustc", "+stable", "--edition", "2024", "-D", "warnings", "-C", "panic=abort",
           "-O", *args, str(PROBE), "-o", str(exe)]
    if meta.exists():
        binding(root, (variant,))
        saved = unseal(decode(meta.read_bytes()))
        require(saved["command"] == cmd and saved["libraries"] == hashes, "changed weak libraries")
        return diagnose(root, variant)
    require(not exe.exists(), "unregistered weak executable")
    subprocess.run(cmd, check=True, timeout=180)
    digest = file_hash(exe)
    rows = diagnose(root, variant)
    require(release(root, variant) == identity and file_hash(exe) == digest
            and libraries(root, variant) == (args, hashes), "changed weak build inputs")
    save(meta, seal(dict(**identity, executable=digest, libraries=hashes, command=cmd)))
    return rows


def collect(root, directory, left, right, pairs=6):
    require((left, right) in COMPARISONS, "unknown weak comparison")
    return driver().collect(root, directory, left, right, pairs)


def verify(root, directory):
    meta = unseal(decode((directory/"complete.json").read_bytes()))
    require((meta["left"], meta["right"]) in COMPARISONS, "unknown weak comparison")
    return driver().verify(root, directory)
