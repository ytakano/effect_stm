"""Verify and locally archive the complete read experiment, including failed checks."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from bench.stamp import runner
from ..optimization import evidence, prefix
from ..records import decode, file_hash, require, unseal
from . import build, controls, experiment, partial, screen_results, tables, within


def sources():
    # Release inputs and measurement scripts have their own pre-run archives.
    files = {Path(name) for name in (
        "README.md", "AGENTS.md", "plan/ss_stm.md", "plan/local_search_optimization.md",
        "plan/reread_optimization.md", "docs/reread_optimization.html", "bench/hx90.md",
        "bench/stamp/README.md", "bench/stamp/test_paired.py", "bench/applications/optimization/README.md",
        "bench/applications/optimization/test_short.py", "crates/stm-backends/README.md",
        "crates/stm-compiler/tests/repeat_codegen.rs", "crates/stm-conformance/tests/ss_reread.rs",
        "crates/stm-conformance/tests/ss_shared_groups.rs", "crates/stm-conformance/tests/opacity.rs",
    )}
    files.update(Path("crates/stm-conformance/tests/opacity").rglob("*.rs"))
    files.update(p for p in build.HERE.iterdir() if p.suffix in (".py", ".md", ".rs", ".css", ".js"))
    files.update(p for p in (build.HERE/"supplement").rglob("*") if p.is_file())
    files.update(tables.DATA/f"{name}.csv" for name in experiment.TABLES)
    files.add(tables.DATA/"summary.json")
    return sorted(files)


def check_published(root):
    meta, data = tables.read()
    require(root.name == meta["run"] and build.verify(root)["plan"] == meta["plan"]
            and experiment.methods(root) == meta["methods"], "report and measurement differ")
    source = unseal(decode((root/"source.json").read_bytes()))
    evidence.inspect(root/"source.tar.gz", source["origin"]["sources"])
    digest = prefix.check(root, protocol=build.PROTOCOL, pairs=meta["pairs"])
    require({r["initial_aa"] for r in data["artifacts"]} == {digest}, "different A/A")
    comparisons = meta["comparisons"]
    experiment.check_extent(root, comparisons, meta["pairs"])
    for case in comparisons:
        n = meta["pairs"]
        short = unseal(decode((root/f"short/{case}/complete-{n}.json").read_bytes()))
        stamp = runner.read(root/f"stamp/{case}/completion-{n}.gz")
        require(short["pairs"] == n and stamp["rows"] == n*192, f"missing comparison {case}")
    for name in ["summary.json", *(f"{k}.csv" for k in meta["tables"])]:
        require((tables.DATA/name).read_bytes() == (root/("through-"+comparisons[-1])/name).read_bytes(),
                f"published file differs from final reduction: {name}")
    for name, log in (("sites.csv", "sites.txt"), ("layout.csv", "layout.csv"), ("dev-layout.csv", "dev-layout.csv"),
                      ("ordered-probe.csv", "ordered-probe.csv")):
        require((build.HERE/"supplement"/name).read_bytes() == (root/"checks"/log).read_bytes(),
                f"supplement differs from release check: {name}")
    tables.development(meta)
    for name in (*screen_results.PROTOTYPES, "within"):
        location = root/"dev"/name
        info = unseal(decode((location/"source.json").read_bytes()))
        evidence.inspect(location/"source.tar.gz", info["origin"]["sources"])
        for path in (location/"bin").glob("*/build.json"):
            inputs = unseal(decode(path.read_bytes()))
            require({p.name: file_hash(p) for p in path.parent.iterdir() if p != path} == inputs["artifacts"],
                    "different development build artifacts")
    diagnostic = root/"dev/within"
    screen_results.verify_source(root, diagnostic, tables.EXTRA/"within.patch", parent=tables.EXTRA/"deferred.patch")
    within.process(diagnostic, diagnostic/"contrast")
    require(within.stamp.fixed(runner.read(diagnostic/"contrast/before.gz")) == controls.settings(root),
            "different diagnostic environment")
    for name in ("within.json", "reserve.csv", "pairs.csv"):
        require((tables.EXTRA/"within"/name).read_bytes() == (diagnostic/"contrast"/name).read_bytes(),
                f"different diagnostic output: {name}")
    for name in ["position.json", *(k+".csv" for k in partial.FILES)]:
        require((tables.EXTRA/name).read_bytes() == (root/"prefix-position"/name).read_bytes(),
                f"position prefix differs: {name}")
    with TemporaryDirectory() as tmp:
        reduced = Path(tmp)/"screen"
        screen_results.export(root, reduced)
        for name in ["screen.json", *(k+".csv" for k in screen_results.TABLES)]:
            require((tables.EXTRA/"screen"/name).read_bytes() == (root/"screen"/name).read_bytes()
                    == (reduced/name).read_bytes(), f"development reduction differs: {name}")


def package(root, verify):
    require(root.parent == Path("results") and root.name not in ("", "..") and not root.is_symlink(),
            "expected results/<run-id>")
    archive = root.with_name(root.name+"-evidence.tar.gz")
    listing = root.with_name(root.name+"-SHA256SUMS")
    scripts = root/"scripts.tar.gz"
    check_published(root)
    files = sources()
    if not verify:
        require(not archive.exists() and not listing.exists(), "evidence already published")
        if not scripts.exists():
            evidence.stream(scripts, files)
    evidence.inspect(scripts, {str(p): file_hash(p) for p in files})
    records = []
    for path in sorted(root.rglob("*")):
        require(not path.is_symlink() and path.suffix not in (".pending", ".partial")
                and not path.name.startswith("fatal-"), f"unexpected or unfinished record {path}")
        if path.is_file():
            records.append(path)
    hashes = {str(p): file_hash(p) for p in records}
    if not verify:
        evidence.stream(archive, records)
    evidence.inspect(archive, hashes)
    hashes[str(archive)] = file_hash(archive)
    lines = "".join(f"{value}  {key}\n" for key, value in hashes.items())
    if not verify:
        with listing.open("x") as out:
            out.write(lines)
    require(listing.read_text() == lines, "changed evidence listing")
    print(archive, len(records), "files", archive.stat().st_size, "bytes", hashes[str(archive)])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    package(args.root, args.verify)


if __name__ == "__main__":
    main()
