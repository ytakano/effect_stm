"""Flatten the verified output of stm-bench containers summarize to CSV."""

import csv
import json
import sys


def flatten(row):
    job = row.pop("job")
    work = job.pop("work")
    if isinstance(work, dict):
        ((name, (fanout, scan)),) = work.items()
        work = f"{name}{fanout}-{'range' if scan else 'point'}"
    for field in ("conflicts", "retry_limit"):
        reasons = ("begin", "read", "write_lock", "clock_reservation", "validation")
        for reason, count in zip(reasons, row.pop(field), strict=True):
            row[f"{field}_{reason}"] = count
    return {"work": work, **job, **row}


def main():
    rows = (flatten(json.loads(line)) for line in sys.stdin)
    first = next(rows)
    writer = csv.DictWriter(sys.stdout, fieldnames=first.keys(), lineterminator="\n")
    writer.writeheader()
    writer.writerow(first)
    writer.writerows(rows)


if __name__ == "__main__":
    main()
