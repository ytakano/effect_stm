"""Capture and profile extra STAMP seeds and angles without replay timing."""

import argparse
from collections import defaultdict
import csv
from pathlib import Path
import tempfile

if __package__:
    from . import capture, profile_access
else:
    import capture
    import profile_access


CASES = {
    **{f"bayes-large-s{s}": capture.CASES["bayes-large"].replace("-s1", f"-s{s}")
       for s in (2, 3, 4, 5)},
    **{f"yada-large-a{a}": capture.CASES["yada-large"].replace("-a20", f"-a{a}")
       for a in (15, 25)},
}


def summarize(path, meta):
    functions = defaultdict(profile_access.Opportunity)
    rows, markers = profile_access.profile(path, path.stem, meta, opportunities=functions)
    access = next(r for r in rows if r["view"] == "fused" and r["site"] == "all")
    marker = next(r for r in markers if r["view"] == "fused")
    return dict(case=path.stem, args=" ".join(meta["args"]), sha256=meta["sha256"],
                transactions=access["transactions"], read_entries=access["read_entries"],
                saved_entries=access["saved_entries"],
                separated_saved=sum(r.separated_saved for r in functions.values()),
                prewrite_saved=sum(r.prewrite_saved for r in functions.values()),
                at_least_16=sum(r.at_least_16 for r in functions.values()),
                marker_transactions=marker["transactions"], initial_2a=marker["initial_2a"],
                initial_saved=marker["initial_saved"])


def main(repo, out):
    out.mkdir(parents=True)
    rows = []
    with tempfile.TemporaryDirectory(dir=out.resolve()) as directory:
        root = Path(directory)
        capture.extract(repo, root)
        for app in ("bayes", "yada"):
            capture.build(root / app)
        for case, args in CASES.items():
            path = out / f"{case}.jsonl"
            meta = capture.capture(root / case.split("-")[0], args.split(), path)
            rows.append(summarize(path, meta))
    with (out / "sensitivity.csv").open("x", newline="", encoding="utf-8") as stream:
        writer = csv.DictWriter(stream, rows[0].keys(), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    main(args.repo, args.out)
