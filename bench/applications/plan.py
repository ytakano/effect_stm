"""Render the four experiment plans as one offline Japanese document."""
from html import escape
from pathlib import Path
import re

from markdown_it import MarkdownIt

from .matrix import schedule
from .records import BASE

SOURCES = {
    "application_evaluation.md": ("common", "共通の手順と完了条件"),
    "honeycomb_evaluation.md": ("mesh", "Honeycomb の辺反転とメッシュ改善"),
    "stochastic_graph_rewriting.md": ("rules", "確率モデルと依存順の仕様"),
    "stochastic_graph_rewriting_evaluation.md": ("graph", "軌道と外部シミュレータの比較"),
}


def source(filename, ident, title):
    text = (Path("plan") / filename).read_text()
    # An ordered list remains legible offline and in print.
    text = re.sub(r"```mermaid\n(.*?)```", lambda m: "\n".join(
        f"{i}. {s}" for i, s in enumerate(re.findall(r"\[(.+?)\]", m[1]), 1)), text, flags=re.S)
    md = MarkdownIt("commonmark", {"html": False}).enable("table")
    tokens = md.parse(text)
    for token in tokens:
        for item in token.children or []:
            if item.type == "link_open":
                href = item.attrGet("href")
                path = href.partition("#")[0] or filename
                if path in SOURCES:
                    item.attrSet("href", "#" + SOURCES[path][0])
                elif not path.startswith(("http:", "https:", "../")) and not path.endswith(".html"):
                    item.attrSet("href", "../plan/" + href)
    html = md.renderer.render(tokens[3:], md.options, {})
    html = html.replace("<table>", '<div class="scroll"><table>').replace("</table>", "</table></div>")
    return f'<details id="{ident}"><summary>{escape(title)}</summary>{html}</details>'


def render():
    sections = "".join(source(name, *values) for name, values in SOURCES.items())
    sizes = "".join(f'<tr><td>{name}</td>' + "".join(
        f"<td>{len(schedule(target, stage)):,}</td>" for target in ("honeycomb", "graph"))
        + "</tr>" for name, stage in [("短縮試験", "smoke"), ("予備 2 回", "pilot"),
                                      ("本番 6 回の候補", "full"), ("遅延診断", "diagnostic")])
    template = (BASE / "plan.html.in").read_text()
    return (template.replace("@STYLE@", (BASE / "style.css").read_text())
            .replace("@SIZES@", sizes).replace("@SECTIONS@", sections))


if __name__ == "__main__":
    Path("docs/application_evaluation.html").write_text(render())
