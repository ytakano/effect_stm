"""Static plan and self-contained results for local search."""
from html import escape
from pathlib import Path
from posixpath import normpath, relpath

from ..overview import table
from ..records import BASE
from .matrix import CASES, STAGES, jobs
from .report import PHASES

HERE = BASE/"local"
PAGES = {Path("plan/local_search_evaluation.md"): "protocol", Path("plan/local_search_reuse.md"): "reuse", HERE/"radio.md": "radio",
         HERE/"routing.md": "routing", HERE/"harness.md": "harness"}

FIGURE = """<svg viewBox="0 0 350 205" role="img" aria-label="同じ色の無線局の更新と、2台の経路間での顧客の交換">
<g fill="none" stroke="#91acb4" stroke-width="1.8">
<path d="M12 63L64 15L118 64L64 113Z M12 63H118M64 15V113 M64 15H166L118 64L166 113H64 M166 15V113"/>
<path d="M193 30L245 15L282 48L338 30 M193 96L242 118L282 86L338 104" stroke-width="3"/>
<path d="M282 48V86" stroke="#f8be86" stroke-dasharray="4 4"/>
<path d="M276 74L282 81L288 74 M276 60L282 53L288 60" stroke="#f8be86"/>
</g>
<g fill="#a5c1c8"><circle cx="64" cy="15" r="7"/><circle cx="64" cy="113" r="7"/><circle cx="118" cy="64" r="7"/>
<circle cx="245" cy="15" r="6"/><circle cx="242" cy="118" r="6"/><circle cx="338" cy="30" r="6"/><circle cx="338" cy="104" r="6"/></g>
<g fill="#79e2c8"><circle cx="12" cy="63" r="10"/><circle cx="166" cy="15" r="10"/>
<rect x="186" y="23" width="14" height="14"/><circle cx="282" cy="48" r="8"/></g>
<g fill="#f8be86"><circle cx="166" cy="113" r="7"/><rect x="186" y="89" width="14" height="14"/><circle cx="282" cy="86" r="8"/></g>
<g font-family="sans-serif" font-size="13" text-anchor="middle" fill="white">
<text x="88" y="159">隣接しない局</text><text x="268" y="159">重複しない車両ペア</text>
<text x="88" y="182" fill="#84e4ca">2,048 局 / 期</text><text x="268" y="182" fill="#84e4ca">256 組 / 期</text>
</g></svg>"""


def page(label, title, intro, links, body):
    style = (BASE/"style.css").read_text()+"\n"+(HERE/"style.css").read_text()
    nav = "".join(f'<a href="{path}">{name}</a>' for path, name in links)
    return f"""<!doctype html>
<html lang="ja"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{escape(label)} ｜ 無線と配送の局所探索 · EffectSTM</title><style>{style}</style></head>
<body id="top"><header><div><div><span class="kicker">EFFECTSTM　/　局所探索　/　{label}</span>
<h1>{title}</h1><p>{intro}</p></div>{FIGURE}</div></header>
<nav aria-label="ページ内の移動"><div>{nav}</div></nav>
<main>{body}</main>
<footer><strong>EffectSTM</strong>　<a href="#top">先頭へ</a>　<a href="../bench/applications/local/README.md">実施・再集計手順</a>　<a href="application_results.html#flow">先行するグラフ更新の評価</a></footer>
</body></html>
"""


def markdown(source):
    from markdown_it import MarkdownIt
    md = MarkdownIt("commonmark", {"html": False}).enable("table")
    tokens = md.parse(source.read_text())
    for token in tokens:
        for part in token.children or []:
            if part.type == "link_open":
                href = part.attrGet("href")
                if href.startswith(("https:", "http:", "#")):
                    continue
                path, sep, fragment = href.partition("#")
                absolute = Path(normpath(str(source.parent/path)))
                if absolute in PAGES:
                    dest = "#"+PAGES[absolute]
                else:
                    dest = relpath(absolute, "docs")+sep+fragment
                part.attrSet("href", dest)
    body = md.renderer.render(tokens[3:], md.options, {})
    return body.replace("<table>", '<div class="scroll"><table>').replace("</table>", "</table></div>")


def plan(out):
    rows = [[PHASES[s], *[f"{len(jobs(case, s)):,}" for case in CASES],
             f"{sum(len(jobs(c,s)) for c in CASES):,}"] for s in STAGES]
    components = {"radio": "無線の干渉費用と局の分割", "routing": "配送の受付時間と顧客交換",
                  "harness": "計時、ワーカー分担と照合"}
    details = "".join(f'<details id="{name}"><summary>{components[name]}</summary>{markdown(src)}</details>'
                      for src, name in PAGES.items() if name in components)
    body = f"""<section id="inputs"><div class="cards">
<article><span class="tag">01　無線チャンネル割り当て</span><h3>近隣の再読を増やす</h3>
<p>同じ近隣局を読みながら、各チャンネルの干渉を採点する。別の色の局を更新する前に全員が同期する。</p>
<div class="stat">129 語<span>延べ最大 8,194 読取 / 1 語更新</span></div></article>
<article><span class="tag">02　配送経路の局所最適化</span><h3>参照する顧客を増やす</h3>
<p>2 台の間で顧客を交換し、帰庫までの到着時刻と遅延を再計算する。次のラウンドではペアを組み直す。</p>
<div class="stat">≤ 1,038 語<span>延べ最大 1,816 読取 / 10 語更新</span></div></article>
</div></section>
<section id="schedule"><h2>測定予定</h2>
<p>1 件は 1 つの入力・方式・並列度での 1 回の起動。事前の逐次検算は含めない。</p>
{table(["段階", "無線", "配送", "計"], rows)}
</section>
<section id="protocol" class="paper">{markdown(Path("plan/local_search_evaluation.md"))}</section>
<section id="reuse"><h2>追試　配送のワーカーを何ラウンド使うか</h2>
<p class="note">本測定とは別に、直接版を中心に予備 400 件、本番 1,200 件を設定した。</p>
{markdown(Path("plan/local_search_reuse.md"))}</section>
<section id="methods"><h2>実装の詳細</h2>{details}</section>"""
    links = [("#inputs", "2 つの負荷"), ("#schedule", "予定"), ("#protocol", "判定条件"), ("#reuse", "配送の追試"), ("#methods", "実装の詳細")]
    html = page("実験計画", "長い取引で、ひとつの解の<br>更新は速くなるか",
                "無線と配送の局所探索を使い、同じ判断と同じ最終状態を保ちながら、読み取りの多い更新を 7 コアまで分担する。", links, body)
    out.mkdir(parents=True, exist_ok=True)
    (out/"local_search_evaluation.html").write_text(html)


def overview(prefix, out):
    from . import results
    series, env, build, stages, inventory = results.collect(prefix)
    html = results.render(prefix, series, env, build, stages, inventory)
    out.mkdir(parents=True, exist_ok=True)
    (out/"local_search_results.html").write_text(html)
