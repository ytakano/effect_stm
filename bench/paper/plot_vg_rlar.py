"""Plot matched repetitions of the short K-means series."""
import argparse
import csv
import gzip
from itertools import product
import math
from pathlib import Path
from statistics import quantiles
from typing import NamedTuple

from . import vg_rlar as vg
from .stats import require

BACKENDS = {"ss": "SS-STM", "tl2": "TL2"}
MODES = {"tx": "取引時間", "task": "タスク完了時間"}
COLORS = {"legacy": "#647584", "rlar": "#b35413", "new": "#00716a"}
NAMES = {"legacy": "旧 VG", "rlar": "RLAR", "new": "新 VG"}
INK = "#192d3c"
NOTE = "#485f70"


class Contrast(NamedTuple):
    values: list[float]
    q1: float
    median: float
    q3: float
    faster: int


def paired(observations, comparisons):
    """Recompute all ratios from matched runs and verify the plotted intervals."""
    times = {}
    for row in observations:
        if row["phase"] != "measure" or row["status"] != "complete":
            continue
        k = row["engine"], int(row["workers"]), row["mode"], int(row["rep"])
        t = float(row["median"])
        require(k not in times and math.isfinite(t) and t > 0, "bad observation")
        times[k] = t
    require(len(times) == 32*24, "missing observations")
    rows = {}
    for row in comparisons:
        p, mode = int(row["workers"]), row["mode"]
        key = row["backend"], p, mode, row["variant"], row["reference"]
        require(key not in rows and int(row["ratio_pairs"]) == 24, "bad comparison")
        values = [times[row["reference"], p, mode, rep]/times[row["engine"], p, mode, rep]
                  for rep in range(1, 25)]
        quartiles = quantiles(values, n=4, method="inclusive")
        faster = sum(v > 1 for v in values)
        require(all(math.isclose(q, float(row[k]), rel_tol=1e-12) for k, q in zip(
                    ("ratio_q1", "ratio_median", "ratio_q3"), quartiles, strict=True))
                and faster == int(row["faster"]), "paired summary mismatch")
        rows[key] = Contrast(values, *quartiles, faster)
    require(len(rows) == 32, "missing comparisons")
    return rows


def contrast(rows, backend, workers, mode, variant, reference):
    engine = vg.condition((backend, workers, mode), reference)["engine"]
    return rows[backend, workers, mode, variant, engine]


def style(ax, values, bottom):
    from matplotlib.ticker import MaxNLocator, StrMethodFormatter
    low, high = min(1, min(values)), max(1, max(values))
    margin = max(.01, .065*(high-low))
    ax.set(xlim=(low-margin, high+margin), ylim=(bottom, -.75), yticks=[])
    ax.xaxis.set_major_locator(MaxNLocator(6, steps=[1, 2, 2.5, 5, 10]))
    ax.xaxis.set_major_formatter(StrMethodFormatter("{x:.2f}"))
    ax.tick_params(axis="x", colors=NOTE, length=0, pad=7, labelsize=10)
    ax.grid(axis="x", color="#e0e8ec", linewidth=.8)
    ax.set_axisbelow(True)
    ax.axvline(1, color="#516a7e", lw=1.15, ls=(0, (4, 3)))
    ax.spines[:].set_visible(False)


def interval(ax, c, y, color):
    ax.plot([c.q1, c.q3], [y, y], color=color, lw=4, solid_capstyle="round")
    ax.scatter(c.median, y, s=60, facecolor=color, edgecolor="white", lw=1, zorder=3)


def overview(fig, rows):
    fig.text(.035, .937, "セル別に版を持つ場合との時間比", size=18, weight="bold", color=INK)
    fig.text(.035, .884, "セル別 ÷ 各構成　　1 より右で短縮　　点は24組の中央値、線は四分位範囲",
             size=11, color=NOTE)
    for col, mode in enumerate(MODES):
        ax = fig.add_axes((.166+.47*col, .11, .269, .668))
        ax.set_title(MODES[mode], color=INK, fontsize=13, weight="bold", loc="left", pad=13)
        coords = ax.get_yaxis_transform()
        values = []
        for i, (backend, workers) in enumerate(product(BACKENDS, (1, 7))):
            y = i*3.7
            if i:
                ax.axhline(y-.85, color="#d8e3e8", lw=.85)
            if col == 0:
                ax.text(-.48, y+1, f"{BACKENDS[backend]}\n{workers} ワーカー", transform=coords,
                        ha="left", va="center", color=INK, size=11, weight="bold")
            for j, variant in enumerate(NAMES):
                c = contrast(rows, backend, workers, mode, variant, "off")
                values.extend((c.q1, c.q3))
                color = COLORS[variant]
                ax.text(-.04, y+j, NAMES[variant], transform=coords,
                        ha="right", va="center", size=10.5, color=color)
                interval(ax, c, y+j, color)
                ax.text(1.04, y+j, f"{c.median:.3f}", transform=coords,
                        ha="left", va="center", size=10.5, color=color)
        style(ax, values, 13.85)


