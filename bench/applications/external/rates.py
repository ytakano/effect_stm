"""Inspect initial Kappa match counts and MØD enabled reaction multiplicities."""

import argparse
from collections import Counter
import csv
from fractions import Fraction
import json
import math
from pathlib import Path
import re
import subprocess
import tempfile
from unittest.mock import patch

import kasim
import modsim
from models import KASIM, Model, require


def kappa_rates(text, social):
    # Kappa edit notation places the before-state to the left of the slash.
    # Query that same pattern at time zero, before any event is executed.
    rules = []
    for line in text.splitlines():
        if " @ " not in line:
            continue
        edit, value = line.split(" @ ")
        pattern = re.sub(r"/[\w.]+(?=[]}])", "", edit)
        kind = (("rewire" if "x[1/2]" in edit else "imitate") if social else
                ("attach" if "free/tree" in edit else "detach"))
        text += f"%obs: 'rule{len(rules)}' |{pattern}|\n"
        rules.append((kind, Fraction(value.replace(" ", ""))))
    with tempfile.TemporaryDirectory() as td:
        folder = Path(td)
        (folder / "rates.ka").write_text(text)
        subprocess.run([str(KASIM), "-mode", "batch", "-i", "rates.ka", "-seed", "17",
                        "-l", "0", "-p", "1", "--no-log", "-o", "rates.csv"],
                       cwd=folder, stdout=subprocess.DEVNULL, check=True, timeout=30)
        with (folder / "rates.csv").open() as f:
            row, = csv.DictReader(line for line in f if not line.startswith("#"))
    matches, rates = Counter(), Counter()
    for i, (kind, unit) in enumerate(rules):
        count = int(row[f"rule{i}"])
        matches[kind] += count
        rates[kind] += count * unit
    return +matches, +rates


def mod_rates(m, initial, rules, unit):
    activity = []
    with modsim.quiet_seed():
        modsim.mod.rngReseed(17)
    with patch.object(modsim, "polymer" if m.d else "small_social",
                      return_value=(initial, rules, unit)):
        sim = modsim.build(m, activity)
        sim.simulate(iterations=1)
    matches, rates = Counter(), Counter()
    if m.d == 0 and not m.small:
        available = {f"V{i}_{x}": 1 for i, x in enumerate(m.opinions)}
        def count(v):
            return available.get(next(iter(v.graph.vertices)).stringLabel, 0)
    else:
        def count(v):
            return initial.get(v.graph, 0)
    for e in sim.dg.edges:
        consumed = Counter(e.sources)
        ways = math.prod(math.comb(count(v), k) for v, k in consumed.items())
        for kind in [r.name for r in e.rules] or ["imitate"]:
            matches[kind] += ways
            rates[kind] += ways * Fraction(unit[kind]).limit_denominator()
    require(len(activity) <= 1 and math.isclose(sum(rates.values()), sum(activity)),
            "MØD simulator activity differs from multiplicities")
    return +matches, +rates


def inspect(m, variant="standard"):
    text = kasim.kappa(m)
    if m.d:
        initial, rules, unit = modsim.polymer(m)
        slots = (m.d - 1) * m.length + 1
        expected = Counter(attach=m.roots * slots * (m.n // 2), detach=m.roots)
        if variant == "twins":
            # Two identical, length-two trees and two free units (six total).
            tree, free = initial
            text = text.replace("%init: 1 A(state{root}", "%init: 2 A(state{root}")
            text = text.replace("%init: 3 A(state{free}", "%init: 2 A(state{free}")
            initial = {tree: 2, free: 2}
            expected = Counter(attach=slots * 4, detach=2)
        elif variant == "full":
            # The root has two leaves, so only the leaves have vacant sites.
            _, free = initial
            node, edge = modsim.node, modsim.edge
            tree = modsim.graph(node(0, "R3") + node(1, "T0") + node(2, "T0")
                                + edge(0, 1) + edge(0, 2, "R"))
            initial = {tree: 1, free: 3}
            text = re.sub(r"%init: 1 .*", "%init: 1 A(state{root},up[.],l[1],r[2]), "
                          "A(state{tree},up[1],l[.],r[.]), A(state{tree},up[2],l[.],r[.])", text)
            expected = Counter(attach=12, detach=2)
        theory = dict(attach=Fraction(1, m.n), detach=Fraction(1))
    elif m.small:
        initial, rules, unit = modsim.small_social()
        expected = Counter(imitate=2, rewire=1)
        theory = dict(imitate=Fraction(1, 4), rewire=Fraction(1, 12))
    else:
        initial, rules, unit = {}, [], dict(imitate=0.5)
        expected = Counter(imitate=2*sum(m.opinions[i] != m.opinions[j] for i, j in m.edges))
        theory = dict(imitate=Fraction(1, 2))
    exact = Counter({k: cnt * theory[k] for k, cnt in expected.items()})
    k = kappa_rates(text, not m.d)
    g = mod_rates(m, initial, rules, unit)
    require(k == g == (expected, exact), f"multiplicity mismatch {k} {g} {expected} {exact}")
    return dict(case=m.case, size=m.n, shape=m.shape, variant=variant,
                matches=dict(expected), rates={k: str(v) for k, v in exact.items()},
                total=str(sum(exact.values())), kasim="pass", mod="pass")


def cases():
    yield inspect(Model("social", 3, "small", 1))
    for case in ("chain", "branch"):
        yield inspect(Model(case, 4, "small"))
        twin = Model(case, 6, "one")
        twin.length = 2
        yield inspect(twin, "twins")
    yield inspect(Model("branch", 6, "one"), "full")
    for shape in ("ring", "star"):
        yield inspect(Model("social", 64, shape))
    agree = Model("social", 6, "ring")
    agree.opinions = [0] * 6
    yield inspect(agree, "agreement")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("file", type=Path)
    p.add_argument("--verify", action="store_true")
    a = p.parse_args()
    rows = list(cases())
    if a.verify:
        require(json.loads(a.file.read_text()) == rows, "changed transition table")
    else:
        with a.file.open("x") as f:
            json.dump(rows, f, indent=2, sort_keys=True)
            f.write("\n")
    print(len(rows), "matched rate tables")
