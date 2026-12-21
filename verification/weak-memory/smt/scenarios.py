"""Fixed paths for two workers, with explicit counter limits on recovery."""

from z3 import Int, Or

from memory import Graph

SITES = ("global", "tl2", "norec", "dctl", "dcotl", "multiverse",
         "2plsf-release", "2plsf-segmented")
DCTL = ("dctl", "dcotl")
LOCKED = 2**32 - 1


def initial(site, x=60, y=40):
    return dict(x=x, y=y, lock=0, lx=0, ly=0, vx=0, vy=0, rx=0, ry=0,
                seq=2 if site == "multiverse" else 0, clock=int(site in DCTL),
                current=1, users=0)


class Attempt:
    def __init__(self, graph, t, site, order, segmented, manager=False):
        self.g, self.t, self.site = graph, t, site
        self.pl = site.startswith("2plsf")
        self.add = graph.solver.add
        self.order = order
        self.segmented = segmented
        self.segmented_publish = segmented or manager
        self.bit = 1 << t
        self.reads = {}
        self.stamps = {}
        if segmented:
            self.add(self.load("current") == 1)
            count = self.load("users")
            self.add(Or(count == 0, count == 1))
            self.cas("users", count, count + 1)
            self.add(self.load("current") == 1)
        if site == "global":
            self.cas("lock", 0, 1)
        elif site in ("norec", "multiverse"):
            self.start = self.load("seq")
            self.add(self.start % 2 == 0)
        elif not self.pl:
            self.start = self.load("clock")

    def load(self, loc):
        return self.g.load(self.t, loc)

    def cas(self, loc, old, new):
        self.g.rmw(self.t, loc, old, new)

    def store(self, loc, value, publish=False):
        self.g.store(self.t, loc, value, self.order if publish else "sc")

    def mask(self, k, arrive):
        # OR and AND are each one RMW. The other worker's bit is independent.
        old = Int(f"mask_{self.t}_{k}_{arrive}")
        bit = 0 if arrive else self.bit
        self.add(Or(old == bit, old == bit + (3 ^ self.bit)))
        self.cas("r" + k, old, old + self.bit if arrive else old - self.bit)

    def read(self, k, refresh=False):
        lock = "l" + k
        if self.site == "tl2":
            before = self.load(lock)
            value = self.load(k)
            self.add(self.load(lock) == before, before % 2 == 0,
                     before <= 2 * self.start)
            self.stamps[k] = before
        elif self.site in DCTL:
            owner = self.load(lock)
            value = self.load(k)
            self.add(owner != LOCKED, self.load(lock) == owner)
            version = self.load("v" + k)
            self.add(Or(owner == self.t + 1, version < self.start))
            self.stamps[k] = (owner, version)
        elif self.pl:
            seen = self.load("r" + k)
            self.add(Or(seen == 0, seen == (3 ^ self.bit)))
            self.mask(k, True)
            self.add(self.load(lock) == 0)
            value = self.load(k)
        else:
            value = self.load(k)
            if refresh:
                if self.site != "norec":
                    raise ValueError(self.site)
                self.add(self.load("seq") != self.start)
                self.start = self.load("seq")
                self.add(self.start % 2 == 0)
                for loc, previous in self.reads.items():
                    self.add(self.load(loc) == previous)
                self.add(self.load("seq") == self.start)
                value = self.load(k)
            if self.site != "global":
                self.add(self.load("seq") == self.start)
        self.reads[k] = value
        return value

    def finish(self, writes):
        if self.site == "global":
            for k, v in writes.items():
                self.store(k, v)
            self.store("lock", 0, True)
        elif self.pl:
            for k in writes:
                self.cas("l" + k, 0, self.bit)
                self.add(self.load("r" + k) == (self.bit if k in self.reads else 0))
            for k, v in writes.items():
                self.store(k, v)
            for k in writes:
                self.store("l" + k, 0, self.segmented_publish == (self.site == "2plsf-segmented"))
            for k in self.reads:
                self.mask(k, False)
        elif writes and self.site in ("multiverse", "norec"):
            self.cas("seq", self.start, self.start + 1)
            for k, v in writes.items():
                self.store(k, v)
            self.store("seq", self.start + 2, True)
        elif writes:
            self.versioned_commit(writes)
        if self.segmented:
            old = Int(f"leave_{self.t}")
            self.add(Or(old == 1, old == 2))
            self.cas("users", old, old - 1)

    def versioned_commit(self, writes):
        saved = {}
        for k in sorted(writes):
            loc = "l" + k
            old = self.load(loc)
            if self.site == "tl2":
                self.add(old % 2 == 0)
                self.cas(loc, old, old + 1)
                saved[k] = old
            else:
                self.add(old != LOCKED)
                self.cas(loc, old, LOCKED)
                ver = self.load("v" + k)
                if self.site == "dctl":
                    self.add(Or(old == self.t + 1, ver < self.start))
                saved[k] = (old, ver)
        if self.site == "tl2":
            clock = self.load("clock")
            self.cas("clock", clock, clock + 1)
        for k, stamp in self.stamps.items():
            word = self.load("l" + k)
            if self.site == "tl2":
                if k in saved:
                    self.add(word == saved[k] + 1, saved[k] == stamp)
                else:
                    self.add(word == stamp)
            else:
                if k in saved:
                    self.add(word == LOCKED)
                    pair = saved[k]
                else:
                    pair = (word, self.load("v" + k))
                self.add(pair[0] == stamp[0], pair[1] == stamp[1])
        if self.site in DCTL:
            clock = self.load("clock")
        for k, v in writes.items():
            self.store(k, v)
            if self.site in DCTL:
                self.store("v" + k, clock)
        for k in writes:
            new = self.t + 1 if self.site in DCTL else 2 * (clock + 1)
            self.store("l" + k, new, True)


