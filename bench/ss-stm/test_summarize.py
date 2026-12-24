"""Synthetic SS6 fixtures. Run with python3 -B -m unittest discover -s bench/ss-stm."""

import csv
from io import StringIO
import unittest

import summarize as ss


def fixture():
    rows = []
    for backend, load, mode, q in ss.conditions():
        for rep in range(3):
            direct = mode == "Direct"
            wall = ([1, 2, 4] if direct else [3, 4, 1])[rep]
            sizes = [40, 100, 0, 100, 0, 0] if direct else [40, 100, 100, 120, 32, 64]
            for i in range(9):
                n = 8 if i == 8 else 1
                worker = "all" if i == 8 else str(i)
                slot = "direct" if direct else "registered" if i < q else "overflow"
                updates = ss.UPDATES[load] * n
                fields = [rep, backend, load, mode, q, 8, 16, *sizes, worker,
                          "all" if i == 8 else slot, wall * 10**9, 20000 * n, 20000 * n,
                          updates, updates, 20000 * n, 0, 0, 0, f"{20000 * n / wall:.3f}",
                          "1.00000000", "250.00", "0.00000000",
                          "0.00000000" if i == 8 else "NA", "1.00000000" if i == 8 else "NA"]
                rows.append(dict(zip(ss.HEADER, fields)))
    return rows


def read(rows, no_clock=False, wait=False):
    stream = StringIO()
    writer = csv.DictWriter(stream, ss.HEADER + ["reply_wait_p99_ns"] if wait else ss.HEADER)
    writer.writeheader()
    writer.writerows(rows)
    stream.seek(0)
    return ss.parse(stream, no_clock, wait)


def fail_updates(row, n):
    requests = row["requests"]
    ok = requests - n
    row.update(successes=ok, committed_updates=ok, conflicts=n * 16, attempts=ok + n * 16,
               success_per_s=f"{ok * 1e9 / row['wall_ns']:.3f}",
               update_success=f"{ok / requests:.8f}", limit_rate=f"{n / requests:.8f}")


