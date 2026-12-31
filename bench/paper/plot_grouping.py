"""Figure 3: compare active version words and pooled median latency."""
from decimal import Decimal, InvalidOperation, ROUND_HALF_UP
from typing import NamedTuple

from .schedule import APPS, FIGURES, NAMES
from .stats import require

DIVIDER = 207


class Reduction(NamedTuple):
    app: str
    words: Decimal
    ss: Decimal
    tl2: Decimal


def reduction(before, after):
    return 100 * (before - after) / before


def app_reduction(app, rows):
    """Only full coverage makes the four pooled medians use the same repetitions."""
    base = rows[app, "ss"]
    cells, groups, covered = (int(base[k]) for k in ("cells", "groups", "covered"))
    require(cells > 0 and 0 <= 2*groups <= covered <= cells and (groups == 0) == (covered == 0),
            f"invalid version groups for {app}")
    reserved = 8*cells
    active = 8*(cells-covered+groups)
    words = reduction(Decimal(reserved), Decimal(active))
    medians = {}
    for engine, _ in FIGURES[3]:
        row = rows[app, engine]
        require(int(row["planned"]) == int(row["complete"]) == 36 and int(row["incomplete"]) == 0,
                f"incomplete version grouping study for {app} {engine}")
        require(row["input_sha256"] and row["input_sha256"] == base["input_sha256"],
                f"different inputs for {app} {engine}")
        enabled = engine in ("ss", "tl2")
        require(row["requested"] == str(enabled)
                and int(row["cells"]) == cells and int(row["reserved_bytes"]) == reserved
                and int(row["inferred_groups"]) == groups and int(row["inferred_cells"]) == covered
                and int(row["groups"]) == (groups if enabled else 0)
                and int(row["covered"]) == (covered if enabled else 0)
                and int(row["active_bytes"]) == (active if enabled else reserved),
                f"inconsistent version layout for {app} {engine}")
        # The stored fraction was computed in binary. Only use it as a cross-check.
        reported = Decimal(row["active_reduction"])
        require(reported.is_finite() and abs(100*reported - (words if enabled else 0)) < Decimal("1e-8"),
                f"inconsistent version reduction for {app} {engine}")
        median = Decimal(row["median"])
        require(median.is_finite() and median > 0, f"invalid median for {app} {engine}")
        medians[engine] = median
    ss = reduction(medians["ss-all"], medians["ss"])
    tl2 = reduction(medians["tl2-both"], medians["tl2"])
    require(groups or (ss == 0 and tl2 == 0), f"medians changed without eligible groups for {app}")
    return Reduction(app, words, ss, tl2)


def grouping_data(rows):
    require(set(rows) == {(a, e) for a in APPS for e, _ in FIGURES[3]}, "wrong version grouping grid")
    try:
        results = [app_reduction(app, rows) for app in APPS]
    except (InvalidOperation, KeyError, TypeError) as exc:
        raise ValueError("missing or invalid version grouping data") from exc
    selected = sorted((r for r in results if r.words), key=lambda r: r.words, reverse=True)
    require(selected, "no eligible version groups")
    apps = [r.app for r in selected]
    excluded = [r.app for r in results if not r.words]
    axes = [dict(metric=metric, apps=apps, no_groups=excluded, unit="%", ticks=ticks)
            for metric, ticks in (("active_version_words_reduction", [0, 25, 50]),
                                  ("median_latency_reduction", [-20, 0, 20, 40, 60]))]
    return selected, axes


def no_groups_note(apps):
    names = [NAMES[a] for a in apps]
    if not names:
        return ""
    subject = names[0] if len(names) == 1 else ", ".join(names[:-1]) + " and " + names[-1]
    pronoun = "Its" if len(names) == 1 else "Their"
    return (f"{subject} had no eligible groups. "
            f"{pronoun} pooled medians were unchanged for both STMs.")


def change_label(value):
    if not value:
        return "0"
    rounded = value.quantize(Decimal("0.1"), rounding=ROUND_HALF_UP)
    require(rounded != 0, "nonzero latency change below figure 3 display precision")
    return f"{rounded:+}".replace("-", "−")


def words_label(value):
    rounded = value.quantize(Decimal("0.01"), rounding=ROUND_HALF_UP)
    return str(rounded) if rounded else "<0.01"


def check_labels(fig, ax, bottom):
    """Fail before publishing if new data no longer fit the two columns."""
    fig.canvas.draw()
    renderer = fig.canvas.get_renderer()
    divider = ax.transData.transform((DIVIDER, 0))[0]
    bounds = []
    for label in ax.texts:
        box = label.get_window_extent(renderer)
        _, y = label.get_position()
        require(fig.bbox.contains(box.x0, box.y0) and fig.bbox.contains(box.x1, box.y1)
                and (y > bottom or box.x1 < divider or divider < box.x0)
                and not any(box.overlaps(other) for other in bounds),
                f"clipped or overlapping figure 3 label: {label.get_text()}")
        bounds.append(box)


