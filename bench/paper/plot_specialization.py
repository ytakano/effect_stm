"""Changes in pooled transaction latency relative to each STM's own Base."""
from decimal import Decimal, DecimalException, Inexact, localcontext
from typing import NamedTuple

from .schedule import APPS, FIGURES, NAMES
from .stats import require


INK, MUTED, LIGHT, BORDER = "#172f40", "#435d6d", "#cddae0", "#76909d"
BLUE, RED = "#135b84", "#943e18"
COLORS = {
    -20: ("white", "#99421e"), -10: (RED, "#f7dac9"), 0: ("#647784", "#f2f5f7"),
    10: (BLUE, "#cfe6f3"), 20: ("white", "#1d6795"),
}
HEADINGS = {"pf": "PF", "ro": "RO", "rw": "RW", "both": "RO+RW", "all": "All"}
COLUMNS = [(61, 246, "SS-STM", ("ss-pf", "ss-ro", "ss-rw", "ss-both", "ss-all")),
           (314, 167, "TL2", ("tl2-ro", "tl2-rw", "tl2-both"))]
PANELS = [("ss-all", "SS-STM   All"), ("tl2-both", "TL2   RO+RW")]


class Saving(NamedTuple):
    base: Decimal
    saved: int


def checked_median(row, key, inputs):
    _, app, engine, _ = key
    require((int(row["figure"]), row["app"], row["engine"], int(row["workers"])) == key
            and row["mode"] == "tx" and inputs[app] and row["input_sha256"] == inputs[app]
            and int(row["planned"]) == int(row["complete"]) == 36 and int(row["incomplete"]) == 0,
            f"wrong inputs or incomplete specialization study for {key}")
    stm, variant = engine.split("-")
    flags = (variant in ("pf", "all"), variant in ("ro", "both", "all"), variant in ("rw", "both", "all"))
    require(row["id"] == {"ss": "ss-stm-64", "tl2": "tl2-bounded-64"}[stm]
            and row["requested"] == "False" and int(row["groups"]) == 0
            and (row["pf"], row["ro"], row["rw"]) == tuple(map(str, flags)),
            f"wrong specialization settings for {key}")
    value = Decimal(row["median"])
    require(value.is_finite() and 0 < value < 2**64, f"invalid pooled median for {key}")
    if variant == "base":
        # The Base column has space for four digits and an optional half nanosecond.
        require(Decimal(".5") <= value < 10000 and value % Decimal(".5") == 0,
                f"unsupported Base label for {key}")
    return value


def savings(figure, rows, inputs):
    """Full coverage makes Base and target medians comparable on the same 36 repetitions."""
    figures = (6,) if figure == 6 else (6, 7)
    grid = {(f, a, e, p) for f in figures for a in APPS for e, p in FIGURES[f]}
    require({k for k in rows if k[0] in figures} == grid, "wrong specialization grid")
    result = {}
    try:
        medians = {k: checked_median(rows[k], k, inputs) for k in grid}
        with localcontext() as ctx:
            ctx.traps[Inexact] = True
            for (f, a, e, p), target in medians.items():
                # Use the same reference as the specialization contrast in comparisons.csv.
                base = medians[f, a, e.split("-")[0]+"-base", p]
                saved = base - target
                if (a, p, e) == ("kmeans", 1, "ss-both"):
                    require(saved == 11, "unexpected K-means RO+RW saving")
                elif (a, p, e) == ("kmeans", 1, "ss-all"):
                    require(saved == 21, "unexpected K-means All saving")
                else:
                    require(saved in COLORS, f"unsupported specialization saving for {a} {p} {e}")
                result[a, p, e] = Saving(base, int(saved))
    except (KeyError, DecimalException, TypeError) as exc:
        raise ValueError("missing or invalid specialization data") from exc
    differences = {(a, p) for a, p, e in result if e == "ss-all"
                   and result[a, p, e] != result[a, p, "ss-both"]}
    require(differences == ({("kmeans", 1)} if figure == 7 else set()),
            "unexpected difference between SS-STM All and RO+RW")
    return result