def updates(site, order, segmented, skew, both):
    g = Graph(initial(site, int(skew), int(skew)))
    for t in range(2 if both else 1):
        tx = Attempt(g, t, site, order, segmented)
        own = "xy"[t] if skew else "x"
        g.solver.add(tx.read(own) == int(skew))
        if skew:
            g.solver.add(tx.read("yx"[t]) == 1)
        tx.finish({own: 0 if skew else 1})
    return g


def pair(site, order, segmented, refresh=0, reverse=False, retry=False):
    a, b = (30, 70) if reverse else (60, 40)
    g = Graph(initial(site, a, b))
    writer = Attempt(g, 0, site, order, segmented)
    writer.finish({"x": 90 - a, "y": 110 - b})
    if retry:
        # First DCTL/DCOTL attempt rejects a peer's same-tick stamp.
        failed = Attempt(g, 1, site, order, segmented)
        g.solver.add(failed.load("lx") == 1)
        failed.load("x")
        g.solver.add(failed.load("lx") == 1, failed.load("vx") == failed.start)
        g.solver.add(failed.load("clock") == 1)
        failed.cas("clock", 1, 2)
        failed.finish({})
    reader = Attempt(g, 1, site, order, segmented)
    x = reader.read("x", refresh == 1)
    y = reader.read("y", refresh == 2)
    reader.finish({})
    # Check the prefix ending at the second read, including an eventual abort.
    return g, x, y


def recovery(site, order, segmented, width):
    """Failed publish followed by access to the first cell from a fresh attempt."""
    g = Graph(initial(site))
    tx = Attempt(g, 0, site, order, segmented)
    if site == "global":
        tx.finish({})
    elif site == "tl2":
        tx.cas("lx", 0, 1)
        # Exhausted clock, modeled by a changed initial state.
        g.initial["clock"] = 2**(width - 1) - 1
        g.solver.add(tx.load("clock") == g.initial["clock"])
        tx.store("lx", 0)
        tx.finish({})
    elif site in DCTL:
        tx.cas("lx", 0, LOCKED)
        g.solver.add(tx.load("vx") == 0)
        g.initial["clock"] = 2**width - 1
        g.solver.add(tx.load("clock") == g.initial["clock"])
        tx.store("lx", 0)
        tx.finish({})
    elif tx.pl:
        # The other participant holds y. Project a failed second acquisition.
        g.rmw(1, "ly", 0, 2)
        tx.cas("lx", 0, 1)
        g.solver.add(tx.load("rx") == 0, tx.load("ly") == 2)
        tx.store("lx", 0, site == "2plsf-release")
        tx.finish({})
    else:
        # Both NOrec and Multiverse reject the increment before acquisition.
        g.initial["seq"] = 2**width - 2
        tx.finish({})
    # Same participant starts afresh. Scratch contents are outside this graph.
    again = Attempt(g, 0, site, order, segmented)
    return g, again.read("x")