def draw_grouping(rows, output, width_mm):
    from matplotlib import pyplot as plt

    selected, axes = grouping_data(rows)
    width = width_mm*72/25.4
    bottom = 33 + 38.2*len(selected)
    height = bottom + 32
    with plt.rc_context({"font.family": "DejaVu Sans", "pdf.fonttype": 42, "font.size": 8,
                         "figure.dpi": 155, "hatch.linewidth": .35, "axes.unicode_minus": True}):
        fig = plt.figure(figsize=(width/72, height/72), facecolor="white")
        try:
            ax = fig.add_axes((0, 0, 1, 1), xlim=(0, width), ylim=(height, 0))
            ax.axis("off")
            draw_bars(ax, width, bottom, selected, axes)
            check_labels(fig, ax, bottom)
            fig.savefig(output, format="pdf", metadata={
                "Title": "STAMP / Effect of version grouping / 7 workers",
                "CreationDate": None, "ModDate": None})
        finally:
            plt.close(fig)
    return axes


def draw_bars(ax, width, bottom, selected, axes):
    from matplotlib.patches import Rectangle

    ink, secondary, subtle = "#182d38", "#425762", "#d4dee2"
    ss, tl2 = "#185880", "#853a17"
    origin, center = 60, 324
    words_scale, latency_scale = 2.10, 2.04

    def text(x, y, label, align="left", size=8, weight="normal", color=ink, **kw):
        ax.text(x, y, label, ha=align, va="center", fontsize=size, fontweight=weight,
                color=color, **kw)

    def line(x, y, x1, y1, color=subtle, lw=.5, **kw):
        ax.plot([x, x1], [y, y1], lw=lw, color=color, **kw)

    text(3, 10, "App", weight="bold", size=8.35)
    text(122, 10, "Fewer active version words (%)", "center", 8.4, "bold")
    text(345, 10, "Reduction in median transaction latency (%)", "center", 8.6, "bold")
    text(3, 25, "7 workers", color=secondary)
    text(215, 25, "STM", color=secondary)
    for tick in axes[0]["ticks"]:
        x = origin + words_scale*tick
        text(x, 25, str(tick), "center", color=secondary)
        line(x, 33, x, bottom, secondary if not tick else subtle, .65 if not tick else .48, zorder=1)
    for tick in axes[1]["ticks"]:
        x = center + latency_scale*tick
        label = f"{tick:+}".replace("-", "−") if tick else "0"
        text(x, 25, label, "center", color=secondary)
        line(x, 33, x, bottom, secondary if not tick else subtle, .72 if not tick else .48, zorder=1)
    line(DIVIDER, 2, DIVIDER, bottom, subtle, .62)
    line(1, 33, width-1, 33, secondary, .65)
    line(1, bottom, width-1, bottom, secondary, .65)
    for i, result in enumerate(selected):
        y = 33 + (i+.5)*38.2
        if i:
            line(1, y-19.1, width-1, y-19.1, zorder=0)
        text(3, y, NAMES[result.app], weight="bold", size=8.6)
        dx = words_scale*float(result.words)
        require(origin+dx+3 < DIVIDER, f"version bar out of range for {result.app}")
        ax.add_patch(Rectangle((origin, y-4.15), dx, 8.3, facecolor="#637c8b", zorder=2))
        text(origin+dx+3, y, words_label(result.words), size=8.25)
        for j, change in enumerate((result.ss, result.tl2)):
            cy = y + (j-.5)*14.4
            color = tl2 if j else ss
            text(215, cy, "TL2" if j else "SS-STM", color=color)
            if change:
                dx = latency_scale*float(change)
                require(215 < center+dx < width, f"latency bar out of range for {result.app}")
                ax.add_patch(Rectangle((center, cy-3.9), dx, 7.8, facecolor="#efac75" if j else ss,
                                       edgecolor=color, lw=.5 if j else 0, hatch="////" if j else "",
                                       zorder=3))
                text(center+dx+(3.2 if change > 0 else -3.2), cy, change_label(change),
                     "left" if change > 0 else "right", 8.3, "bold", color,
                     bbox=dict(facecolor="white", edgecolor="none", pad=.22))
            else:
                ax.plot(center, cy, marker="s" if j else "o", ms=4.2, mfc="white", mec=color,
                        mew=1, zorder=4)
                text(center+5, cy, "0", color=color)
    text(3, bottom+10, "Changes are relative to the same STM without version grouping. "
         "Negative values indicate longer times.", color=secondary)
    note = no_groups_note(axes[0]["no_groups"])
    if note:
        text(3, bottom+23, note, color=secondary)