def signed(value):
    return f"{value:+}".replace("-", "−") if value else "0"


def base_label(value):
    return f"{value:.1f}".removesuffix(".0")


class Chart:
    def __init__(self, fig, width, height):
        self.width = width
        self.ax = fig.add_axes([0, 0, 1, 1], xlim=(0, width), ylim=(height, 0))
        self.ax.axis("off")

    def text(self, x, y, label, size=8.5, weight="normal", color=INK, ha="center", **kw):
        self.ax.text(x, y, label, ha=ha, va="center", fontsize=size, fontweight=weight, color=color, **kw)

    def rule(self, x, y, x2, y2, color=LIGHT, lw=.5, **kw):
        self.ax.plot([x, x2], [y, y2], lw=lw, c=color, solid_capstyle="butt", **kw)

    def block(self, x, y, w, h, color):
        from matplotlib.patches import Rectangle

        self.ax.add_patch(Rectangle((x, y), w, h, facecolor=color, edgecolor="none"))

    def mark(self, x, y, workers, color=INK):
        if workers == 1:
            self.ax.plot(x, y, ls="", marker="o", mfc="white", mec=color, ms=7.7, mew=1.18, zorder=5)
        else:
            self.ax.plot(x, y, ls="", marker="o", mfc=color, mec=color, ms=4.2, mew=.5, zorder=6)

    def check_labels(self, fig):
        fig.canvas.draw()
        renderer = fig.canvas.get_renderer()
        boxes = []
        for label in self.ax.texts:
            box = label.get_window_extent(renderer)
            require(fig.bbox.contains(box.x0, box.y0) and fig.bbox.contains(box.x1, box.y1)
                    and not any(box.overlaps(other) for other in boxes),
                    f"clipped or overlapping specialization label: {label.get_text()}")
            boxes.append(box)


def matrix(chart, values):
    text, rule, block = chart.text, chart.rule, chart.block
    step, base_width = 16.5, 47
    bottom = 39+len(APPS)*step
    text(2, 10, "7 workers", 9.1, "bold", ha="left")
    text(2, 29, "Application", 8.3, color=MUTED, ha="left")
    for x, w, title, _ in COLUMNS:
        text(x+w/2, 9, title, 9.5, "bold")
        rule(x, 18, x+w, 18, BORDER, .65)
    for i, a in enumerate(APPS):
        y = 39+(i+.5)*step
        text(2, y, NAMES[a], 8.75, "bold", ha="left")
        if i:
            rule(1, y-step/2, 60, y-step/2)
    for x, w, _, engines in COLUMNS:
        dx = (w-base_width)/len(engines)
        text(x+base_width/2, 29, "Base", 8.45, "bold", MUTED)
        for j, e in enumerate(engines):
            text(x+base_width+(j+.5)*dx, 29, HEADINGS[e.split("-")[1]], 8.3, "bold")
        for i, a in enumerate(APPS):
            y = 39+(i+.5)*step
            text(x+base_width/2, y, base_label(values[a, 7, engines[0]].base), 8.55, color=MUTED)
            if i:
                rule(x, y-step/2, x+base_width-1, y-step/2)
            for j, e in enumerate(engines):
                cx = x+base_width+(j+.5)*dx
                value = values[a, 7, e].saved
                fg, bg = COLORS[value]
                block(cx-dx/2+.55, y-step/2+.55, dx-1.1, step-1.1, bg)
                text(cx, y, signed(value), 8.8 if value else 8.05, "bold" if value else "normal", fg)
    for y in (38.8, bottom+.2):
        rule(1, y, chart.width-1, y, MUTED, .7)
    text(2, bottom+12, "Pooled median (ns)", 8.3, "bold", ha="left")
    text(109, bottom+12, "Base minus specialized", 8.3, color=MUTED, ha="left")
    for x, v, label in [(229, 10, "+ Shorter"), (310, 0, "0 Unchanged"), (405, -10, "− Longer")]:
        block(x, bottom+7, 11, 10, COLORS[v][1])
        text(x+15, bottom+12, label, 8.2, "bold", INK, ha="left")