def publication(site, order, fail, retry):
    """Stage a segment, commit its header and then switch the table word."""
    g = Graph(dict(initial(site), cell=0))
    g.store(0, "cell", 17)
    tx = Attempt(g, 0, site, order, False, manager=True)
    if fail:
        tx.finish({})
        if retry:
            g.store(0, "cell", 23)
            tx = Attempt(g, 0, site, order, False, manager=True)
    if not fail or retry:
        tx.finish({"x": 2})
        g.store(0, "current", 3 if retry else 2)
    # The staged cell is queried only if a new snapshot has been confirmed.
    snapshot = g.load(1, "current")
    g.solver.add(g.load(1, "users") == 0)
    g.rmw(1, "users", 0, 1)
    g.solver.add(g.load(1, "current") == snapshot)
    return g, snapshot, None if fail and not retry else g.load(1, "cell")


def retirement():
    # A reader registered on the old generation has not yet dropped its guard.
    g = Graph({"current": 1, "users": 0})
    g.solver.add(g.load(0, "current") == 1, g.load(0, "users") == 0)
    g.rmw(0, "users", 0, 1)
    confirmed = g.load(0, "current")
    g.store(1, "current", 2)
    count = g.load(1, "users")
    return g, confirmed, count


def busy_after_commit(order, exact=False):
    """Two successful TL2 requests, each followed by reading the peer's lock."""
    g = Graph(initial("tl2"))
    for t, k in enumerate("xy"):
        writer = Attempt(g, t, "tl2", order, False)
        writer.finish({k: 100})
        reader = Attempt(g, t, "tl2", order, False)
        peer = "yx"[t]
        # Both first loads still see the other's locked word. The internal
        # candidate must be discarded regardless of the final metadata load.
        g.solver.add(reader.load("l" + peer) == 1)
        value = reader.load(peer)
        after = reader.load("l" + peer)
        if exact:
            # Replay the reads-from choices of GenMC's first witness.
            g.solver.add(writer.start == 1 - t, reader.start == 2, after == 1,
                         value == (40 if t == 0 else 100))
    return g


def handover():
    """Last user exits, issuer retires and reuses K with a new generation."""
    g = Graph({"current": 1, "users": 0})
    g.solver.add(g.load(0, "current") == 1, g.load(0, "users") == 0)
    g.rmw(0, "users", 0, 1)
    g.solver.add(g.load(0, "current") == 1)
    g.rmw(0, "users", 1, 0)
    g.store(1, "current", 2)
    g.solver.add(g.load(1, "users") == 0)
    g.store(1, "current", 3)
    g.solver.add(g.load(0, "current") == 3)
    g.rmw(0, "users", 0, 1)
    return g, g.load(0, "current")


def global_try(order, segmented, abandon):
    """Second attempt after abort or commit. The first worker must acquire first."""
    g = Graph(initial("global"))
    tx = Attempt(g, 0, "global", order, segmented)
    tx.finish({} if abandon else {"x": 30, "y": 70})
    reader = Attempt(g, 1, "global", order, segmented)
    # Constrain modification order, without inserting synchronization.
    first = next(e for e in g.threads[0] if e.location == "lock")
    g.solver.add(first.pos == 1)
    x, y = reader.read("x"), reader.read("y")
    reader.finish({})
    return g, x, y


def delayed_registration():
    """An old attempt resumes after logical retirement and reuse of the same K."""
    g = Graph({"current": 1, "users": 0})
    g.solver.add(g.load(0, "current") == 1, g.load(0, "users") == 0)
    g.rmw(0, "users", 0, 1)
    confirmed = g.load(0, "current")
    g.store(1, "current", 2)
    g.solver.add(g.load(1, "users") == 0)
    g.store(1, "current", 3)
    # Select an SC order where re-publication precedes the late registration.
    g.solver.add(g.threads[1][-1].sc < g.threads[0][2].sc)
    return g, confirmed


def staged_link(*, broken_bound=False):
    """A bad offset reaches a still-staged second segment only with a wrong bound."""
    g = Graph({"current": 1, "users": 0, "link": 4, "staged": 0})
    # Inject an out-of-range link at offset 4, one past a four-word segment.
    # The manager stages, aborts and takes the allocation back. No table switch.
    g.store(0, "staged", 1)
    g.store(0, "staged", 0)
    published = g.load(1, "current")
    g.solver.add(g.load(1, "users") == 0)
    g.rmw(1, "users", 0, 1)
    g.solver.add(g.load(1, "current") == published)
    offset = g.load(1, "link")
    # Model attempted access to descriptor 1. A reader must check the
    # snapshot's length, not the capacity of the backing array.
    length = 2 if broken_bound else published
    g.solver.add(offset / 4 < length)
    return g, g.load(1, "staged")
