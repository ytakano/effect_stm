"""Derive matched ratios, resource deltas and per-trajectory rates from verified samples."""
from collections import defaultdict

from .report import AXES, stats
from .records import require


def comparisons(points, resources_only=False):
    """Keep each input and parallelism separate. Never pool unlike workloads."""
    axes = AXES[:-3]
    paired = defaultdict(dict)
    for p in points:
        key = tuple(p[a] for a in AXES)
        rows = paired[key]
        require(p["rep"] not in rows, "duplicate observation")
        rows[p["rep"]] = p
    results = []
    for key, rows in sorted(paired.items()):
        *conditions, method, workers, copies = key
        if method != "ss-auto":
            continue
        case = conditions[0]
        controls = []
        if case == "h1":
            controls += [("fast",workers), ("mutex",workers)]
        elif case in ("h2","remesh"):
            controls.append(("upstream",workers))
        else:
            controls += [("seq",1), ("staged",1), ("direct",workers),
                         ("kasim",1), ("mod",1), ("mutex",workers)]
        controls += [("ss-cell",workers), ("ss-identity",workers)]
        if workers > 1:
            controls.append(("ss-auto",1))
        for control, count in controls:
            other = paired.get((*conditions, control, count, copies))
            if not other:
                continue
            require(rows.keys() == other.keys(), "unmatched repetitions")
            tests = [(rows[i], other[i]) for i in sorted(rows)]
            successful = [(a,b) for a,b in tests if a["status"] == b["status"] == "ok"]
            entry = dict(zip(axes, conditions, strict=True))
            entry.update(workers=workers, copies=copies, control=control, control_workers=count,
                         planned=len(tests), pairs=len(successful))
            fields = ("rss_mib","group_rss_mib") if resources_only else (
                "wall_ms","process_ms","rss_mib","changes_s","trajectories_s")
            for field in fields:
                ratios, differences = [], []
                for current, base in successful:
                    a, b = current.get(field), base.get(field)
                    if a is None or b is None:
                        continue
                    differences.append(a-b)
                    if field in ("changes_s", "trajectories_s"):
                        if b:
                            ratios.append(a/b)
                    elif a:
                        ratios.append(b/a)
                entry[field+"_pairs"] = len(ratios)
                entry[field+"_ratio"], entry[field+"_q1"], entry[field+"_q3"] = stats(ratios)
                entry[field+"_delta"] = stats(differences)[0]
            results.append(entry)
    return results
