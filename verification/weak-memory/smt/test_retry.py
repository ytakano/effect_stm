"""Queue<1>, one producer, one waiting consumer, successful GlobalLock begins."""

import unittest

from z3 import Int, sat, unsat

from memory import Graph


def acquire(graph, thread):
    # Successful strong CAS only. A failed begin cannot return a queue value.
    graph.rmw(thread, "lock", 0, 1)


def empty(graph):
    acquire(graph, 0)
    graph.solver.add(graph.load(0, "length") == 0)
    graph.store(0, "lock", 0)  # abort


def producer(graph, early):
    def notify():
        # The broadcast RMW clears the only armed bit. No closure.
        graph.rmw(1, "armed", Int("old"), 0)
        return graph.threads[1][-1]

    if early:
        notification = notify()  # broken: signal before starting the update
    acquire(graph, 1)
    graph.store(1, "payload", 42)
    graph.store(1, "length", 1)
    graph.store(1, "lock", 0)
    return notification if early else notify()


def scenario(path, *, early=False, skip=False, nonempty=True):
    graph = Graph(dict(lock=0, length=0, payload=0, armed=0))
    notify = producer(graph, early)
    empty(graph)
    graph.rmw(0, "armed", 0, 1)
    if path == "hit":
        acquire(graph, 0)
        graph.solver.add(graph.load(0, "length") == 1)
        observed = graph.load(0, "payload")
    else:
        if not skip:
            empty(graph)
        bit = graph.load(0, "armed")
        if path == "pending":
            graph.solver.add(bit == 1)
            return graph, notify, None
        if path == "inline":
            graph.solver.add(bit == 0)
        elif path == "wake":
            graph.solver.add(bit == 1)
            resumed = graph.load(0, "armed")
            # The port eventually schedules the task after this notification.
            # Do not add another synchronizes-with edge or assume a read value.
            graph.solver.add(notify.sc < graph.threads[0][-1].sc)
            graph.solver.add(resumed == 0)
        else:
            raise ValueError(path)
        graph.rmw(0, "armed", 0, 1)
        acquire(graph, 0)
        length = graph.load(0, "length")
        if nonempty:
            observed = (length, graph.load(0, "payload"))
        else:
            graph.store(0, "lock", 0)  # abort, allowing even a late producer
            observed = (length, None)
    return graph, notify, observed


def order(graph):
    model = graph.solver.model()
    events = sorted(sum(graph.threads, []), key=lambda e: model.eval(e.sc).as_long())
    return " ".join(event.name for event in events)


class Retry(unittest.TestCase):
    def check(self, label, graph, expected, *, witness=False):
        actual = graph.constrain().check()
        self.assertEqual(actual, expected, label)
        print(f"{label}: {actual}", order(graph) if witness else "")

    def test_lost_wake(self):
        for label, expected, options in (
            ("baseline", unsat, {}),
            ("omit-recheck", sat, {"skip": True}),
            ("premature-notify", sat, {"early": True}),
        ):
            graph, notify, _ = scenario("pending", **options)
            graph.solver.add(notify.read == 0)
            self.check(f"{label} pending without wake", graph, expected, witness=expected == sat)

    def test_recheck_hit(self):
        for old in (0, 1):
            for value in (0, 42):
                graph, notify, payload = scenario("hit")
                graph.solver.add(notify.read == old, payload == value)
                self.check(f"recheck old={old} payload={value}", graph,
                           sat if value == 42 else unsat)

    def test_fresh_request(self):
        for path in ("inline", "wake"):
            for length, value, early, expected in (
                (1, 42, False, sat),
                (1, 0, False, unsat),
                (0, None, False, unsat),
                (0, None, True, sat),
            ):
                graph, notify, (size, payload) = scenario(path, early=early, nonempty=length != 0)
                graph.solver.add(notify.read == 1, size == length)
                if value is not None:
                    graph.solver.add(payload == value)
                label = f"{path} early={early} length={length} payload={value}"
                self.check(label, graph, expected, witness=early)

    def test_wake_cannot_leave_the_bit_armed(self):
        graph, notify, _ = scenario("pending")
        resumed = graph.load(0, "armed")
        graph.solver.add(notify.read == 1, notify.sc < graph.threads[0][-1].sc, resumed == 1)
        self.check("resumed after clear but still armed", graph, unsat)


if __name__ == "__main__":
    unittest.main()
