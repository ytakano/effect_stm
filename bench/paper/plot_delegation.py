"""Publication views of transaction latency and paired task runs with delegation."""
import csv
import gzip
import math
from collections import Counter
from decimal import Decimal, InvalidOperation, ROUND_HALF_UP
from statistics import median
from typing import NamedTuple

from .schedule import APPS, FIGURES, NAMES, mode
from .stats import require


ENGINES = ("ss", "single", "multi")
LABELS = ("Direct", "Single", "Multi")
SHOWN = {4: ["kmeans"], 5: ["kmeans", "intruder"]}
REPS = range(1, 37)
QUANTILES = ("median", "p95", "p99", "p999")
DOT_START, DOT_SPAN = 101, 368
DOT_TOP = 195


def percent(value, total):
    return 100 * Decimal(value) / Decimal(total)


def number(value, digits=2):
    rounded = value.quantize(Decimal(1).scaleb(-digits), rounding=ROUND_HALF_UP)
    require(not value or rounded, "delegation value below display precision")
    return str(rounded)


def counters(row):
    """Count handoffs separately from calls made while participation was active."""
    keys = ("attempts", "conflicts", "calls", "requests", "resubmitted")
    delegated = ("active", "members", "leaders", "eligible", "followers")
    direct = row["engine"] == "ss"
    counts = {k: int(row[k]) for k in keys + (() if direct else delegated)}
    calls, attempts, requests = (counts[k] for k in ("calls", "attempts", "requests"))
    require(min(counts.values()) >= 0 and 0 < requests == int(row["completed"])
            and calls == requests + counts["resubmitted"] and calls <= attempts
            and attempts == requests + counts["conflicts"], "invalid call or attempt totals")
    if direct:
        require(not any(row[k] for k in delegated), "unexpected Direct delegation counts")
    else:
        require(counts["members"] == counts["followers"] and
                counts["members"] + counts["leaders"] <= counts["eligible"] <= counts["active"] <= calls,
                "invalid delegation counts")
    # The CSV also contains binary floating-point fractions. Use them only as cross-checks.
    require(math.isclose(float(row["conflict_rate"]), counts["conflicts"]/attempts, rel_tol=1e-12)
            and (direct or all(math.isclose(float(row[k+"_rate"]), counts[k]/calls, rel_tol=1e-12)
                               for k in ("active", "members"))), "inconsistent delegation rates")
    return counts


def check_summary(f, rows, inputs):
    require(set(rows) == {(a, e) for a in APPS for e, _ in FIGURES[f]}, "wrong delegation grid")
    for (a, e), row in rows.items():
        require(row["figure"] == str(f) and row["mode"] == mode(f) and row["workers"] == "7"
                and (row["app"], row["engine"]) == (a, e) and inputs[a] == row["input_sha256"]
                and inputs[a] and int(row["planned"]) == int(row["complete"]) == len(REPS)
                and int(row["incomplete"]) == 0, f"wrong inputs or incomplete study for {a} {e}")
        c = counters(row)
        require(int(row["n"]) == (len(REPS) if f == 5 else c["requests"]), "wrong sample count")
        if e != "ss" and a not in SHOWN[f]:
            require(not c["members"], f"unexpected delegated calls for {a} {e}")
        if f == 4:
            times = [Decimal(row[k])/1000 for k in QUANTILES]
            require(all(t.is_finite() and t > 0 for t in times) and times == sorted(times),
                    "invalid latency")


def paired_increases(rows, observations):
    """Keep one duration per repetition and only running totals for the counters."""
    durations = {key: {} for key in rows}
    totals = {key: Counter() for key in rows}
    for r in observations:
        if r["figure"] != "5" or r["phase"] != "study":
            continue
        a, e, rep = r["app"], r["engine"], int(r["rep"])
        key = a, e
        require(key in rows and rep in REPS and rep not in durations[key]
                and r["id"] == f"study-f5-{a}-{e}-p7-r{rep:02}" and r["workers"] == "7"
                and r["experiment"] == "4"
                and r["status"] == "complete" and r["mode"] == r["actual_mode"] == "task"
                and r["input_sha256"] == rows[key]["input_sha256"], "invalid or duplicate task run")
        elapsed = int(r["elapsed_ns"])
        require(elapsed > 0 and elapsed == int(r["sum"]) and int(r["n"]) == 1, "invalid duration")
        c = counters(r)
        durations[key][rep] = elapsed
        totals[key].update(c)
    for key, row in rows.items():
        times = durations[key]
        require(len(times) == len(REPS) and totals[key] == counters(row)
                and sum(times.values()) == int(row["sum"])
                and median(map(Decimal, times.values())) == Decimal(row["median"]),
                f"missing runs or inconsistent task summary for {key}")
    changes = {}
    for a in SHOWN[5]:
        direct = durations[a, "ss"]
        for e in ENGINES[1:]:
            changes[a, e] = [percent(durations[a, e][i] - direct[i], direct[i]) for i in REPS]
    return changes