def tone(value):
    return BLUE if value > 0 else RED if value < 0 else MUTED


def comparison(chart, values):
    text, rule, mark = chart.text, chart.rule, chart.mark
    step, top = 15.55, 63
    bottom = top+step*len(APPS)
    text(2, 9, "Median latency saved vs. Base (ns)", 9.1, "bold", ha="left")
    for x, workers, title in [(204, [1], "1 worker"), (285, [7], "7 workers"), (377, [1, 7], "Same change")]:
        for p in workers:
            mark(x, 9, p)
        text(x+9, 9, title, 8.4, ha="left")
    rule(1, 20, chart.width-1, 20, BORDER, .6)
    text(2, 50, "Application", 8.3, color=MUTED, ha="left")
    for i, a in enumerate(APPS):
        y = top+step*(i+.5)
        text(2, y, NAMES[a], 8.65, "bold", ha="left")
        if i%2 == 0:
            chart.block(1, y-step/2, chart.width-2, step, "#f4f7f9")
    for j, (key, title) in enumerate(PANELS):
        center = 184+207*j
        text(center-27, 32, title, 9.25, "bold")
        text(center-99, 50, "Base (1)", 8.1, "bold", MUTED)
        for tick in COLORS:
            x = center+3.16*tick
            text(x, 50, signed(tick), 8.25, "normal" if tick else "bold", MUTED if tick else INK)
            rule(x, top, x, bottom, LIGHT if tick else BORDER, .45 if tick else .8, zorder=2)
        if j:
            rule(center-126, 25, center-126, bottom, BORDER, .55)
        for i, a in enumerate(APPS):
            y = top+step*(i+.5)
            base, v1 = values[a, 1, key]
            v7 = values[a, 7, key].saved
            text(center-99, y, base_label(base), 8.5, color=MUTED)
            x1, x7 = center+3.16*v1, center+3.16*v7
            if v1 != v7:
                rule(x1, y, x7, y, "#738998", 1.2, zorder=4)
            mark(x1, y, 1, tone(v1))
            mark(x7, y, 7, tone(v7))
            if v1 > max(COLORS):
                require(x1-x7 > 30, "K-means label too close to seven-worker marker")
                text(x1-10, y, signed(v1), 8.1, "bold", BLUE, ha="right", zorder=6,
                     bbox=dict(facecolor="white", pad=.18, edgecolor="none"))
    for y in (top, bottom):
        rule(1, y, chart.width-1, y, MUTED, .7)


def draw_specialization(f, rows, inputs, output, width_mm):
    values = savings(f, rows, inputs)
    from matplotlib import pyplot as plt

    width = width_mm*72/25.4
    if f == 6:
        height = 39+16.5*len(APPS)+22
        title = "Specialization at 7 workers / pooled median latency saved in ns"
    else:
        height = 63+15.55*len(APPS)+2
        title = "Specialization at 1 vs. 7 workers / change in pooled median latency within each worker count"
    with plt.rc_context({"font.family": "DejaVu Sans", "font.size": 8.5, "pdf.fonttype": 42, "figure.dpi": 160}):
        fig = plt.figure(figsize=(width/72, height/72), facecolor="white")
        try:
            chart = Chart(fig, width, height)
            (matrix if f == 6 else comparison)(chart, values)
            chart.check_labels(fig)
            fig.savefig(output, format="pdf", metadata={"CreationDate": None, "ModDate": None, "Title": title})
        finally:
            plt.close(fig)
    return [dict(metric="pooled_median_saved", apps=list(APPS), unit="ns", ticks=list(COLORS),
                 workers=[7] if f == 6 else [1, 7])]
