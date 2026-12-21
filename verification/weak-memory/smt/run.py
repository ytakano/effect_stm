"""Check every observation separately. Save constraints and SAT witnesses."""

import argparse
import csv
from pathlib import Path
import sys

import z3

from scenarios import (
    DCTL, SITES, busy_after_commit, delayed_registration, global_try, handover,
    pair, publication, recovery, retirement, staged_link, updates,
)


def queries(site, order, segmented, width):
    args = site, order, segmented
    for name, skew in (("c05", False), ("c06", True)):
        yield name + "-single", updates(*args, skew, False), True, "sat"
        yield name + "-both", updates(*args, skew, True), True, "unsat"

    for reverse in (False, True):
        name = "c07-reverse" if reverse else "c07"
        graph, x, y = pair(*args, reverse=reverse)
        yield name + "-mixed", graph, x + y != 100, "unsat"
        before = 30 if reverse else 60
        yield name + "-old", graph, x == before, "sat"
        # A fresh DCTL peer must first advance the clock on conflict.
        result = "unsat" if site in DCTL else "sat"
        yield name + "-new", graph, x != before, result
    if site == "global":
        for abort in (False, True):
            name = "aborted" if abort else "committed"
            graph, x, y = global_try(order, segmented, abort)
            expected = z3.And(x == 60, y == 40) if abort else z3.And(x == 30, y == 70)
            yield name + "-visible", graph, expected, "sat"
            yield name + "-wrong", graph, z3.Not(expected), "unsat"
    if site == "tl2" and not segmented:
        result = "unsat" if order == "sc" else "sat"
        yield "next-busy", busy_after_commit(order), True, result
        yield "next-witness", busy_after_commit(order, exact=True), True, result
    if site in DCTL:
        graph, x, y = pair(*args, retry=True)
        yield "retry-mixed", graph, x + y != 100, "unsat"
        yield "retry-new", graph, x == 30, "sat"
    if site == "norec":
        for refresh in (1, 2):
            graph, x, y = pair(*args, refresh=refresh)
            yield f"refresh-{refresh}-mixed", graph, x + y != 100, "unsat"
            yield f"refresh-{refresh}-new", graph, x == 30, "sat" if refresh == 1 else "unsat"

    graph, x = recovery(*args, width)
    yield "recovery-old", graph, x == 60, "sat"
    yield "recovery-leak", graph, x != 60, "unsat"
    if not segmented:
        return
    for name, fail, retry in (("publish", False, False), ("cancel", True, False),
                              ("republish", True, True)):
        graph, current, data = publication(site, order, fail, retry)
        if data is None:
            yield name + "-old", graph, current == 1, "sat"
            yield name + "-exposed", graph, current != 1, "unsat"
        else:
            new = current == (3 if retry else 2)
            correct = data == (23 if retry else 17)
            yield name + "-new", graph, z3.And(new, correct), "sat"
            yield name + "-stale", graph, z3.And(new, z3.Not(correct)), "unsat"


def groups():
    for site in SITES:
        for width in (("common",) if site == "global" else (32, 64)):
            for layout in ("fixed", "segmented"):
                if site == "2plsf-segmented" and layout == "fixed":
                    continue
                for order in ("sc", "release"):
                    yield f"{site}-{width}-{layout}-{order}", queries(
                        site, order, layout == "segmented", width)
    g, snapshot, users = retirement()
    after, fresh = handover()
    late, seen = delayed_registration()
    bounded, slot = staged_link()
    faulty, leak = staged_link(broken_bound=True)
    yield "host", [
        ("cancel-bound", bounded, slot == 1, "unsat"),
        ("cancel-broken-bound", faulty, leak == 1, "sat"),
        ("delayed-reject", late, seen == 3, "sat"),
        ("delayed-accept", late, seen == 1, "unsat"),
        ("reuse", after, fresh == 3, "sat"),
        ("generation-aba", after, fresh == 1, "unsat"),
        ("still-in-use", g, z3.And(snapshot == 1, users == 1), "sat"),
        ("late", g, z3.And(snapshot == 2, users == 0), "sat"),
        ("premature-reclaim", g, z3.And(snapshot == 1, users == 0), "unsat"),
    ]


def run(out, rows):
    failures = 0
    for group, cases in groups():
        directory = out / group
        directory.mkdir()
        last = None
        for case, graph, predicate, expected in cases:
            if graph is not last:
                solver = graph.constrain()
                solver.set(timeout=30_000)
                last = graph
            solver.push()
            solver.add(predicate)
            (directory / (case + ".smt2")).write_text(solver.to_smt2())
            result = solver.check()
            if result == z3.sat:
                (directory / (case + ".model")).write_text(solver.model().sexpr())
            events = sum(map(len, graph.threads))
            rows.writerow([group, case, events, len(solver.assertions()), expected, result])
            if str(result) != expected:
                failures += 1
                print(group, case, expected, result, solver.reason_unknown(), flush=True)
            solver.pop()
    return failures


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    args.out.mkdir(parents=True)
    print("Z3", z3.get_version_string())
    with (args.out / "summary.csv").open("w") as log:
        rows = csv.writer(log, lineterminator="\n")
        rows.writerow(["group", "case", "events", "constraints", "expected", "actual"])
        sys.exit(int(run(args.out, rows) != 0))