def head_to_head(fig, rows):
    from matplotlib.transforms import blended_transform_factory
    fig.text(.035, .93, "RLAR と新 VG の直接比較", size=18, weight="bold", color=INK)
    fig.text(.035, .865, "時間比  RLAR ÷ 新 VG　　1 より右で新 VG が短縮　　拡大図の点は中央値、太線は四分位範囲",
             size=11, color=NOTE)
    full = fig.add_axes((.31, .126, .14, .617))
    detail = fig.add_axes((.495, .126, .31, .617))
    for x, name in ((.205, "方式"), (.267, "ワーカー数"), (.38, "全24組の時間比"),
                    (.65, "中央値と四分位範囲（拡大）"), (.857, "中央値"), (.947, "短縮した組")):
        fig.text(x, .776, name, ha="center", size=10.5, color=NOTE)
    values, bounds = [], []
    coords = blended_transform_factory(fig.transFigure, full.transData)
    for i, (mode, backend, workers) in enumerate(product(MODES, BACKENDS, (1, 7))):
        y = i + .8*(i//4)
        if i in (0, 4):
            fig.text(.035, y+1.5, MODES[mode], transform=coords, color=INK,
                     size=12, weight="bold", va="center")
        if i == 4:
            for ax in (full, detail):
                ax.axhline(y-.9, color="#c5d4de", lw=1)
        c = contrast(rows, backend, workers, mode, "new", "rlar")
        values.extend(c.values)
        bounds.extend((c.q1, c.q3))
        color = "#1e6089" if backend == "ss" else "#8e451d"
        for x, text in ((.205, BACKENDS[backend]), (.267, str(workers))):
            fig.text(x, y, text, transform=coords, color=color, ha="center", va="center", size=11)
        # Stagger all 24 pairs vertically without moving their ratios.
        full.scatter(c.values, [y+.024*((j*7) % 24 - 11.5) for j in range(24)],
                     s=13, color=color, edgecolor="none", alpha=.5, zorder=3)
        interval(detail, c, y, color)
        for x, text in ((.857, f"{c.median:.3f}"), (.947, f"{c.faster} / 24")):
            fig.text(x, y, text, transform=coords, size=11, ha="center", va="center", color=INK)
    style(full, values, 8.55)
    full.xaxis.get_major_locator().set_params(nbins=3)
    ticks = full.get_xticks()
    full.set_xlim(ticks[0], ticks[-1])
    style(detail, bounds, 8.55)
    low, high = detail.get_xlim()
    # Keep distinct tick labels at two decimal places even if all ratios tie.
    bins = min(8, max(2, round((high-low)*100)))
    detail.xaxis.get_major_locator().set_params(nbins=bins, steps=[1, 2, 5, 10])


def draw(out):
    vg.check(out)
    from matplotlib import pyplot as plt
    with gzip.open(out/"observations.csv.gz", "rt", newline="") as obs, \
            (out/"comparisons.csv").open(newline="") as comp:
        rows = paired(csv.DictReader(obs), csv.DictReader(comp))
    with plt.rc_context({"font.family": ["DejaVu Sans", "Noto Sans CJK JP"], "figure.dpi": 144}):
        for title, plot, height in (("comparison", overview, 6.4), ("rlar", head_to_head, 5.6)):
            fig = plt.figure(figsize=(11.8, height), facecolor="white")
            try:
                fig.text(.962, .935, "K-means  /  512点", size=12, ha="right", color=NOTE)
                plot(fig, rows)
                fig.savefig(out/(title+".png"))
            finally:
                plt.close(fig)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    draw(parser.parse_args().directory)