class Comparison(unittest.TestCase):
    def setUp(self):
        self.rows = fixture()

    def test_paired_ratio_and_overflow(self):
        for row in self.rows:
            if row["capacity"] == 2 and row["worker"] in ("0", "all"):
                fail_updates(row, 20000)
                if row["worker"] == "all":
                    row.update(jain="0.87500000", worst_limit_rate="1.00000000")
        runs = read(reversed(self.rows))
        self.assertEqual(len(runs), 153)
        lines = list(ss.markdown(runs))
        # Median of paired ratios (1/3, 1/2, 4), not 2/3, the ratio of medians.
        self.assertIn("| Hot | ss-stm-base-64 | Single | 255 | 53333 | 0.500 | 100.0000% | "
                      "250.00 | 0.0000% | 0.0000% | 1.000000 | 0 |", lines)
        self.assertIn("| ss-stm-base-64 | Single | registered | 2 | 3333 | 50.0000% |", lines)
        self.assertIn("| ss-stm-base-64 | Single | overflow | 6 | 6667 | 0.0000% |", lines)

    def test_undefined_jain_and_direct_ratio(self):
        for row in self.rows[:9]:
            fail_updates(row, row["requests"])
        total = self.rows[8]
        total["worst_limit_rate"] = "1.00000000"
        with self.assertRaisesRegex(ValueError, "jain"):
            read(self.rows)
        total["jain"] = "NA"
        lines = list(ss.markdown(read(self.rows)))
        self.assertIn("| Hot | ss-stm-base-64 | Direct | — | 40000 | NA | 100.0000% | "
                      "250.00 | 0.0000% | 0.0000% | NA | 0 |", lines)

    def test_clock_mode_must_be_uniform_and_explicit(self):
        for row in self.rows:
            row["p99_ns"] = "NA"
        with self.assertRaisesRegex(ValueError, "p99_ns"):
            read(self.rows)
        self.assertEqual(len(read(self.rows, no_clock=True)), 153)
        self.rows[-1]["p99_ns"] = "1.00"
        with self.assertRaisesRegex(ValueError, "p99_ns"):
            read(self.rows, no_clock=True)

    def test_requires_complete_unambiguous_csv(self):
        with self.assertRaisesRegex(ValueError, "header"):
            ss.parse(StringIO("worker,worker\n"))
        with self.assertRaisesRegex(ValueError, "column"):
            ss.parse(StringIO(",".join(ss.HEADER) + "\nextra\n"))
        for rows in [self.rows[1:], self.rows[9:], self.rows + self.rows[:1]]:
            with self.assertRaises(ValueError):
                read(rows)

    def test_delegation_needs_a_distinct_registered_peer(self):
        run = [row for row in self.rows if row["repeat"] == 0 and row["backend"] == "ss-stm-64"
               and row["mode"] == "Single" and row["capacity"] == 2]
        for row in (run[0], run[8]):
            row.update(attempts=row["requests"] + 130, conflicts=130, leaders=1, members=1)
        with self.assertRaisesRegex(ValueError, "matching peer"):
            read(self.rows)
        run[0].update(attempts=20065, conflicts=65, members=0)
        run[1].update(attempts=20065, conflicts=65, members=1)
        read(self.rows)
        run[1]["worker"], run[2]["worker"] = "2", "1"
        run[1]["slot"], run[2]["slot"] = "overflow", "registered"
        with self.assertRaisesRegex(ValueError, "worker 2"):
            read(self.rows)

    def test_activation_and_successful_role_conflict_bounds(self):
        row = next(r for r in self.rows if r["load"] == "Mixed" and r["slot"] == "registered")
        row.update(leaders=2, members=1)
        for ok, commits, minimum in [(20000, 5000, 67), (19990, 4998, 161)]:
            row.update(successes=ok, committed_updates=commits)
            row.update(conflicts=minimum - 1, attempts=ok + minimum - 1)
            with self.assertRaisesRegex(ValueError, "counters"):
                ss.check_counts(row, "registered")
            row.update(conflicts=minimum, attempts=ok + minimum)
            ss.check_counts(row, "registered")

    def test_first_window_cannot_delegate(self):
        for load, initial in (("Hot", 32), ("Mixed", 8)):
            row = next(r for r in self.rows if r["load"] == load and r["slot"] == "registered")
            possible = row["updates"] - initial
            row.update(conflicts=possible + 65, attempts=20000 + possible + 65, leaders=possible)
            ss.check_counts(row, "registered")
            row["members"] = 1
            with self.assertRaisesRegex(ValueError, "counters"):
                ss.check_counts(row, "registered")

    def test_wait_quantile_matches_sole_contributor(self):
        for row in self.rows:
            row.update(p99_ns="NA", reply_wait_p99_ns="NA")
        run = [r for r in self.rows if r["repeat"] == 0 and r["backend"] == "ss-stm-64"
               and r["mode"] == "Single" and r["capacity"] == 2]
        run[0].update(attempts=20065, conflicts=65, leaders=1)
        run[1].update(attempts=20065, conflicts=65, members=1, reply_wait_p99_ns="80.00")
        run[8].update(attempts=160130, conflicts=130, leaders=1, members=1,
                      reply_wait_p99_ns="80.00")
        read(self.rows, wait=True)
        run[8]["reply_wait_p99_ns"] = "800000.00"
        with self.assertRaisesRegex(ValueError, "pooled reply_wait_p99_ns"):
            read(self.rows, wait=True)

    def test_reply_wait_p99_is_member_only_and_requires_all_repeats(self):
        for row in self.rows:
            row.update(p99_ns="NA", reply_wait_p99_ns="NA")
        # Each registered worker waits [0, x]. The pooled p99 is x even
        # though both local p99 values are lower, at 0.99*x.
        for rep, x in enumerate([100, 300, 200]):
            run = [r for r in self.rows if r["repeat"] == rep and r["backend"] == "ss-stm-64"
                   and r["mode"] == "Single" and r["capacity"] == 2]
            for row in [run[0], run[1], run[8]]:
                n = 2 if row["worker"] == "all" else 1
                row.update(attempts=row["requests"] + 68 * n, conflicts=68 * n, leaders=2 * n,
                           members=2 * n, reply_wait_p99_ns=f"{x if n == 2 else x * 0.99:.2f}")
        lines = list(ss.markdown(read(self.rows, wait=True)))
        self.assertIn("| Hot | ss-stm-64 | Single | 2 | 53333 | 0.500 | 100.0000% | "
                      "200.00 | 0.0000% | 0.0000% | 1.000000 | 4 |", lines)
        for row, name, bad in [(run[0], "reply_wait_p99_ns", "NA"),
                               (run[0], "reply_wait_p99_ns", "-1.00"),
                               (run[0], "reply_wait_p99_ns", "1000000000.01"),
                               (run[8], "reply_wait_p99_ns", "1.0"),
                               (run[2], "reply_wait_p99_ns", "0.00"),
                               (run[0], "p99_ns", "0.00")]:
            original = row[name]
            row[name] = bad
            with self.assertRaisesRegex(ValueError, name):
                read(self.rows, wait=True)
            row[name] = original
        for row in run:
            row.update(leaders=0, members=0, reply_wait_p99_ns="NA")
        lines = list(ss.markdown(read(self.rows, wait=True)))
        self.assertIn("| Hot | ss-stm-64 | Single | 2 | 53333 | 0.500 | 100.0000% | "
                      "NA | 0.0000% | 0.0000% | 1.000000 | 4 |", lines)

    def test_wait_header_and_clock_modes(self):
        with self.assertRaisesRegex(ValueError, "header"):
            ss.parse(StringIO(",".join(ss.HEADER)), wait_timing=True)
        with self.assertRaisesRegex(ValueError, "header"):
            ss.parse(StringIO(",".join(ss.HEADER + ["reply_wait_p99_ns"])))
        with self.assertRaisesRegex(ValueError, "mutually exclusive"):
            ss.parse(StringIO(), no_request_clock=True, wait_timing=True)

    def test_wait_time_bound_depends_on_member_count(self):
        row = dict(worker="0", wall_ns=100, reply_wait_p99_ns="51.00")
        ss.quantile(row.copy(), "reply_wait_p99_ns", 1, 1)
        with self.assertRaisesRegex(ValueError, "reply_wait_p99_ns"):
            ss.quantile(row, "reply_wait_p99_ns", 101, 1)

    def test_invalid_rows(self):
        for index, field, bad in [
            (0, "worker", "8"), (0, "workers", 7), (0, "limit", 15), (0, "repeat", 3),
            (0, "capacity", 2), (0, "slot", "registered"), (0, "requests", -1),
            (0, "updates", 19999), (0, "attempts", 20001), (0, "wall_ns", 0),
            (0, "leaders", 1), (0, "success_per_s", "NaN"), (0, "limit_rate", "0.2"),
            (0, "p99_ns", "inf"), (0, "update_success", "0.99999999"),
            (8, "wall_ns", 999999999), (8, "successes", 159999), (8, "jain", "NA"),
            (8, "worst_limit_rate", "0.50000000"), (8, "context_bytes", 99),
            (8, "p99_ns", "250.01"),
        ]:
            with self.subTest(index=index, field=field):
                original = self.rows[index]
                self.rows[index] = dict(original, **{field: bad})
                with self.assertRaises(ValueError):
                    read(self.rows)
                self.rows[index] = original


if __name__ == "__main__":
    unittest.main()
