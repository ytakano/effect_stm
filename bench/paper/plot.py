"""Draw the numbered figures and the additional publication comparison."""
import argparse
import csv
import json
import math
from pathlib import Path
from tempfile import TemporaryDirectory

from .schedule import APPS, FIGURES, NAMES, mode
from .stats import require


WIDTH_MM = 170
UNITS = {"ns": 1, "µs": 1000, "ms": 10**6, "s": 10**9}
BLUE, ORANGE, GRAY, GREEN = "#89bce9", "#f9bb79", "#d1d7dc", "#abcfa5"
INK, OUTLINE = "#364850", "#1a2228"
PAPER_STYLE = {"font.family": "DejaVu Sans", "font.size": 8, "axes.linewidth": .65,
               "pdf.fonttype": 42, "hatch.linewidth": .45, "figure.dpi": 100}
LABELS = {
    1: "GL TL2 NOrec DCTL DCOTL 2PLSF MV SS Mutex".split(),
    3: ["SS-STM", "SS-STM w/o VG", "TL2", "TL2 w/o VG"],
    4: ["Direct", "Single", "Multi"],
    5: ["Direct", "Single", "Multi"],
    6: "Base PF RO RW RO+RW All Base RO RW RO+RW".split(),
    7: "Base RO+RW All Base RO+RW".split(),
}


class Summary(dict):
    """Keep the box lookup and the extra data used by the optional publication views."""

    def __init__(self, observations=None):
        super().__init__()
        self.observations = observations
        self.runs = {}
        self.grouping = {}
        self.delegation = {4: {}, 5: {}}
        self.specialization = {}
        self.ordering = None


def table(path):
    with path.open(newline="") as src:
        return read_summary(csv.DictReader(src), path.with_name("observations.csv.gz"))


def publication_data(selected):
    """Use the same source for the boxes, pilot axes and paired task observations."""
    from .plot_ordering import comparisons

    rows = (selected.main[f, a, e, p] for f, cases in FIGURES.items()
            for a in APPS for e, p in cases)
    tasks = [r for r in selected.observations if r["figure"] == "5" and r["phase"] == "study"]
    data = read_summary(rows, tasks)
    # Figure 2 plots two engines. The discussion compares all five.
    data.ordering = comparisons(selected.main)
    return data, selected.decision


def read_summary(rows, observations):
    data = Summary(observations)
    for r in rows:
        f, p = int(r["figure"]), int(r["workers"])
        k = f, r["app"], r["engine"], p
        require(k not in data and r["mode"] == mode(f), "duplicate or wrong timing mode")
        complete = int(r["complete"])
        if f == 1 and "planned" in r:
            planned = int(r["planned"])
            require(0 <= complete <= planned and planned > 0, "invalid completion counts")
            data.runs[r["app"], r["engine"]] = complete, planned
        if f == 3:
            # Keep the original decimal medians and version layout for the optional comparison.
            data.grouping[r["app"], r["engine"]] = r
        if f in data.delegation:
            data.delegation[f][r["app"], r["engine"]] = r
        if f in (6, 7):
            data.specialization[k] = r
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


def intervals(target, *, tolerance=0):
    """Minimize the covering limit, breaking ties in favor of four intervals."""
    require(math.isfinite(target) and target > 0, "invalid axis target")
    exponent = math.floor(math.log10(target))
    options = []
    for power in range(exponent-2, exponent+1):
        for step in (1, 2, 2.5, 5, 10):
            delta = step * 10**power
            for n in (3, 4, 5):
                if delta*n >= target - tolerance:
                    options.append((delta*n, abs(n-4), n, delta))
    _, _, n, delta = min(options)
    return n, delta


def scale(peak, settings=None):
    """Choose 4..6 labeled ticks and an upper limit near 110% of the peak."""
    require(peak > 0, "no visible values in this row")
    settings = settings or {}
    unit = settings.get("unit", next((unit for unit, value in reversed(UNITS.items())
                                      if peak >= value), "ns"))
    factor = UNITS[unit]
    n, delta = intervals(1.1*peak/factor, tolerance=1e-12)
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


def focus_axes(rows, decision, limits=None):
    """Figure 1 uses a separate ns axis for each app in reading order."""
    if limits is None:
        limits = {}
    require(isinstance(limits, dict)
            and all(app in APPS and type(value) in (int, float) for app, value in limits.items()),
            "focus_limits_ns must map known apps to numeric axis limits")
    medians = decision["panels"]["tx"]["medians"]
    axes = []
    for row in rows:
        for app in row:
            n, step = intervals(limits.get(app, 2*medians[app]))
            axes.append(dict(apps=[app], unit="ns", ticks=[i*step for i in range(n+1)]))
    return axes


