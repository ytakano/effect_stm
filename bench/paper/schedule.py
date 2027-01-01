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
SCALING_FIGURES = {
    2: [(engine, p) for engine in ("ss", "mutex", "tl2", "dctl", "dcotl") for p in (1, 3, 5, 7)],
}
VG_ENGINES = "ss-all ss-legacy ss-rlar ss tl2-both tl2-legacy tl2-rlar tl2"
VG_FIGURES = (3, 8, 9, 10)
KMEANS_FIGURES = {
    1: FIGURES[1],
    2: FIGURES[2],
    3: variants(VG_ENGINES),
    4: FIGURES[4],
    5: FIGURES[5],
    8: variants(VG_ENGINES, 1),
    9: variants(VG_ENGINES),
    10: variants(VG_ENGINES, 1),
}
EXPERIMENT = {1: 1, 2: 2, 3: 3, 4: 4, 5: 4, 6: 5, 7: 5, 8: 3, 9: 3, 10: 3}


def mode(figure):
    return "task" if figure in (2, 5, 9, 10) else "tx"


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


def shuffled_vg(rng, items):
    first, last = shuffled(rng, (items[:4], items[4:]))
    return shuffled(rng, first) + shuffled(rng, last)


def balanced_vg(rng, items):
    """Keep each STM's four configurations together in every reversal pair."""
    def leading_orders(block):
        # Each STM leads once per pair. Four Latin squares give 16 orders,
        # then two rotations put each label in two columns of the same parity.
        # Reversing these orders for the trailing block gives nine visits
        # per local position and four or five per absolute position.
        rows = []
        for offsets in [range(4)] * 4 + [(0, 2)]:
            labels = shuffled(rng, block)
            rows.extend(labels[i:] + labels[:i] for i in offsets)
        return shuffled(rng, rows)

    orders = []
    for ss, tl2, reverse in zip(leading_orders(items[:4]), leading_orders(items[4:]),
                                shuffled(rng, [True, False] * 9), strict=True):
        row = ss + tl2[::-1]
        orders.extend((row[::-1], row) if reverse else (row, row[::-1]))
    return orders


def check_series(diagnostic, *, kmeans=False, scaling=False):
    if scaling and (diagnostic or kmeans):
        raise ValueError("scaling is incompatible with diagnostic and kmeans")


def schedule(stage, *, kmeans=False, scaling=False):
    """Each measurement ID belongs to one figure only. No shared samples."""
    check_series(stage == "diagnostic", kmeans=kmeans, scaling=scaling)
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

    apps = ("kmeans",) if kmeans else APPS
    figures = SCALING_FIGURES if scaling else KMEANS_FIGURES if kmeans else FIGURES
    for f, items in figures.items():
        if stage == "diagnostic" and f not in ((9, 10) if kmeans else (6, 7)):
            continue
        grouped = kmeans and f in VG_FIGURES
        shuffle = shuffled_vg if grouped else shuffled
        if stage != "study":
            emit(f, stage, 1, shuffled(rng, apps), {a: shuffle(rng, items) for a in apps})
            continue
        for r in range(1, 4):
            emit(f, "warm", r, shuffled(rng, apps), {a: shuffle(rng, items) for a in apps})
        balance = balanced_vg if grouped else balanced
        orders = {a: balance(rng, items) for a in apps}
        for rep, app_order in enumerate(balanced(rng, apps), 1):
            emit(f, "study", rep, app_order, {a: order[rep-1] for a, order in orders.items()})
    return rows