def change_ticks(changes):
    """Include zero and both extreme paired differences."""
    values = [float(x) for sample in changes.values() for x in sample]
    low, high = min(0, min(values)), max(0, max(values))
    span = max(1., high-low)
    for factor in (1, 2, 2.5, 5, 10):
        step = factor * 10**math.floor(math.log10(span/5))
        first = math.floor(low/step)
        last = math.ceil(high/step)
        if last-first <= 6:
            return [i*step for i in range(first, max(first+1, last)+1)]
    raise ValueError("invalid task changes")


def position(value, ticks):
    return DOT_START + (float(value)-ticks[0])*DOT_SPAN/(ticks[-1]-ticks[0])


def swarm(sample, ticks):
    """Place dots without moving them along the percentage axis."""
    spacing = 3.15
    spots = []
    for value in sorted(sample):
        x = position(value, ticks)
        choices = [0]
        for u, z in spots:
            if x-u < spacing:
                dy = math.sqrt(spacing**2 - (x-u)**2)
                choices.extend([z+dy, z-dy])
        offset = min((k for k in choices if all(math.hypot(x-u, k-z) > spacing-.0001
                                                for u, z in spots)), key=abs)
        spots.append((x, offset))
    low, high = min(z for _, z in spots), max(z for _, z in spots)
    return [x for x, _ in spots], [z-(high+low)/2 for _, z in spots]


class SwarmRow(NamedTuple):
    top: float
    bottom: float
    xs: list[float]
    ys: list[float]

    @property
    def center(self):
        return (self.top + self.bottom)/2


def swarm_layout(changes, ticks):
    """Size rows in points before creating the figure, keeping the tick scale fixed."""
    rows = {}
    top = DOT_TOP
    for app in SHOWN[5]:
        for engine in ENGINES[1:]:
            xs, offsets = swarm(changes[app, engine], ticks)
            # Leave four points from each outermost dot center to the row boundary.
            height = max(30, math.ceil(max(offsets)-min(offsets)+8))
            rows[app, engine] = SwarmRow(top, top+height, xs, [top+height/2+z for z in offsets])
            top += height
    return rows, top


INK, MUTED, RULE = "#182d38", "#405767", "#cfdbe0"
PALETTE = [("#337ca8", "#205979", ""), ("#afceab", "#2e5d43", "///"), ("#d5e8c8", "#26533e", "xxx")]


class Chart:
    def __init__(self, fig, width, height):
        self.width = width
        self.ax = fig.add_axes([0, 0, 1, 1], xlim=(0, width), ylim=(height, 0))
        self.ax.axis("off")

    def text(self, x, y, s, align="left", size=8.5, weight="normal", color=INK, **kwargs):
        self.ax.text(x, y, s, ha=align, va="center", fontsize=size, fontweight=weight,
                     color=color, **kwargs)

    def line(self, x, y, x2, y2, color=RULE, lw=.55):
        self.ax.plot([x, x2], [y, y2], color=color, lw=lw, zorder=0, solid_capstyle="butt")

    def bar(self, i, x, y, width, height):
        from matplotlib.patches import Rectangle

        face, edge, hatch = PALETTE[i]
        self.ax.add_patch(Rectangle((x, y), width, height, facecolor=face, edgecolor=edge,
                                    hatch=hatch, linewidth=.55, zorder=2))

    def conflict_axis(self, start, span, bottom, size, ticks):
        for tick in ticks:
            x = start + span*tick/ticks[-1]
            self.text(x, 24, str(tick), "center", size, color=MUTED)
            self.line(x, 33, x, bottom, RULE if tick else MUTED, .48 if tick else .7)

    def check_labels(self, fig):
        fig.canvas.draw()
        renderer = fig.canvas.get_renderer()
        bounds = []
        for label in self.ax.texts:
            box = label.get_window_extent(renderer)
            require(fig.bbox.contains(box.x0, box.y0) and fig.bbox.contains(box.x1, box.y1)
                    and not any(box.overlaps(other) for other in bounds),
                    f"clipped or overlapping delegation label: {label.get_text()}")
            bounds.append(box)


