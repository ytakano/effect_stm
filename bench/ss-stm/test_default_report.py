"""Checks independent of a particular HX90 run."""

import unittest

import default_report as report
import run_defaults as run


def make(app="fixed-update4", workers=1, seed=1):
    service = app.startswith("service-")
    growth = "append" in app
    n = (128 if growth else 512) if service else 320
    rows = []
    for series, engine in run.order(seed):
        counts = dict.fromkeys(run.FIELDS, 0)
        counts.update(calls=n*workers, attempts=n*workers)
        if growth:
            counts["additions"] = 2*workers
            counts["resubmissions"] = 2*workers
            counts["attempts"] += 2*workers
            counts["management_attempts"] = 4*workers
        if not service and series == "diagnostic":
            counts.update(cas=n*workers, validations=n*workers)
        rows.append(dict(app=app, workers=workers, seed=seed, engine=engine, series=series,
                         stats=counts, rounds=1 if service else workers, ns=2_000_000_000,
                         worker_ns=[1_000_000_000]*workers, worker_calls=[n]*workers,
                         percentiles=[21, 32, 40] if series == "latency" else None))
    return rows, (app, workers, seed)


class DefaultReport(unittest.TestCase):
    def test_schedule(self):
        self.assertEqual(len(set(run.batches())), 504)
        self.assertEqual(len({tuple(run.order(seed)) for seed in run.SEEDS}), 6)
        rows, key = make()
        run.validate(rows, key)
        for bad in [rows[1:], rows*2, rows[::-1]]:
            with self.assertRaises(ValueError):
                run.validate(bad, key)
        with self.assertRaises(ValueError):
            report.parse([])

    def test_service_limits_and_unavailable_counters(self):
        rows, key = make("service-grow-append-delegate", 2)
        run.validate(rows, key)
        rows[0]["worker_ns"][0] //= 2
        grouped = {(*key, r["engine"], r["series"]): r for r in rows}
        data = report.metrics(grouped, *key, "ss")
        self.assertIsNone(data["cas"])
        self.assertAlmostEqual(data["fairness"], .9)
        for k in ("management_attempts", "attempts", "additions", "resubmissions"):
            rows, key = make("service-grow-append-delegate", 2)
            rows[0]["stats"][k] -= 1
            with self.assertRaises(ValueError):
                run.validate(rows, key)

    def test_wait_roles_and_histogram(self):
        rows, key = make("service-fixed-async-delegate", 7)
        rows[0]["stats"].update(waits=2, wakes=2, members=1)
        run.validate(rows, key)
        for field, bad in [("percentiles", [40, 9, 12]), ("worker_calls", [0]*7),
                           ("rounds", 0), ("ns", 1)]:
            other = [*rows]
            other[3] = dict(rows[3], **{field: bad})
            with self.assertRaises(ValueError):
                run.validate(other, key)
        rows[0]["stats"]["wakes"] = 0
        with self.assertRaises(ValueError):
            run.validate(rows, key)

    def test_paired_median(self):
        result = {}
        report.paired(result, "ratio", [1, 2, 3, 5, 6, 7], [1, 1, 1, 5, 6, 7])
        self.assertEqual(result["ratio"], 1)
        self.assertGreater(result["ratio_q3"], 1)