def completion_axes(rows, data):
    """Cover both engines' error bars independently for each Figure 2 panel."""
    axes = []
    for row in rows:
        for app in row:
            entries = (data[2, app, e, p] for e, p in FIGURES[2])
            peak = max((v[3] for v in entries if v), default=0)
            unit, _, ticks = scale(peak or 1, {"unit": "ms"})
            axes.append(dict(apps=[app], unit=unit, ticks=ticks))
    return axes


def focus_boxes(ax, entries, top):
    for i, values in enumerate(entries):
        if values is None:
            ax.text(i, .04*top, "NA", ha="center", va="bottom", rotation=90, color=INK)
            continue
        median = values[2]
        if median > top:
            ax.plot(i, .92*top, marker="^", ms=4.35, mew=.65, color=INK, clip_on=False)
            ax.text(i, .85*top, str(median).removesuffix(".0"), va="top", ha="center",
                    rotation=90, fontsize=8, color=INK)
            continue
        # Keep the original quartiles and whiskers. The axes clip the artists.
        color, hatch = style(1, i)
        stat = dict(zip(("whislo", "q1", "med", "q3", "whishi"), values, strict=True))
        ax.bxp([stat], positions=[i], widths=.63, showfliers=False, manage_ticks=False,
               patch_artist=True, boxprops=dict(facecolor=color, edgecolor=OUTLINE,
                                               linewidth=.65, hatch=hatch),
               capprops=dict(color=OUTLINE, linewidth=.65),
               whiskerprops=dict(color=OUTLINE, linewidth=.65),
               medianprops=dict(color="black", linewidth=1.12))
        if max(stat["q3"], stat["whishi"]) > top:
            ax.plot(i, top, marker="^", ms=4.55, mfc="white", mec=OUTLINE, mew=.8,
                    clip_on=False, zorder=5)


def focus_footer(runs):
    prefix = f"{FIGURES[1][0][1]} workers     ·     "
    missing = []
    for app in APPS:
        for (engine, _), label in zip(FIGURES[1], LABELS[1], strict=True):
            done, planned = runs[app, engine]
            if done < planned:
                missing.append((app, label, done))
    plans = {planned for _, planned in runs.values()}
    # Keep the footer to one line even when many cases fail to finish.
    if len(plans) == 1 and len(missing) in (1, 2) and len({a for a, _, _ in missing}) == 1:
        planned, = plans
        app, label, done = missing[0]
        text = f"{NAMES[app]} completed {done}/{planned} runs for {label}"
        if len(missing) == 2:
            _, label, done = missing[1]
            text += f" and {done}/{planned} for {label}"
        return prefix + text + f". All other cases completed {planned}/{planned}."
    total = sum(planned for _, planned in runs.values())
    return prefix + f"{sum(done for done, _ in runs.values())}/{total} planned runs completed."


