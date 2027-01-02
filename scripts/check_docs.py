#!/usr/bin/env python3
"""Check local Markdown links, report links and guide reachability offline."""

from collections import defaultdict
from pathlib import Path
import re
import subprocess
import sys
from urllib.parse import unquote, urlsplit


ROOT = Path(__file__).resolve().parents[1]
GITHUB_PATH = re.compile(r"/ytakano/effect_stm/(?:blob|tree)/main/(.+)")
LINK = re.compile(r'\]\(<?([^\s)>]+)>?(?:\s+"[^"]*")?\)|(?:href|src)="([^"]+)"')
HEADING = re.compile(r"^#{1,6}\s+(.+)")
FENCE = re.compile(r"^\s*(`{3,}|~{3,})")


def slug(heading):
    """Match GitHub's heading IDs for the Markdown used in this repository."""
    title = re.sub(r"\[([^]]*)\]\([^)]*\)", r"\1", heading)
    title = re.sub(r"<[^>]*>", "", title).strip().lower()
    return re.sub(r"[^\w -]", "", title).replace(" ", "-")


def parse(path):
    anchors = set()
    links = []
    fence = None
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if fence:
            if line.strip().startswith(fence):
                fence = None
            continue
        if match := FENCE.match(line):
            fence = match[1]
            continue
        if match := HEADING.match(line):
            base = slug(match[1])
            name = base
            suffix = 0
            while name in anchors:
                suffix += 1
                name = f"{base}-{suffix}"
            anchors.add(name)
        line = re.sub(r"`[^`]*`", "", line)
        anchors.update(re.findall(r'<[\w-]+\s+[^>]*?\b(?:name|id)="([^"]+)"', line))
        for match in LINK.finditer(line):
            links.append((number, match[1] or match[2]))
    return anchors, links


def check(files, root=ROOT):
    documents = {p: parse(p) for p in files if p.suffix in (".md", ".html")}
    edges = defaultdict(set)
    errors = []
    directories = {parent for p in files for parent in p.parents}
    for source, (_, links) in sorted(documents.items()):
        for number, href in links:
            url = urlsplit(href)
            # Package READMEs also render outside GitHub, e.g. on crates.io.
            repo = GITHUB_PATH.fullmatch(url.path) if url.netloc == "github.com" else None
            if repo:
                target = (root / unquote(repo[1])).resolve()
            elif url.scheme or url.netloc:
                continue
            else:
                target = (source.parent / unquote(url.path)).resolve() if url.path else source
            location = f"{source.relative_to(root)}:{number}"
            if target in directories:
                if target / "README.md" not in documents:
                    continue
                target /= "README.md"
            if target not in files:
                errors.append(f"{location}: missing target {href}")
            elif target in documents:
                # Historical plans cannot be the only index for current guides.
                if not source.is_relative_to(root / "plan") or target.is_relative_to(root / "plan"):
                    edges[source].add(target)
                if url.fragment and unquote(url.fragment) not in documents[target][0]:
                    errors.append(f"{location}: missing anchor {href}")
    reached = set()
    pending = [root / "README.md"]
    while pending:
        page = pending.pop()
        if page not in reached:
            reached.add(page)
            pending.extend(edges[page])
    for path in sorted(documents.keys() - reached):
        if not path.is_relative_to(root / ".codex"):
            errors.append(f"{path.relative_to(root)}: unreachable from README.md")
    return errors


def main():
    names = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT).decode().split("\0")
    files = {ROOT / name for name in names if name and (ROOT / name).is_file()}
    errors = check(files)
    for error in errors:
        print(error, file=sys.stderr)
    print(f"Checked {sum(p.suffix in ('.md', '.html') for p in files)} documents, "
          f"{len(errors)} errors")
    return bool(errors)


if __name__ == "__main__":
    sys.exit(main())
