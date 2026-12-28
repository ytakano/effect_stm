"""Static, accessible summaries. Each mark also has a numeric table in the report."""
from html import escape
import math

from ..records import require
from . import stats
from .tables import NAMES


OUTCOME = {"pass": "合格", "reject": "見送り", "hold": "保留"}
CANDIDATES = {"reread": "セル別での再読", "index": "版共有での索引"}


def fmt(value, places=3):
    if value is None:
        return "—"
    if abs(value) >= 1000:
        return f"{value:,.0f}"
    if value != 0 and abs(value) < .001:
        return f"{value:.3g}"
    return f"{value:,.{places}f}"


def ci(row, field, factor=1):
    def item(k):
        value = row[field+"_"+k]
        if value is None:
            return "—"
        # Keep a near miss visibly distinct from an inclusive threshold.
        scaled = value*factor
        for _, threshold in stats.GUARDS.values():
            boundary = threshold*factor
            if scaled != boundary and fmt(scaled) == fmt(boundary):
                for places in range(4, 10):
                    if fmt(scaled, places) != fmt(boundary, places):
                        return fmt(scaled, places)
                return str(scaled)
        return fmt(scaled)
    return f'{item("median")} [{item("low")} – {item("high")}]'


def badge(decision):
    return f'<span class="badge {decision}">{OUTCOME[decision]}</span>'


def name(row):
    return "Labyrinth " + ("セル別" if row["method"] == "ss" else "版共有")


def legend(items):
    return '<div class="legend">' + "".join(
        f'<span><i class="swatch" style="background:{colour}"></i>{escape(title)}</span>'
        for colour, title in items) + '</div>'


def forest(major, precision):
    """Use a common log scale, so reciprocal time ratios have equal visual weight."""
    joined = [(d, precision[d["app"], d["input"], d["method"]]) for d in major]
    points = [v for pair in joined for item in pair for v in (item["speed_low"], item["speed_high"])
              if v is not None]
    low = math.log(min([.94, *points])) - .04
    high = math.log(max([1.1, *points])) + .06

    def pos(x):
        return f"{100*(math.log(x)-low)/(high-low):.4f}%"

    def mark(row, y, colour, width):
        if row["speed_low"] is None:
            return ""
        a, b, c = [pos(row["speed_"+k]) for k in ("low", "median", "high")]
        return (f'<line x1="{a}" x2="{c}" y1="{y}" y2="{y}" stroke="{colour}" '
                f'stroke-width="{width}" stroke-linecap="round"/>'
                f'<circle cx="{b}" cy="{y}" r="{width+1}" fill="{colour}" stroke="white" stroke-width="1"/>')

    scale = [1]
    for tick in (.94, 1.1, 1.2, .5, .75, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10):
        line = math.log(tick)
        if (.08 < (line-low)/(high-low) < .92 and
                all(abs(math.log(t)-line) >= .17*(high-low) for t in scale)):
            scale.append(tick)
    ticks = "".join(f'<span style="left:{pos(t)}">{t:g}倍</span>' for t in sorted(scale))
    plots = []
    for d, aa in joined:
        title = name(d)
        label = escape(f'{title}　A/A {ci(aa, "speed")}　A/B {ci(d, "speed")}')
        series = ("再読" if d["comparison"] == "reread" else "索引")
        precise = "精度合格" if d["accurate"] == "True" else "精度不足"
        plots.append(f"""<div class="study-row">
          <div class="series"><b>{title}</b><small>{series}　{precise}</small></div>
          <svg role="img" aria-label="{label}"><title>{label}</title>
          <line x1="0" x2="100%" y1="50%" y2="50%" class="line"/>
          <line x1="{pos(1)}" x2="{pos(1)}" y1="0" y2="100%" stroke="#77909a"/>
          <line x1="{pos(1.05)}" x2="{pos(1.05)}" y1="0" y2="100%" stroke="#a43c28" stroke-dasharray="3 2"/>
          {mark(aa, '27%', '#68829a', 3)}{mark(d, '72%', '#00695d', 5)}</svg>
          <div class="result"><strong>{fmt(d["speed_median"])} 倍</strong>
          <small>[{fmt(d["speed_low"])} – {fmt(d["speed_high"])}]</small></div>
          {badge(d["decision"])}</div>""")
    key = legend([("#68829a", "上段　現行同士 A/A"), ("#00695d", "下段　候補との比較 A/B"),
                  ("#a43c28", "破線　主比較の下限 1.05倍")])
    return f"""<figure class="panel forest"><figcaption>主比較の速度比と中央値の信頼区間</figcaption>
      {key}<div class="study-row"><div class="scale" aria-hidden="true">{ticks}</div></div>
      {''.join(plots)}
      <p class="muted">全て7人、右ほど高速。横軸は対数目盛。点は中央値、線は両側95%以上の区間。
      判定には A/A の精度、p99、STAMP の成功割合と試行上限、診断での適用確認も含む。</p></figure>"""


