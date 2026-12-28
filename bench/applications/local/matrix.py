"""Predeclared pairings. All methods in a block solve the very same instance."""
from itertools import product

from ..matrix import CPUS, LIMITS, PLACEMENTS, SEEDS
from ..records import require

CASES = ("radio", "routing")
STAGES = ("smoke", "verify", "pilot", "full", "diagnostic", "counts")
STM = ("ss-auto", "ss-cell", "ss-identity", "tl2")
AXES = ("case", "size", "shape", "width", "choices", "rounds")
HASHES = ("input_hash", "jobs_hash", "trace_hash", "state_hash")
INVARIANTS = (*HASHES, "initial_cost", "final_cost", "costs", "gain", "changes",
              "rejected", "requests", "committed", "batches")
TRIALS = {**SEEDS, "counts": [4013]}
ROUNDS = {"radio": 4, "routing": 16}
SCHEMA = 1
# Existing manifests predate explicit SS build metadata.
SS_VARIANTS = {
    "baseline": (False, "none"), "reread": (True, "none"),
    "index": (False, "hints"), "combined": (True, "hints"),
    **{prefix+"-"+mode: (prefix == "combined", mode)
       for prefix in ("index", "combined") for mode in ("slot", "group", "both")},
}


def instances(case, stage):
    if case == "radio":
        values = product((4, 16, 32), (8, 32, 64, 128))
        for count, degree in values:
            yield dict(case=case, size=8192, width=degree, choices=count, shape="ring")
            if stage == "smoke":
                break
    else:
        for shape, visits in product(("tight", "loose"), (8, 16, 32, 64, 128)):
            yield dict(case=case, size=512, width=visits, choices=1, shape=shape)
            if stage == "smoke":
                break


def variants(case, stage):
    methods = ["direct"] + (["scan"] if case == "radio" else []) + list(STM)
    if stage == "counts":
        return [("seq", 1), *product(STM, (1,))]
    workers = {"smoke": (1, 7), "verify": (7,), "diagnostic": (1, 7)}.get(stage, PLACEMENTS)
    return [("seq", 1), *product(methods, workers)]


def jobs(case, stage):
    require(case in CASES and stage in STAGES, "unknown case or stage")
    rounds = {"smoke": 1, "verify": 2, "counts": 2, "diagnostic": 2}.get(stage, ROUNDS[case])
    options = variants(case, stage)
    series = []
    for rep, seed in enumerate(TRIALS[stage]):
        for index, instance in enumerate(instances(case, stage)):
            start = (index + rep // 2) % len(options)
            order = options[start:] + options[:start]
            if rep % 2:
                order.reverse()
            for method, n in order:
                spec = dict(**instance, rounds=rounds, seed=seed, initial_seed=100_000 + seed,
                            method=method, cpus=CPUS[:n], workers=n,
                            verify=stage in ("smoke", "verify", "counts"), diagnostic=stage == "diagnostic")
                series.append(dict(index=index, rep=rep, spec=spec))
    return series


def block(job):
    return job["index"], job["rep"]


def make_plan(case, stage, metadata):
    rows = jobs(case, stage)
    if "ss_variant" in metadata:
        require(metadata["ss_variant"] in SS_VARIANTS, "unknown SS build")
    return dict(schema=2 if "ss_variant" in metadata else SCHEMA, case=case, stage=stage, metadata=metadata, limits=LIMITS,
                count=len(rows), jobs=rows)
