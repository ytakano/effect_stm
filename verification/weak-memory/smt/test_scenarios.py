"""Check projections and deliberately broken variants independently of the report."""

import unittest

from z3 import sat, unsat

from scenarios import (
    Attempt, Graph, SITES, busy_after_commit, initial, pair, recovery, retirement,
)


class Projections(unittest.TestCase):
    def test_release_sites(self):
        for site in SITES:
            for segmented in (False, True):
                with self.subTest(site=site, segmented=segmented):
                    g, _, _ = pair(site, "release", segmented)
                    stores = [e.location for e in g.threads[0] if e.order != "sc"]
                    if site == "global":
                        expected = ["lock"]
                    elif site in ("norec", "multiverse"):
                        expected = ["seq"]
                    elif site == ("2plsf-release" if segmented else "2plsf-segmented"):
                        expected = []
                    else:
                        expected = ["lx", "ly"]
                    self.assertEqual(stores, expected)

    def test_segmented_failure_only_uses_release_site(self):
        for site in ("2plsf-release", "2plsf-segmented"):
            g, _ = recovery(site, "release", True, 64)
            self.assertEqual([e.location for e in g.threads[0] if e.order == "release"],
                             ["lx"] if site == "2plsf-release" else [])

    def test_broken_writer_exposes_mixed_pair_even_to_aborting_reader(self):
        g = Graph(initial("global"))
        writer = Attempt(g, 0, "global", "release", False)
        writer.finish({"x": 30})
        reader = Attempt(g, 1, "global", "release", False)
        x, y = reader.read("x"), reader.read("y")
        reader.finish({})
        writer.store("y", 70)
        g.solver.add(x == 30, y == 40)
        self.assertEqual(g.constrain().check(), sat)

    def test_missing_unlock_blocks_reuse(self):
        g = Graph(initial("global"))
        Attempt(g, 0, "global", "release", False)
        Attempt(g, 0, "global", "release", False)
        self.assertEqual(g.constrain().check(), unsat)

    def test_retire_before_publishing_smaller_table_is_detected(self):
        g, confirmed, count = retirement()
        g.solver.add(confirmed == 1, count == 0)
        self.assertEqual(g.constrain().check(), unsat)
        # Move the count check before the publication in a fresh graph.
        g = Graph({"current": 1, "users": 0})
        g.solver.add(g.load(0, "current") == 1, g.load(0, "users") == 0)
        g.rmw(0, "users", 0, 1)
        g.solver.add(g.load(0, "current") == 1, g.load(1, "users") == 0)
        g.store(1, "current", 2)
        self.assertEqual(g.constrain().check(), sat)

    def test_two_new_requests_can_both_conflict(self):
        for order, expected in (("sc", unsat), ("release", sat)):
            self.assertEqual(busy_after_commit(order, exact=True).constrain().check(), expected)


if __name__ == "__main__":
    unittest.main()