def comparisons(decisions):
    """Summarize every STAMP condition in place, with the numeric intervals in the explorer."""
    by_key = {(r["comparison"], *stats.identity(r)): r for r in decisions
              if r["comparison"] in CANDIDATES and r["suite"] == "stamp"}
    require(len(by_key) == 2*len(stats.STAMP), "missing STAMP comparisons")
    marks = {"pass": "○", "hold": "△", "reject": "×"}
    header = ''.join(f'<th scope="col">{n}人</th>' for n in (1, 3, 5, 7))
    rows = []
    for app in ("vacation", "intruder", "labyrinth", "kmeans"):
        for engine in ("ss", "ss-grouped"):
            if ("stamp", app, 0, engine, 1) not in stats.STAMP:
                continue
            for variant in (0, 1):
                cells = []
                for candidate in CANDIDATES:
                    for n in (1, 3, 5, 7):
                        d = by_key[candidate, "stamp", app, variant, engine, n]
                        state = d["decision"]
                        label = f'{OUTCOME[state]}　速度比 {ci(d, "speed")}　p99 比 {ci(d, "p99")}'
                        mark = ("★" if d["role"] == "primary" else "") + marks[state]
                        cells.append(f'<td class="cell-{state}" title="{escape(label)}">'
                                     f'<span>{mark} {fmt(d["speed_median"])}</span>'
                                     f'<small>{fmt(d["p99_median"])}</small></td>')
                rows.append(f'<tr><th scope="row">{NAMES[app]}　{NAMES[engine]}　{variant}</th>'
                            f'{"".join(cells)}</tr>')
    return f"""<h3>48条件の処理率と遅延</h3>
    <p>各枠は上段が速度比、下段が p99 比。★ は主比較。記号は成功割合や試行上限も含む条件の判定で、
    ○ 合格、△ 保留、× 見送り。下の表で各指標の区間を確認できる。</p>
    <div class="scroll matrix" role="region" aria-label="全条件の速度比と p99 比" tabindex="0"><table>
    <thead><tr><th rowspan="2">アプリ・方式・入力</th>
    <th colspan="4" scope="colgroup">再読案</th><th colspan="4" scope="colgroup">索引案</th></tr>
    <tr>{header}{header}</tr></thead><tbody>{''.join(rows)}</tbody></table></div>"""


def distribution(group):
    """Show all successful paths using common bin edges, including the unoccupied tail."""
    series = []
    for row in group:
        counts = [row[f"m{m}"] for m in range(217)]
        bins = [sum(counts[i:i+8]) for i in range(0, 216, 8)] + [counts[-1]]
        require(sum(bins) == row["successful"], "unaccounted reserve paths")
        series.append((row, bins))
    top = max(max(b) for _, b in series)
    plots = []
    for r, bins in series:
        title = "再読・セル別" if r["engine"] == "ss" else "索引・版共有"
        parts = []
        for i, number in enumerate(bins):
            height = 112*number/top
            desc = f'{i*8}〜{min(216, i*8+7)}語で{number}経路'
            parts.append(f'<rect x="{35+i*15}" y="{137-height:.2f}" width="13" height="{height:.2f}" rx="1" '
                         f'fill="#146f65"><title>{desc}</title></rect>')
        ticks = "".join(f'<text x="{35+n*15}" y="157" text-anchor="middle">{n*8}</text>'
                        for n in (0, 4, 8, 12, 16, 20, 24, 27))
        description = f'成功{r["successful"]}件、{r["min_m"]}〜{r["max_m"]}語、中央値{r["median_m"]:g}語'
        plots.append(f"""<article><h3>{title}</h3><p>{description}</p>
            <svg viewBox="0 0 460 167" role="img" aria-label="{description}">
            <text x="28" y="29" text-anchor="end">{top}</text><text x="28" y="141" text-anchor="end">0</text>
            <path d="M33 25 H454 M33 137 H454" class="line"/>
            {''.join(parts)}{ticks}</svg></article>""")
    return f"""<figure><figcaption>成功した予約が触れた格子語数 m</figcaption>
       <div class="distribution">{''.join(plots)}</div>
       <p class="muted">Labyrinth 入力1、7人。各候補の別実行1周。縦軸は経路数、横軸は格子語数で、
       0〜7語から8語刻み、最後の棒は216語。左右で同じ目盛を使う。</p></figure>"""
