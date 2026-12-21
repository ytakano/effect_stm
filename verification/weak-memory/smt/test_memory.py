"""Positive and negative controls for the two-thread model."""

import unittest

from z3 import sat, unsat

from memory import Graph


class Controls(unittest.TestCase):
    def test_publication(self):
        for order, result in (("sc", unsat), ("release", unsat), ("relaxed", sat)):
            g = Graph({"data": 0, "flag": 0})
            g.store(0, "data", 1)
            g.store(0, "flag", 1, order)
            g.solver.add(g.load(1, "flag") == 1, g.load(1, "data") == 0)
            self.assertEqual(g.constrain().check(), result, order)

    def test_store_buffering(self):
        for order, result in (("sc", unsat), ("release", sat)):
            g = Graph({"x": 0, "y": 0})
            for t, (x, y) in enumerate([("x", "y"), ("y", "x")]):
                g.store(t, x, 1, order)
                g.solver.add(g.load(t, y) == 0)
            self.assertEqual(g.constrain().check(), result, order)

    def test_rmw_exclusive(self):
        for unlock, result in ((True, sat), (False, unsat)):
            g = Graph({"x": 0})
            g.rmw(0, "x", 0, 1)
            if unlock:
                g.store(0, "x", 0, "release")
            g.rmw(1, "x", 0, 1)
            self.assertEqual(g.constrain().check(), result)

    def test_same_value_different_sources(self):
        g = Graph({"x": 0, "y": 0})
        g.store(0, "x", 1)
        g.store(0, "y", 1)
        g.store(0, "x", 0, "release")
        g.solver.add(g.load(1, "y") == 1, g.load(1, "x") == 0)
        solver = g.constrain()
        self.assertEqual(solver.check(), sat)
        self.assertEqual(solver.model().eval(g.threads[1][-1].pos).as_long(), 2)

    def test_coherence(self):
        g = Graph({"x": 0})
        g.store(0, "x", 1, "release")
        g.solver.add(g.load(1, "x") == 1, g.load(1, "x") == 0)
        self.assertEqual(g.constrain().check(), unsat)

    def test_no_cycle(self):
        g = Graph({"x": 0, "y": 0})
        for t, (x, y) in enumerate([("x", "y"), ("y", "x")]):
            g.solver.add(g.load(t, x) == 1)
            g.store(t, y, 1, "release")
        self.assertEqual(g.constrain().check(), unsat)


if __name__ == "__main__":
    unittest.main()
