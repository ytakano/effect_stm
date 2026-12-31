"""Draw all seven vector figures using only the published CSV and layout JSON."""
import argparse
import csv
import json
import math
from pathlib import Path

from .schedule import APPS, FIGURES, NAMES, mode
from .stats import require


WIDTH_MM = 170
UNITS = {"ns": 1, "µs": 1000, "ms": 10**6, "s": 10**9}
BLUE, ORANGE, GRAY, GREEN = "#89bce9", "#f9bb79", "#d1d7dc", "#abcfa5"
LABELS = {
    1: "GL TL2 NOrec DCTL DCOTL 2PLSF MV SS Mutex".split(),
    3: ["SS-STM", "SS-STM w/o VG", "TL2", "TL2 w/o VG"],
    4: ["Direct", "Single", "Multi"],
    5: ["Direct", "Single", "Multi"],
    6: "Base PF RO RW RO+RW All Base RO RW RO+RW".split(),
    7: "Base RO+RW All Base RO+RW".split(),
}


def table(path):
    with path.open(newline="") as src:
        rows = list(csv.DictReader(src))
    data = {}
    for r in rows:
        f, p = int(r["figure"]), int(r["workers"])
        k = f, r["app"], r["engine"], p
        require(k not in data and r["mode"] == mode(f), "duplicate or wrong timing mode")
        complete = int(r["complete"])
        data[k] = None
        if complete:
            values = [float(r[name]) for name in ("lower", "q1", "median", "q3", "upper")]
            require(all(math.isfinite(x) and x >= 0 for x in values)
                    and values[1] <= values[2] <= values[3], "invalid quartiles")
            data[k] = values
    expected = {(f, a, e, p) for f, items in FIGURES.items() for a in APPS for e, p in items}
    require(set(data) == expected, "wrong condition grid")
    return data


def panels(decision, layout, f):
    group = mode(f)
    rows = layout.get(group, decision["panels"][group]["rows"])
    require(sorted(a for row in rows for a in row) == sorted(APPS) and all(rows), "panel layout")
    return rows


def scale(peak, settings=None):
    """Choose 4..6 labeled ticks and an upper limit near 110% of the peak."""
    require(peak > 0, "no visible values in this row")
    settings = settings or {}
    unit = settings.get("unit", next((unit for unit, value in reversed(UNITS.items())
                                      if peak >= value), "ns"))
    factor = UNITS[unit]
    target = 1.1*peak/factor
    exponent = math.floor(math.log10(target))
    options = []
    for power in range(exponent-2, exponent+1):
        for step in (1, 2, 2.5, 5, 10):
            delta = step * 10**power
            for n in (3, 4, 5):
                if delta*n >= target - 1e-12:
                    options.append((delta*n, abs(n-4), n, delta))
    _, _, n, delta = min(options)
    if "step" in settings or "intervals" in settings:
        delta, n = settings["step"], settings["intervals"]
        nice = delta/10**math.floor(math.log10(delta))
        require(any(math.isclose(nice, x) for x in (1, 2, 2.5, 5, 10))
                and n in (3, 4, 5) and delta*n*factor >= peak, "invalid or clipping axis")
    return unit, factor, [i*delta for i in range(n+1)]


def style(f, i):
    if f == 1:
        return [(BLUE, "//"), (ORANGE, "xx")][i-7] if i >= 7 else (GRAY, "")
    if f == 3:
        return ((GREEN, "//") if i % 2 else ((BLUE, "") if i == 0 else (GRAY, "")))
    if f in (4, 5):
        return [(BLUE, ""), (GREEN, "//"), (GREEN, "xx")][i]
    start = 6 if f == 6 else 3
    if i in (0, start):
        return (BLUE if i == 0 else GRAY), ""
    label = LABELS[f][i]
    return GREEN, {"PF": "..", "RO": "/", "RW": "xx", "RO+RW": "///", "All": "++"}[label]


def panel_labels(f, row, app, values, opts):
    """Read medians in the original ns before scaling the vertical axis."""
    if f != 1 or len(row) != 1 or opts.get("median_labels") is not True:
        return NAMES[app], None
    labels = []
    for name, entry in zip(LABELS[f], values, strict=True):
        median = "NA" if entry is None else f"{entry[2]:.1f}"
        labels.append(f"{name}\n{median}")
    return f"{NAMES[app]} (medians below in ns)", labels


def boxes(ax, f, entries, rotation, labels=None):
    for i, values in enumerate(entries):
        if values is None:
            if labels is None:
                ax.text(i, .04, "NA", ha="center", transform=ax.get_xaxis_transform(), rotation=90)
            continue
        color, hatch = style(f, i)
        stat = dict(zip(("whislo", "q1", "med", "q3", "whishi"), values, strict=True))
        ax.bxp([stat], positions=[i], widths=.68, showfliers=False, manage_ticks=False,
               patch_artist=True, boxprops=dict(facecolor=color, edgecolor="black",
                                               linewidth=.65, hatch=hatch),
               capprops=dict(color="black", linewidth=.6),
               whiskerprops=dict(color="black", linewidth=.6),
               medianprops=dict(color="black", linewidth=1.05))
    ax.set_xlim(-.65, len(entries)-.35)
    ax.set_xticks(range(len(entries)), labels or LABELS[f], rotation=0 if labels else rotation)
    if f in (6, 7):
        split = 6 if f == 6 else 3
        for lo, hi, name in ((0, split-1, "SS-STM"), (split, len(entries)-1, "TL2")):
            coord = ax.get_xaxis_transform()
            ax.annotate(name, xy=((lo+hi)/2, 0), xycoords=coord, xytext=(0, -39),
                        textcoords="offset points", ha="center", va="top", fontsize=8)
            ax.annotate("", xy=(hi+.4, 0), xytext=(lo-.4, 0),
                        xycoords=coord + offset(ax, -37), textcoords=coord + offset(ax, -37),
                        arrowprops=dict(arrowstyle="-", color="#52616e", lw=.6,
                                        shrinkA=0, shrinkB=0))