def share(row, field):
    return "—" if row["engine"] == "ss" else number(percent(row[field], row["calls"]))


def transaction_chart(chart, rows, conflicts, latency):
    text, line, bar, w = chart.text, chart.line, chart.bar, chart.width
    data = [rows["kmeans", e] for e in ENGINES]
    text(3, 9, "K-means", size=10, weight="bold")
    text(3, 24, "7 workers", size=8.2, color=MUTED)
    for y in (33, 99):
        line(1, y, w-1, y, MUTED, .68)
    for i, name in enumerate(LABELS):
        text(3, 44+i*22, name, size=8.8, weight="bold")
    for y in (55, 77):
        line(1, y, w-1, y, RULE, .45)
    line(204, 2, 204, 99)
    text(132, 9, "Share of calls (%)", "center", 9.2, "bold")
    for x, name, field in [(100, "Participating", "active"), (166, "Delegated", "members")]:
        text(x, 24, name, "center", 8.2, color=MUTED)
        for i, row in enumerate(data):
            text(x, 44+22*i, share(row, field), "center", 8.8,
                 "bold" if field == "members" and i else "normal")
    text(332.5, 9, "Conflicts (% of attempts)", "center", 9.2, "bold")
    chart.conflict_axis(223, 219, 99, 8.2, conflicts)
    for i, row in enumerate(data):
        y = 44+i*22
        rate = percent(row["conflicts"], row["attempts"])
        dx = float(rate)*219/conflicts[-1]
        bar(i, 223, y-5, dx, 10)
        text(227+dx, y, number(rate), weight="bold", size=8.4,
             bbox=dict(facecolor="white", edgecolor="none", pad=.35))

    text(3, 119, "Pooled transaction latency (µs)", size=9.4, weight="bold")
    for i, x in enumerate((279, 351, 423)):
        bar(i, x, 114.7, 12, 8.6)
        text(x+16, 119, LABELS[i], size=8.6)
    scale = 143/latency[-1]
    for tick in latency:
        y = 292-scale*tick
        text(16, y, str(tick), "right", 8.4, color=MUTED)
        line(22, y, w-1, y, MUTED if not tick else RULE, .68 if not tick else .55)
    for j, (name, field) in enumerate(zip(("Median", "p95", "p99", "p99.9"), QUANTILES, strict=True)):
        center = 22+(w-23)*(j+.5)/4
        text(center, 305, name, "center", 9, "bold")
        for i, row in enumerate(data):
            x = center+32*(i-1)
            value = Decimal(row[field])/1000
            height = float(value)*scale
            bar(i, x-12, 292-height, 24, height)
            text(x, 285-height, number(value, 3), "center", 8.3,
                 bbox=dict(facecolor="white", edgecolor="none", pad=.28))
    line(1, 318, w-1, 318, MUTED, .68)
    text(3, 330, "Participating calls can still complete locally. Delegated calls ran on another worker.",
         size=8.35, color=MUTED)


