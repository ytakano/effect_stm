"""Count protocol threshold violations against ordered in each verified study."""
import csv
import io
from operator import gt, lt
import sys

from ..optimization import stats
from ..records import require
from . import bundle, design, tables, view

# A whole interval misses the target only if even its favorable end misses.
GATES = {
    "speed": (lt, 0.97, "_high", min),
    "p99": (gt, 1.05, "_low", max),
    "success": (lt, -0.01, "_high", min),
    "limit": (gt, 0.01, "_low", max),
}


def summarize(study, rows):
    groups = {}
    for candidate in design.ARMS[study][1:]:
        for stage in bundle.timing_stages(study):
            for spec in design.conditions(stage):
                group = candidate, stage, spec["engine"]
                groups.setdefault(group, {})[tuple(map(str, design.key(spec)))] = {}

    for row in rows:
        if row["left"] != "ordered":
            continue
        group = row["right"], row["stage"], row["method"]
        case = tuple(row[k] for k in stats.KEY)
        require(row["study"] == study and row["n"] == "12" and case in groups.get(group, {}),
                f"{study}: unexpected comparison {group} {case}")
        layouts = groups[group][case]
        layout = row["layout"]
        require(layout not in layouts, f"{study}: duplicate {group} {case} {layout}")
        layouts[layout] = row

    result = []
    for (candidate, stage, method), cases in groups.items():
        for case, layouts in cases.items():
            require(layouts.keys() == set(design.LAYOUTS),
                    f"{study}: incomplete or unknown layouts for {candidate} {stage} {case}")
        for metric, (outside, threshold, end, worst) in GATES.items():
            counts = []
            medians = []
            intervals = 0
            for layouts in cases.values():
                values = [float(row[metric]) for row in layouts.values()]
                medians.extend(values)
                counts.append(sum(outside(value, threshold) for value in values))
                intervals += sum(outside(float(row[metric + end]), threshold) for row in layouts.values())
            result.append(dict(
                study=study, candidate=candidate, stage=stage, method=method, metric=metric,
                conditions=len(cases), comparisons=len(medians), median_outside=sum(counts),
                conditions_ge1=sum(n >= 1 for n in counts), conditions_ge2=sum(n >= 2 for n in counts),
                conditions_ge3=sum(n >= 3 for n in counts), interval_outside=intervals,
                worst_median=worst(medians),
            ))
    return result


def main():
    rows = []
    for study in design.ARMS:
        data = view.verified(view.HERE / "data" / study, study)["comparisons.csv"]
        rows.extend(summarize(study, csv.DictReader(io.StringIO(data.decode()))))
    sys.stdout.buffer.write(tables.csv_bytes(rows))


if __name__ == "__main__":
    main()
