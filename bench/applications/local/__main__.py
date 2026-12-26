"""Execute from the repository root with python3 -B -m bench.applications.local."""
import argparse
from collections import Counter
from pathlib import Path
import re

from ..records import decode, encode, require
from ..runner import ROOT
from . import archive, runner
from .check import same
from .matrix import CASES, STAGES, jobs

DEFAULT = "hx90-local-01"


def location(prefix, case, stage):
    require(re.fullmatch("[a-zA-Z0-9][a-zA-Z0-9_.-]*", prefix), "bad campaign name")
    return ROOT/f"{prefix}-{stage}"/case


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("command", choices=("schedule", "collect", "verify", "report", "estimate", "plan", "overview"))
    cli.add_argument("--prefix", default=DEFAULT)
    cli.add_argument("--stage", choices=STAGES)
    cli.add_argument("--case", choices=CASES)
    cli.add_argument("--segment-seconds", type=int, default=60)
    cli.add_argument("--once", action="store_true", help="stop after one segment with exit code 75")
    cli.add_argument("--recheck-clocks", action="store_true", help="replay saved traces with app-measure")
    cli.add_argument("--out", type=Path, help="alternative output directory for regeneration")
    args = cli.parse_args()
    if args.command == "plan":
        from .document import plan
        plan(args.out or Path("docs"))
        return
    if args.command == "overview":
        from .document import overview
        overview(args.prefix, args.out or Path("docs"))
        return
    if args.command == "estimate":
        from .report import estimate
        print(encode(estimate(args.prefix)))
        return
    if args.command == "collect" and args.stage is None:
        cli.error("collect requires --stage")
    for stage in [args.stage] if args.stage else STAGES:
        for case in [args.case] if args.case else CASES:
            root = location(args.prefix, case, stage)
            if args.command == "schedule":
                print(root, len(jobs(case, stage)))
                continue
            if args.command == "collect":
                if not runner.run(root, stage, args.segment_seconds, args.once):
                    raise SystemExit(75)
            plan_data, rows = archive.read(root)
            require((plan_data["stage"], plan_data["case"]) == (stage, case), "wrong directory")
            if stage == "diagnostic" and args.recheck_clocks:
                same(runner.clocks(rows), decode((root/"checks/clocks.json").read_text()), "clock replay")
            print(root, dict(Counter(r["status"] for r in rows)), flush=True)
            if args.command == "report":
                from .report import report
                destination = args.out/root.parent.name/case if args.out else root
                report(plan_data, rows, destination)


if __name__ == "__main__":
    main()
