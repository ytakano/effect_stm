"""Compare pooled transaction times and median task completion times at seven workers."""
from fractions import Fraction

from .schedule import APPS, NAMES, mode
from .stats import require

BASELINES = {"mutex": "Mutex", "tl2": "TL2", "dctl": "DCTL", "dcotl": "DCOTL"}
METRICS = ("p50", "Mean", "p99", "Task")
EXAMPLES = {("genome", "mutex"), ("kmeans", "mutex"), ("ssca2", "dcotl")}
INK, BLUE, ORANGE = "#102A3B", "#12659B", "#A74609"


def timings(rows, app, engine, digest):
    tx, task = (rows[f, app, engine, 7] for f in (1, 2))
    for f, row in enumerate((tx, task), 1):
        key = f, app, engine, 7
        require((int(row["figure"]), row["app"], row["engine"], int(row["workers"])) == key
                and row["mode"] == mode(f), f"wrong timing condition {key}")
        require(int(row["complete"]) == int(row["planned"]) == 36 and int(row["incomplete"]) == 0,
                f"incomplete timing study {key}")
        require(digest and row["input_sha256"] == digest, f"different inputs {key}")
    n = int(tx["n"])
    require(n > 0 and int(task["n"]) == 36, f"invalid sample count for {app} {engine}")
    values = (Fraction(tx["median"]), Fraction(int(tx["sum"]), n),
              Fraction(tx["p99"]), Fraction(task["median"]))
    require(min(values) > 0 and values[0] <= values[2], f"invalid times for {app} {engine}")
    return values


def comparisons(rows):
    """Return -1 for shorter SS-STM times, +1 for shorter baseline times, 0 for ties."""
    result = {}
    try:
        for app in APPS:
            digest = rows[1, app, "ss", 7]["input_sha256"]
            ss = timings(rows, app, "ss", digest)
            for engine in BASELINES:
                baseline = timings(rows, app, engine, digest)
                result[app, engine] = tuple((s > b) - (s < b) for s, b in zip(ss, baseline, strict=True))
    except (KeyError, TypeError, ZeroDivisionError) as exc:
        raise ValueError("missing or invalid timing data") from exc
    return result


def draw_ordering(results, output, width_mm):
    import matplotlib.pyplot as plt

    width, height = width_mm*72/25.4, 234
    fig = plt.figure(figsize=(width/72, height/72), facecolor="white")
    try:
        ax = fig.add_axes([0, 0, 1, 1], xlim=(0, width), ylim=(height, 0))
        draw_grid(ax, results, width)
        fig.savefig(output, format="pdf", metadata={"CreationDate": None, "ModDate": None,
                                                  "Title": "STAMP / Time ordering / 7 workers"})
    finally:
        plt.close(fig)


def draw_grid(ax, results, width):
    from matplotlib.patches import Rectangle

    ax.set_axis_off()

    def label(x, y, text, size=8.4, *, center=False, bold=False):
        ax.text(x, y, text, ha="center" if center else "left", va="center", color=INK,
                fontsize=size, fontweight="bold" if bold else "normal")

    def mark(x, y, order, size=5.6):
        if order == 0:
            label(x, y, "=", 10, center=True, bold=True)
        else:
            ax.plot(x, y, linestyle="none", marker="o" if order < 0 else "s", ms=size,
                    mfc=BLUE if order < 0 else "white", mec=BLUE if order < 0 else ORANGE, mew=.85)

    def rule(x1, x2, y, weight, color=INK):
        ax.plot([x1, x2], [y, y], color=color, lw=weight, solid_capstyle="butt")

    for x, order, text in ((65, -1, "SS-STM shorter"), (191, 1, "Baseline shorter"), (314, 0, "Equal")):
        mark(x, 9, order, 5.5)
        label(x+8 if order else x+9, 9, text)
    ax.add_patch(Rectangle((382, 2), 17, 14, facecolor="#DFE6EA"))
    label(403, 9, "Task median")

    rule(3, width-3, 61, .7)
    for j, app in enumerate(APPS):
        y = 72+21*j
        label(3, y, NAMES[app], 8.6, bold=any(a == app for a, _ in EXAMPLES))
        last = j == len(APPS)-1
        rule(3, width-3, y+10.5, .65 if last else .35, INK if last else "#BFCCD3")

    block = (width-64)/len(BASELINES)
    unit = (block-6)/len(METRICS)
    for h, (engine, name) in enumerate(BASELINES.items()):
        left = 64+h*block
        label(left+block/2, 33, f"vs {name}", 9, center=True, bold=True)
        rule(left+3, left+block-3, 42, .65)
        xs = [left+3+(i+.5)*unit for i in range(len(METRICS))]
        ax.add_patch(Rectangle((xs[-1]-unit/2, 44), unit, 185, facecolor="#E6EDF1"))
        for x, metric in zip(xs, METRICS, strict=True):
            label(x, 52, metric, 7.9, center=True, bold=metric == "Task")
        for j, app in enumerate(APPS):
            y = 72+21*j
            if (app, engine) in EXAMPLES:
                ax.add_patch(Rectangle((left+3.5, y-9.1), block-7, 18.2, facecolor="none",
                                       edgecolor=INK, lw=.85))
            for x, order in zip(xs, results[app, engine], strict=True):
                mark(x, y, order)