def task_chart(chart, rows, dots, bottom, conflicts, ticks):
    text, line, w = chart.text, chart.line, chart.width
    text(3, 9, "App", size=9, weight="bold")
    text(3, 24, "7 workers", size=8.2, color=MUTED)
    text(55, 9, "Mode", size=9, weight="bold")
    text(147, 9, "Share of calls (%)", "center", 8.8, "bold")
    text(119, 24, "Participating", "center", 8.1, color=MUTED)
    text(176, 24, "Delegated", "center", 8.1, color=MUTED)
    text(288, 9, "Conflicts (% of attempts)", "center", 8.8, "bold")
    text(427, 9, "Median task time", "center", 8.8, "bold")
    text(401, 24, "ms", "center", 8.2, color=MUTED)
    text(451, 24, "vs. Direct", "center", 8.2, color=MUTED)
    line(207, 2, 207, 153)
    line(375, 2, 375, 153)
    chart.conflict_axis(218, 124, 153, 8.1, conflicts)
    for y in (33, 93, 153):
        line(1, y, w-1, y, MUTED, .68)
    for j, a in enumerate(SHOWN[5]):
        text(3, 63+j*60, NAMES[a], size=9.1, weight="bold")
        direct = Decimal(rows[a, "ss"]["median"])
        for i, e in enumerate(ENGINES):
            y = 43+j*60+i*20
            row = rows[a, e]
            if i:
                line(53, y-10, w-1, y-10, RULE, .45)
            text(55, y, LABELS[i], size=8.5, weight="bold")
            text(119, y, share(row, "active"), "center", 8.6)
            text(176, y, share(row, "members"), "center", 8.6, "bold" if i else "normal")
            rate = percent(row["conflicts"], row["attempts"])
            dx = 124*float(rate)/conflicts[-1]
            chart.bar(i, 218, y-4.8, dx, 9.6)
            text(221.5+dx, y, number(rate), size=8.35, weight="bold",
                 bbox=dict(facecolor="white", edgecolor="none", pad=.25))
            value = Decimal(row["median"])
            text(401, y, number(value/10**6), "center", 8.6)
            delta = percent(value-direct, direct)
            sign = "+" if delta > 0 else ""
            text(451, y, sign+number(delta)+"%" if i else "—", "center", 8.65, "bold" if i else "normal")

    text(3, 170, "Change in task completion time relative to Direct (%)", size=9.5, weight="bold")
    text(w-3, 170, "36 paired runs per comparison", "right", size=8.3, color=MUTED)
    for tick in ticks:
        x = position(tick, ticks)
        text(x, 186, f"{tick:g}", "center", 8.1, color=MUTED)
        line(x, DOT_TOP, x, bottom, RULE if tick else MUTED, .48 if tick else .7)
    line(1, DOT_TOP, w-1, DOT_TOP, MUTED, .68)
    for a in SHOWN[5]:
        single, multi = dots[a, "single"], dots[a, "multi"]
        text(3, (single.top+multi.bottom)/2, NAMES[a], size=9.1, weight="bold")
        line(53, single.bottom, w-1, single.bottom, RULE, .45)
        line(1, multi.bottom, w-1, multi.bottom, MUTED, .68)
        for i, e in enumerate(ENGINES[1:]):
            row = dots[a, e]
            text(55, row.center, LABELS[i+1], size=8.5, weight="bold")
            chart.ax.scatter(row.xs, row.ys, s=6.7, marker="o", linewidths=.5,
                             edgecolors="#184b36", facecolors="#f5faf1" if i else "#30684b", zorder=3)
    text(3, bottom+12, "Each dot compares one run with Direct in the same repetition. Positive values mean a slower run.",
         size=8.2, color=MUTED)
    text(3, bottom+25, "The table compares medians across repetitions. Individual transactions were untimed.",
         size=8.2, color=MUTED)


def draw_delegation(f, rows, inputs, observations, output, width_mm):
    try:
        check_summary(f, rows, inputs)
        highest = max(percent(r["conflicts"], r["attempts"]) for (a, _), r in rows.items() if a in SHOWN[f])
        conflicts = list(range(0, 101 if highest > 80 else 81, 20))
        if f == 5:
            if isinstance(observations, list):
                changes = paired_increases(rows, observations)
            else:
                with gzip.open(observations, "rt", newline="") as src:
                    changes = paired_increases(rows, csv.DictReader(src))
            ticks = change_ticks(changes)
            dots, bottom = swarm_layout(changes, ticks)
            height = bottom + 38
        else:
            top = max(Decimal(rows["kmeans", e]["p999"])/1000 for e in ENGINES)
            step = max(1, math.ceil(top/4))
            ticks = list(range(0, step*math.ceil(top/step)+1, step))
            height = 341
    except (InvalidOperation, KeyError, TypeError) as exc:
        raise ValueError("missing or invalid delegation data") from exc

    from matplotlib import pyplot as plt

    width = width_mm*72/25.4
    with plt.rc_context({"font.family": "DejaVu Sans", "font.size": 8, "pdf.fonttype": 42,
                         "hatch.linewidth": .42, "figure.dpi": 155}):
        fig = plt.figure(figsize=(width/72, height/72), facecolor="white")
        try:
            chart = Chart(fig, width, height)
            if f == 4:
                transaction_chart(chart, rows, conflicts, ticks)
                title = "STAMP / K-means / SS-STM delegation / 7 workers"
            else:
                task_chart(chart, rows, dots, bottom, conflicts, ticks)
                title = "STAMP / Task completion time for K-means and Intruder / SS-STM / 7 workers"
            chart.check_labels(fig)
            fig.savefig(output, format="pdf", metadata={"CreationDate": None, "ModDate": None,
                                                        "Title": title})
        finally:
            plt.close(fig)
    axes = [dict(metric="conflict_rate", apps=SHOWN[f], unit="%", ticks=conflicts)]
    if f == 4:
        axes.append(dict(metric="pooled_transaction_latency", apps=SHOWN[f], unit="µs", ticks=ticks))
    else:
        axes.append(dict(metric="paired_task_change", apps=SHOWN[f], unit="%", ticks=ticks))
    return axes
