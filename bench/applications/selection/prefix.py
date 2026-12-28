"""Compare one feature across two frozen implementations of the same indirect scan."""
from functools import partial
import os
from pathlib import Path
import subprocess
from types import SimpleNamespace

from bench.applications.records import decode, file_hash, require, unseal
from bench.applications.reread import build as releases
from bench.stamp import runner

if __package__:
    from . import challenge
else:
    import challenge

PROBE = Path(__file__).resolve().with_suffix(".rs")
POLICIES = ("straight", "guarded", "bounded")
CASES = ([(name, 512, 512) for name in ("unique", "first", "late", "pairs")]
         + [("break", 512, stop) for stop in (0, 1, 4, 8, 16, 32, 64)])
COUNTS = ("slot_first", "slot_hits", "slot", "revalidate", "revalidate_calls",
          "loop_prepared", "loop_extensions", "predictions", "prefetched", "scanned_entries")


def batches(keys, policy, variant):
    if variant == "ordered" or (policy == "bounded" and variant == "static"):
        return {}
    if policy == "bounded":
        boundaries = [16, 18, 22, 30, 46, 78, 142, 270, 512]
    else:
        first = 1 if policy == "straight" else 4
        # With a strict first extension a duplicate leaves the log shorter
        # than the required offset at this and all later boundaries.
        if len(set(keys[:first])) < first:
            return {}
        boundaries = [first, 8, 16, 32, 64, 128, 256, 512]
    return dict(zip(boundaries[:-1], boundaries[1:], strict=True))


def counts(keys, reads, policy, variant):
    # Retained positions count distinct slots. Hint offsets count *all*
    # consumed reads, including a second occurrence of the same destination.
    extensions = batches(keys, policy, variant)
    positions, mask = {}, set()
    end = 0
    d = dict.fromkeys(COUNTS, 0)
    for i in range(reads):
        if i in extensions:
            end = extensions[i]
            d["loop_extensions"] += 1
            d["predictions"] += end-i
            d["loop_prepared"] += 2*(end-i)
            d["revalidate_calls"] += 1
            d["revalidate"] += len(positions)
        for slot in (i, 512+keys[i]):
            if slot % 64 in mask:
                d["slot"] += positions.get(slot, len(positions))
            if i < end:
                d["prefetched"] += 1
            else:
                d["revalidate_calls"] += 1
                d["revalidate"] += len(positions)
            mask.add(slot % 64)
            positions.setdefault(slot, len(positions)+1)
    d["slot_first"] = len(positions)
    d["slot_hits"] = 2*reads-len(positions)
    d["scanned_entries"] = d["slot"] + d["revalidate"]
    return d


def expected(case, policy, variant, diagnostic):
    require(case in CASES and policy in POLICIES and variant in challenge.base.VARIANTS,
            "unknown prefix probe")
    name, n, stop = case
    keys = list(range(n))
    if name == "first":
        keys[1] = 0
    elif name == "late":
        keys[385] = 384
    elif name == "pairs":
        keys = [i//2 for i in keys]
    requests = 1 if diagnostic else (64 if stop == n else 50_000//(stop+1))
    checksum = requests * sum(key+1 for key in keys[:stop])
    metrics = counts(keys, min(stop+1, n), policy, variant) if diagnostic else {}
    return {"case": name, "n": n, "stop": stop, "policy": policy, "ordered": True,
            "position": True, "static": variant != "ordered", "adaptive": variant == "adaptive",
            "loop_prefetch": variant != "ordered", "reread": False, "selective": False,
            "requests": requests, "checksum": checksum, **metrics}


def executable(root, variant):
    require(variant in challenge.base.VARIANTS, "unknown feature")
    return root/"prefix-bin"/variant


def single(policy):
    require(policy in POLICIES, "unknown prefix policy")
    module = challenge.fresh()
    module.PROBE = PROBE
    module.executable = executable
    release = module.release
    module.release = lambda root, variant: dict(**release(root, variant), policy=policy)
    return module


def build(root, variant, policy):
    """Build in the corresponding isolated source directory after its release."""
    module = single(policy)
    source = module.release(root, variant)["source"]
    require(releases.shared.freeze(root) == source, "changed release source")
    prefetch = Path("crates/stm-compiler/src/generate/prefetch.rs").read_text()
    backend = Path("crates/stm-backends/src/ss_stm.rs").read_text()
    detected = ("bounded" if "self.read_len <= start" in backend else
                "guarded" if "#guard" in prefetch else "straight")
    require("fn straight(" in prefetch and policy == detected, "wrong prefix policy")
    # Put the source policy into the actual binary and every timed row.
    env = dict(os.environ, SS_PREFIX_POLICY=policy)
    module.subprocess = SimpleNamespace(run=partial(subprocess.run, env=env))
    module.build(root, variant)
    module.binding(root, (variant,))


def recorded(root, variant):
    meta = executable(root, variant).with_suffix(".json")
    policy = unseal(decode(meta.read_bytes()))["policy"]
    single(policy).binding(root, (variant,))
    return policy


def driver(variant):
    # Reuse the existing alternating order, CPU pinning, environment evidence,
    # strict trace check and paired CSV replay. Each side has its own release.
    module = challenge.fresh()
    module.CASES = CASES
    module.COUNTS = COUNTS
    module.VARIANTS = POLICIES
    module.expected = lambda case, policy, diag: expected(case, policy, variant, diag)
    module.executable = lambda roots, policy: executable(roots[policy], variant)

    def binding(roots, sides):
        require(tuple(roots) == sides, "changed prefix comparison order")
        builds = {side: single(side).binding(roots[side], (variant,)) for side in sides}
        return dict(variant=variant, builds=builds, model=file_hash(__file__),
                    helper=file_hash(challenge.__file__))

    module.binding = binding
    return module


def diagnose(root, variant):
    policy = recorded(root, variant)
    result = subprocess.run([executable(root, variant), "diag"], check=True, stdout=subprocess.PIPE,
                            timeout=120, pass_fds=runner.PASS_FDS)
    rows = [decode(line) for line in result.stdout.splitlines()]
    driver(variant).check(rows, policy, True)
    return rows


def comparison(left_root, right_root, variant):
    left, right = recorded(left_root, variant), recorded(right_root, variant)
    require(left != right, "two different source policies required")
    return {left: left_root, right: right_root}


def collect(left_root, right_root, directory, variant="adaptive", pairs=6):
    roots = comparison(left_root, right_root, variant)
    return driver(variant).collect(roots, directory, *roots, pairs=pairs)


def verify(left_root, right_root, directory):
    variant = unseal(decode((directory/"complete.json").read_bytes()))["binding"]["variant"]
    return driver(variant).verify(comparison(left_root, right_root, variant), directory)
