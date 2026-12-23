"""Small SeqCst projections of the selective wakeup protocol. See retry.md."""

import unittest
from collections import Counter
from itertools import combinations


def interleave(first, second):
    """Merge two event lists in every order preserving both program orders."""
    n = len(first) + len(second)
    for positions in combinations(range(n), len(first)):
        result = [None] * n
        for i, event in zip(positions, first):
            result[i] = event
        other = iter(second)
        yield tuple(next(other) if e is None else e for e in result)


# Project the bitmap onto a single slot and the reader set onto bucket B.
# The first check failed. A new check reads B (possibly the right or_else
# branch), which has no published dependency until "subscribe".
WAITER = ("checking", "arm", "read", "subscribe", "stable", "park")
WRITER = ("publish", "load-checking", "load-reader", "disarm", "deliver")


def replay(order):
    # A stale writer has already selected this slot from its former owner's
    # dependencies. Only the former owner can be armed before 'release'.
    old = armed = "release" in order
    ready = checking = reader = target = observed = sleeping = False
    fresh_wake = stale_wake = delivered = delayed = False
    for event in order:
        match event:
            case "release":
                old = armed = False
            case "checking":
                checking = True
            case "arm":
                armed = True
            case "read":
                observed = ready
            case "subscribe":
                reader = True
            case "stable":
                checking = False
            case "park":
                # A clear bit requests immediate resubmission. A delivery
                # after this check must reach the sleeping task.
                sleeping = armed
            case "publish":
                ready = True
            case "load-checking":
                target |= checking
            case "load-reader":
                target |= reader
            case "disarm":
                fresh_wake = armed and target and not old
                armed &= not target
            case "deliver":
                delivered |= fresh_wake
            case "late-disarm":
                # Delayed RMW with a candidate bit captured before release.
                stale_wake = armed and not old
                delayed = armed and old
                armed = False
            case "late-deliver":
                # An old wake routed to a new task is spurious. It must
                # never count as a resubmission or clear the new armed bit.
                delivered |= stale_wake
            case _:
                raise ValueError(event)
    if observed:
        return "observed"
    if sleeping and (armed or not delivered):
        return "lost"
    if stale_wake:
        return "stale-candidate"
    if delayed and order.index("late-deliver") > order.index("arm"):
        return "delayed-delivery"
    return "parked" if sleeping else "immediate"


def check(name, waiter=WAITER, writer=WRITER, reuse=False):
    counts = Counter()
    witness = None
    for schedule in interleave(waiter, writer):
        if reuse:
            orders = interleave(("late-disarm", "late-deliver"), ("release", *schedule))
        else:
            orders = (schedule,)
        for order in orders:
            outcome = replay(order)
            counts[outcome] += 1
            if outcome == "lost" and not witness:
                witness = order
    print(name, sum(counts.values()), dict(counts), "first loss", witness)
    return counts


class SelectiveWake(unittest.TestCase):
    def test_dependency_handoff(self):
        counts = check("handoff")
        self.assertEqual(sum(counts.values()), 462)
        self.assertEqual(set(counts), {"observed", "parked", "immediate"})

    def test_reuse_and_two_writers(self):
        counts = check("reuse", reuse=True)
        self.assertEqual(sum(counts.values()), 462 * 91)
        self.assertEqual(set(counts), {"observed", "parked", "immediate",
                                      "stale-candidate", "delayed-delivery"})

    def test_broken_protocols_lose_a_wake(self):
        for omitted in ("read", "subscribe"):
            waiter = tuple(e for e in WAITER if e != omitted)
            self.assertGreater(check("omit " + omitted, waiter)["lost"], 0)
        early = (*WAITER[:3], "stable", "subscribe", "park")
        reverse = ("publish", "load-reader", "load-checking", "disarm", "deliver")
        self.assertGreater(check("early stable", early)["lost"], 0)
        self.assertGreater(check("reverse loads", writer=reverse)["lost"], 0)


if __name__ == "__main__":
    unittest.main()
