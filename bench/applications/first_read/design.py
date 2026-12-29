"""Small, fixed experiments. Each process uses exactly one arm."""
from itertools import product

from ..records import require


ARMS = {
    "single": ("ordered", "fast", "matched", "single"),
    "leading": ("ordered", "matched", "single", "leading", "split", "wide"),
    "compact": ("ordered", "matched", "solo", "compact", "split", "joint"),
    "combine": ("ordered", "matched", "wide", "joint", "both", "tail"),
    "early": ("ordered", "matched", "wide", "both", "early", "early-one"),
    "bound": ("ordered", "wide", "both", "early-one", "bound", "bound-one"),
    "isolated": ("ordered", "matched", "ordered-ro", "matched-ro"),
}
LAYOUTS = ("normal", "layout17", "layout43")
# (application, input, engine, workers). No fallbacks stand in for real groups.
APPS = (
    ("labyrinth", 1, "ss", 7), ("kmeans", 0, "ss", 1), ("intruder", 1, "ss", 5),
    ("kmeans", 0, "ss", 3), ("kmeans", 1, "ss", 7), ("labyrinth", 0, "ss", 3),
    ("vacation", 0, "ss", 7), ("vacation", 1, "ss", 7),
    ("labyrinth", 0, "ss-grouped", 3), ("labyrinth", 1, "ss-grouped", 7),
    ("kmeans", 0, "ss-grouped", 1),
)
SHORT = (
    ("read1", 1), ("hot-inc", 1), ("private-inc", 1), ("read8", 1),
    ("private-inc", 7), ("read8", 7),
)


def arms_order(study, block, offset):
    # Williams design. Rotate the labels across successive replicates.
    if len(ARMS[study]) == 6:
        a, b, c, d, e, f = ARMS[study]
        labels = ((a, b, c, d, e, f), (a, c, e, b, f, d))[(block // 6) % 2]
        return [labels[(i + block + offset) % 6] for i in (0, 1, 5, 2, 4, 3)]
    a, b, c, d = ARMS[study]
    labels = ((a, b, c, d), (a, c, d, b), (a, d, b, c))[(block // 4) % 3]
    return [labels[(i + block + offset) % 4] for i in (0, 1, 3, 2)]


def conditions(stage):
    short = [dict(suite="short", work=w, workers=n, engine=e)
             for e in ("ss", "ss-grouped") for w, n in SHORT
             if not (e == "ss-grouped" and w == "read1")]
    apps = [dict(suite="stamp", app=app, variant=v, workers=n, engine=e)
            for app, v, e, n in APPS]
    if stage == "pmu":
        return [s for s in short if s["workers"] == 1]
    if stage == "synth":
        return short
    if stage == "contend":
        return [dict(suite="short", work="hot-inc", workers=7, engine=e) for e in ("ss", "ss-grouped")]
    if stage == "screen":
        return apps
    if stage == "pilot":
        return short[:4] + [short[6]] + apps[:3]
    raise ValueError("unknown stage")


def schedule(study, stage, blocks):
    require(study in ARMS and blocks in (len(ARMS[study]), 12, 24), "unknown experiment")
    cases = conditions(stage)
    modes = ("none",) if stage == "pmu" else ("none", "all")
    for b in range(blocks):
        for index, mode in product(range(len(cases)), modes):
            i = (index + b) % len(cases)
            case = dict(cases[i], mode=mode)
            if case["suite"] == "stamp":
                case.update(seed=b + 1, series="probe")
            yield dict(block=b+1, spec=case, order=arms_order(study, b, 2*i + modes.index(mode)))


def key(spec):
    return (spec["suite"], spec.get("app", spec.get("work")), spec.get("variant", "-"),
            spec["engine"], spec["workers"])


def batches(study, stage, blocks):
    """Give each arm the full STAMP list to amortize the kernel checks."""
    require(stage == "screen" and study in ARMS and blocks in (len(ARMS[study]), 12, 24), "bad STAMP stage")
    cases = conditions(stage)
    for b in range(blocks):
        for j, mode in enumerate(("none", "all")):
            specs = [dict(cases[(i + b) % len(cases)], seed=b+1, series="probe", mode=mode)
                     for i in range(len(cases))]
            yield dict(block=b+1, specs=specs, order=arms_order(study, b, j))


def tasks(study, stage, blocks):
    if stage != "screen":
        yield from schedule(study, stage, blocks)
        return
    for group in batches(study, stage, blocks):
        for spec in group["specs"]:
            yield dict(block=group["block"], spec=spec, order=group["order"])