def offset(ax, points):
    from matplotlib.transforms import ScaledTranslation
    return ScaledTranslation(0, points/72, ax.figure.dpi_scale_trans)


def lines(ax, entries):
    for i, (name, color, marker, dash) in enumerate((
            ("SS-STM", "#1864a3", "o", "-"), ("Mutex", "#ba5b0f", "s", "--"))):
        vals = [v or [math.nan]*5 for v in entries[i*4:i*4+4]]
        y, lo, hi = ([v[j] for v in vals] for j in (2, 1, 3))
        ax.errorbar([1, 3, 5, 7], y, yerr=[[a-b for a, b in zip(y, lo)],
                                          [b-a for a, b in zip(y, hi)]],
                    label=name, color=color, marker=marker, markersize=3.6, markeredgewidth=.85,
                    linestyle=dash, lw=1.2, capsize=2, elinewidth=.85,
                    markerfacecolor="white" if i else color)
    ax.set_xticks([1, 3, 5, 7])
    ax.set_xlim(.5, 7.5)
    ax.set_xlabel("Workers", labelpad=1)


def draw(f, data, decision, layout, output):
    import matplotlib.pyplot as plt
    from matplotlib.ticker import FuncFormatter

    rows = panels(decision, layout, f)
    opts = layout.get("figures", {}).get(str(f), {})
    rotation = opts.get("rotation", 0 if f in (2, 4, 5) else 90)
    labels_pt = {1: 34, 2: 24, 3: 66, 4: 16, 5: 16, 6: 51, 7: 51}[f]
    box_height = opts.get("height_pt", 81 if f != 2 else 85)
    header_pt = 18 if f == 2 else 0
    panel_height = 20+box_height+labels_pt
    height = panel_height*len(rows)+header_pt+3
    fig = plt.figure(figsize=(WIDTH_MM/25.4, height/72), facecolor="white")
    left, right = .094, .994
    axes = []
    decisions = []
    for number, row in enumerate(rows):
        entries = [[data[f, app, e, p] for e, p in FIGURES[f]] for app in row]
        peak = max((v[3 if f == 2 else 4] for values in entries for v in values if v), default=0)
        axis = opts.get("axes", [None]*len(rows))[number]
        unit, factor, ticks = scale(peak or 1, axis)
        decisions.append(dict(apps=row, unit=unit, ticks=ticks))
        w = (right-left)/len(row)
        bottom = (height-header_pt-panel_height*number-box_height-17)/height
        for i, (app, values) in enumerate(zip(row, entries, strict=True)):
            ax = fig.add_axes([left+i*w, bottom, w-.015, box_height/height])
            axes.append(ax)
            title, labels = panel_labels(f, row, app, values, opts)
            ax.set_title(title, fontsize=9, pad=3, fontweight="medium")
            ax.set_axisbelow(True)
            ax.grid(axis="y", color="#dfe4e8", linewidth=.55)
            vals = [[x/factor for x in v] if v else None for v in values]
            if f == 2:
                lines(ax, vals)
            else:
                boxes(ax, f, vals, rotation, labels)
            ax.set_yticks(ticks)
            ax.set_ylim(0, ticks[-1])
            ax.yaxis.set_major_formatter(FuncFormatter(lambda x, _: f"{x:g}"))
            ax.tick_params(length=2.1, width=.6, pad=2, axis="both")
            if i:
                ax.tick_params(axis="y", labelleft=False)
            else:
                name = "Completion" if mode(f) == "task" else "Latency"
                ax.set_ylabel(f"{name} ({unit})", labelpad=3)
    if f == 2:
        handles, names = axes[0].get_legend_handles_labels()
        fig.legend(handles, names, loc=opts.get("legend", "upper center"), frameon=False,
                   ncols=2, borderaxespad=.15, columnspacing=2)
    fig.savefig(output, format="pdf", metadata={"CreationDate": None, "ModDate": None,
                                              "Title": f"STAMP / Figure {f}"})
    plt.close(fig)
    return decisions


def main():
    import matplotlib
    matplotlib.use("Agg")
    matplotlib.rcParams.update({"font.family": "DejaVu Sans", "font.size": 8,
                                "axes.linewidth": .65, "pdf.fonttype": 42,
                                "hatch.linewidth": .45, "figure.dpi": 100})
    cli = argparse.ArgumentParser()
    cli.add_argument("data", type=Path)
    cli.add_argument("output", type=Path)
    cli.add_argument("--layout", type=Path)
    args = cli.parse_args()
    data = table(args.data/"summary.csv")
    decision = json.loads((args.data/"decision.json").read_text())
    layout = json.loads(args.layout.read_text()) if args.layout else {}
    args.output.mkdir(parents=True, exist_ok=True)
    scales = {f: draw(f, data, decision, layout, args.output/f"figure{f}.pdf") for f in FIGURES}
    (args.output/"axes.json").write_text(json.dumps(scales, indent=2, ensure_ascii=False)+"\n")


if __name__ == "__main__":
    main()
