"""Predeclare separate, reproducible pilot, diagnostic and publication runs."""
from random import Random

APPS = ("bayes", "genome", "intruder", "kmeans", "labyrinth", "ssca2", "vacation", "yada")
NAMES = dict(zip(APPS, ("Bayes", "Genome", "Intruder", "K-means",
                       "Labyrinth", "SSCA2", "Vacation", "Yada"), strict=True))


def variants(names, workers=7):
    return [(name, workers) for name in names.split()]


FIGURES = {
    1: variants("gl tl2 norec dctl dcotl 2plsf mv ss mutex"),
    2: [(engine, p) for engine in ("ss", "mutex") for p in (1, 3, 5, 7)],
    3: variants("ss ss-all tl2 tl2-both"),
    4: variants("ss single multi"),
    5: variants("ss single multi"),
    6: variants("ss-base ss-pf ss-ro ss-rw ss-both ss-all tl2-base tl2-ro tl2-rw tl2-both"),
    7: variants("ss-base ss-both ss-all tl2-base tl2-both", 1),
}
EXPERIMENT = {1: 1, 2: 2, 3: 3, 4: 4, 5: 4, 6: 5, 7: 5}


def mode(figure):
    return "task" if figure in (2, 5) else "tx"


def shuffled(rng, items):
    out = list(items)
    rng.shuffle(out)
    return out


def balanced(rng, items):
    """18 permutations and their reversals, balanced to the nearest feasible count.

    Even n rotates matched columns as pairs. For odd n a full cyclic
    square suffices for 3 and 9. For 5, separate mirrored columns by
    two to cover all labels even in the final three rotations. Its
    middle position must have even counts (6 or 8 rather than 7 or 8).
    """
    n = len(items)
    half = n // 2
    cycle = n if n % 2 else half
    pairs = []
    while len(pairs) < 18:
        labels = shuffled(rng, items)
        for offset in range(cycle):
            if n % 2:
                columns = [0, 1, 4, 3, 2] if n == 5 else range(n)
                row = [labels[(i + offset) % n] for i in columns]
            else:
                row = [None] * n
                for i in range(half):
                    j = (i + offset) % half
                    a, b = shuffled(rng, (labels[j], labels[j + half]))
                    row[i], row[-1 - i] = a, b
            pairs.append(row)
            if len(pairs) == 18:
                break
    return [order for row in shuffled(rng, pairs) for order in (row, row[::-1])]


def schedule(stage):
    """Each measurement ID belongs to one figure only. No shared samples."""
    if stage not in ("pilot", "study", "diagnostic", "smoke"):
        raise ValueError(stage)
    rng = Random(101 if stage == "pilot" else 42)
    rows = []

    def emit(figure, phase, rep, apps, orders):
        for app in apps:
            for position, (engine, workers) in enumerate(orders[app], 1):
                mid = f"{phase}-f{figure}-{app}-{engine}-p{workers}-r{rep:02}"
                rows.append(dict(id=mid, index=len(rows), phase=phase,
                                 experiment=EXPERIMENT[figure], figure=figure, mode=mode(figure),
                                 app=app, workers=workers, engine=engine, rep=rep, position=position))

    for f, items in FIGURES.items():
        if stage == "diagnostic" and f < 6:
            continue
        if stage != "study":
            emit(f, stage, 1, shuffled(rng, APPS), {a: shuffled(rng, items) for a in APPS})
            continue
        for r in range(1, 4):
            emit(f, "warm", r, shuffled(rng, APPS), {a: shuffled(rng, items) for a in APPS})
        orders = {a: balanced(rng, items) for a in APPS}
        for rep, apps in enumerate(balanced(rng, APPS), 1):
            emit(f, "study", rep, apps, {a: order[rep-1] for a, order in orders.items()})
    return rows
