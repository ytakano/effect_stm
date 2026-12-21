"""Two-thread, finite C++20 atomic event graphs, without fences or consume."""

from dataclasses import dataclass
from itertools import combinations

from z3 import And, Distinct, If, Implies, Int, Or, Solver


@dataclass(eq=False)
class Event:
    name: str
    thread: int
    index: int
    location: str
    order: str
    read: object
    write: object

    @property
    def modifies(self):
        return self.write is not None


class Graph:
    """All loads and successful RMWs are SC. Only plain stores can be weaker."""

    def __init__(self, initial):
        self.initial = initial
        self.threads = [[], []]
        self.solver = Solver()

    def _event(self, thread, location, order, read, write):
        events = self.threads[thread]
        index = len(events) + 1
        name = f"t{thread}_{index}_{location}"
        e = Event(name, thread, index, location, order,
                  Int(name + "_val") if read else None, write)
        # For loads, position is the modification rank read. For an RMW
        # it is the rank written, exactly one after the source.
        e.pos = Int(name + "_mo")
        e.seen = Int(name + "_hb")
        e.sc = Int(name + "_sc") if order == "sc" else None
        events.append(e)
        return e

    def load(self, thread, location):
        return self._event(thread, location, "sc", True, None).read

    def store(self, thread, location, value, order="sc"):
        if order not in ("sc", "release", "relaxed"):
            raise ValueError(order)
        self._event(thread, location, order, False, value)

    def rmw(self, thread, location, old, new):
        event = self._event(thread, location, "sc", True, new)
        self.solver.add(event.read == old)

    @staticmethod
    def hb(a, b):
        if a.thread == b.thread:
            return a.index < b.index
        return b.seen >= a.index

    def constrain(self):
        add = self.solver.add
        events = self.threads[0] + self.threads[1]
        sc = [e for e in events if e.sc is not None]
        if sc:
            add(Distinct(*[e.sc for e in sc]))
        for thread in self.threads:
            ordered = [e for e in thread if e.sc is not None]
            for a, b in zip(ordered, ordered[1:]):
                add(a.sc < b.sc)
            # If a sb x hb y sb b then a strongly happens before b.
            for a in ordered:
                for b in self.threads[1 - a.thread]:
                    if b.sc is not None and b.index > 1 and a.index < len(thread):
                        pred = self.threads[b.thread][b.index - 2]
                        add(Implies(pred.seen > a.index, a.sc < b.sc))

        for loc in sorted({e.location for e in events}):
            accesses = [e for e in events if e.location == loc]
            writes = [e for e in accesses if e.modifies]
            if writes:
                add(Distinct(*[e.pos for e in writes]))
            for w in writes:
                add(w.pos >= 1, w.pos <= len(writes))
            for a, b in combinations(accesses, 2):
                for x, y in ((a, b), (b, a)):
                    # WW, RW, WR and RR coherence. For an RMW the old
                    # value is immediately before its own modification.
                    add(Implies(self.hb(x, y),
                                x.pos < y.pos if y.modifies else x.pos <= y.pos))
                    if x.sc is not None and y.sc is not None:
                        before = x.pos < y.pos
                        if x.modifies and not y.modifies:
                            before = x.pos <= y.pos
                        add(Implies(before, x.sc < y.sc))

        for thread in self.threads:
            seen = 0
            for e in thread:
                if e.read is not None:
                    source = e.pos - int(e.modifies)
                    choices = [And(source == 0, e.read == self.initial[e.location])]
                    for w in events:
                        if w is e or not w.modifies or w.location != e.location:
                            continue
                        rf = source == w.pos
                        choices.append(And(rf, e.read == w.write))
                        add(Implies(rf, ~self.hb(e, w) if e.thread != w.thread
                                    else e.index > w.index))
                        # All RMWs acquire and release, so a release sequence
                        # through RMWs is also covered by transitive HB.
                        if w.thread != e.thread and w.order != "relaxed":
                            seen = If(And(rf, seen < w.index), w.index, seen)
                            if w.sc is not None:
                                add(Implies(rf, w.sc < e.sc))
                    add(Or(*choices))
                add(e.seen == seen)
                seen = e.seen
        for a in self.threads[0]:
            for b in self.threads[1]:
                add(Or(a.seen < b.index, b.seen < a.index))
        return self.solver