def draw_focus(f, data, rows, decision, opts, output):
    import matplotlib.pyplot as plt
    from matplotlib.lines import Line2D
    from matplotlib.ticker import FuncFormatter

    axes = (focus_axes(rows, decision, opts.get("focus_limits_ns")) if f == 1
            else completion_axes(rows, data))
    width, height = WIDTH_MM*72/25.4, 531 if f == 1 else 512
    left, right, gap, h = 30, 5, 32, 77
    w = (width-left-right-gap)/2
    with plt.rc_context(PAPER_STYLE | {"figure.dpi": 160, "xtick.color": "#252d35",
                                       "ytick.color": "#252d35"}):
        fig = plt.figure(figsize=(width/72, height/72), facecolor="white")
        for k, axis in enumerate(axes):
            app, = axis["apps"]
            ticks = axis["ticks"]
            row, col = divmod(k, 2)
            bottom = (height-35-row*124-h)/height
            ax = fig.add_axes([(left+col*(w+gap))/width, bottom, w/width, h/height])
            ax.set_title(NAMES[app], fontsize=9.2, pad=5, fontweight="medium")
            ax.set_axisbelow(True)
            ax.grid(axis="y", color="#dce3e7", lw=.52)
            entries = [data[f, app, e, p] for e, p in FIGURES[f]]
            if f == 1:
                focus_boxes(ax, entries, ticks[-1])
                ax.set_xlim(-.58, len(FIGURES[1])-.42)
                ax.set_xticks(range(len(FIGURES[1])), LABELS[1], rotation=55, ha="right",
                              rotation_mode="anchor")
            else:
                factor = UNITS[axis["unit"]]
                lines(ax, [[x/factor for x in v] if v else None for v in entries])
                ax.yaxis.set_major_formatter(FuncFormatter(lambda x, _: f"{x:g}"))
            ax.set_yticks(ticks)
            ax.set_ylim(0, ticks[-1])
            ax.tick_params(axis="both", length=2.2, pad=2, width=.6)
        if f == 1:
            label = "Latency (ns)"
            title = f"STAMP / Figure 1 / Fast group / {FIGURES[1][0][1]} workers"
            handles = [
                Line2D([], [], linestyle="None", marker="^", ms=4.7, color=INK,
                       label="Median above axis (value in ns)"),
                Line2D([], [], linestyle="None", marker="^", ms=4.6, mew=.8, mec=OUTLINE,
                       mfc="white", label="Box or whisker continues above axis"),
            ]
        else:
            label, title = "Completion time (ms)", "STAMP / Figure 2"
            handles, _ = fig.axes[0].get_legend_handles_labels()
        fig.text(left/width, 1-7.4/height, label, fontweight="bold", ha="left",
                 va="center", fontsize=9, color=OUTLINE)
        fig.legend(handles=handles, loc="center right", bbox_to_anchor=(1-right/width, 1-7.4/height),
                   frameon=False, fontsize=8, handletextpad=.3, handlelength=.8 if f == 1 else 2, ncol=2,
                   borderaxespad=0, borderpad=0, columnspacing=1.55)
        fig.add_artist(Line2D([left/width, 1-right/width], [1-15/height]*2, transform=fig.transFigure,
                              lw=.6, color="#bccbd2"))
        if f == 1 and (runs := getattr(data, "runs", None)):
            fig.text(left/width, 6.5/height, focus_footer(runs), fontsize=8, color=INK,
                     ha="left", va="center")
        fig.savefig(output, format="pdf", metadata={"CreationDate": None, "ModDate": None,
                    "Title": title})
        plt.close(fig)
    return axes


def draw(f, data, decision, layout, output):
    opts = layout.get("figures", {}).get(str(f), {})
    if (f == 1 and opts.get("focus") is True) or (f == 2 and opts.get("match_figure1") is True):
        return draw_focus(f, data, panels(decision, layout, 1), decision, opts, output)
    rows = panels(decision, layout, f)
    if f == 3 and opts.get("version_grouping") is True:
        from .plot_grouping import draw_grouping
        return draw_grouping(data.grouping, output, WIDTH_MM)
    if f in (4, 5) and opts.get("delegation") is True:
        from .plot_delegation import draw_delegation
        return draw_delegation(f, data.delegation[f], decision.get("inputs", {}), data.observations,
                               output, WIDTH_MM)
    if f in (6, 7) and opts.get("specialization") is True:
        from .plot_specialization import draw_specialization
        return draw_specialization(f, data.specialization, decision.get("inputs", {}), output, WIDTH_MM)

    import matplotlib.pyplot as plt
    from matplotlib.ticker import FuncFormatter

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


def render_all(data, decision, layout, output):
    output.mkdir(parents=True, exist_ok=True)
    # A failed axis or label check must not leave a partially updated figure set.
    with TemporaryDirectory(dir=output) as directory:
        tmp = Path(directory)
        scales = {f: draw(f, data, decision, layout, tmp/f"figure{f}.pdf") for f in FIGURES}
        if data.ordering is not None:
            from .plot_ordering import draw_ordering
            draw_ordering(data.ordering, tmp/"ordering.pdf", WIDTH_MM)
        (tmp/"axes.json").write_text(json.dumps(scales, indent=2, ensure_ascii=False)+"\n")
        for path in tmp.iterdir():
            path.replace(output/path.name)


def main():
    import matplotlib
    matplotlib.use("Agg")
    matplotlib.rcParams.update(PAPER_STYLE)
    cli = argparse.ArgumentParser()
    cli.add_argument("data", type=Path)
    cli.add_argument("output", type=Path)
    cli.add_argument("--layout", type=Path)
    cli.add_argument("--publication", action="store_true",
                     help="read the selected comparisons under the publication data root")
    args = cli.parse_args()
    if args.publication:
        from .publication import checked
        data, decision = publication_data(checked(args.data))
    else:
        require(not (args.data.parent/"selection.csv").exists(), "use --publication on the data root")
        data = table(args.data/"summary.csv")
        decision = json.loads((args.data/"decision.json").read_text())
    layout = json.loads(args.layout.read_text()) if args.layout else {}
    render_all(data, decision, layout, args.output)


if __name__ == "__main__":
    main()
