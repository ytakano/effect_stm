"""MØD's causal stochastic simulator with on-demand polymer rule application."""

import contextlib
import math
import os
import time

from models import TIMES, observation, require


@contextlib.contextmanager
def quiet_seed():
    # MØD prints both its initial seed and each reseed on C++ stdout.
    saved = os.dup(1)
    try:
        with open(os.devnull, "w") as sink:
            os.dup2(sink.fileno(), 1)
            yield
    finally:
        os.dup2(saved, 1)
        os.close(saved)


with quiet_seed():
    import mod


Simulator = mod.causality.Simulator


def node(i, label):
    return f'node [ id {i} label "{label}" ] '


def edge(i, j, label="L"):
    return f'edge [ source {i} target {j} label "{label}" ] '


def graph(body):
    return mod.Graph.fromGMLString(f"graph [ {body} ]", add=False)


def rewrite(name, lhs, rhs):
    body = f"rule [ left [ {lhs} ] right [ {rhs} ] ]"
    return mod.Rule.fromGMLString(body, name=name, add=False)


def polymer(m):
    # Unique root and distinct L/R edge labels distinguish every vertex by
    # its root path. Each vacant slot therefore has a unique product, and
    # only copies of the entire component contribute extra multiplicity.
    units = [node(i, ("R" if not i else "T") + str(int(i + 1 < m.length)))
             for i in range(m.length)]
    links = [edge(i, i + 1) for i in range(m.length - 1)]
    initial = {graph("".join(units + links)): m.roots, graph(node(0, "F")): m.n // 2}
    rules = []
    for parent in ("R", "T"):
        for bits in range(1 << m.d):
            for k in range(m.d):
                if bits & (1 << k):
                    continue
                separate = node(0, parent + str(bits)) + node(1, "F")
                joined = (node(0, parent + str(bits | (1 << k))) + node(1, "T0")
                          + edge(0, 1, "LR"[k]))
                rules.append(rewrite("attach", separate, joined))
                rules.append(rewrite("detach", joined, separate))
    return initial, rules, dict(attach=1 / m.n, detach=1.0)


def small_social():
    a, b, c = node(0, "V0"), node(1, "V1"), node(2, "V0")
    pair = a + b + edge(0, 1)
    initial = {graph(pair): 1, graph(c): 1}
    rules = [
        rewrite("imitate", pair, a + node(1, "V0") + edge(0, 1)),
        rewrite("imitate", pair, node(0, "V1") + b + edge(0, 1)),
        rewrite("rewire", pair + c, a + b + c + edge(0, 2)),
    ]
    return initial, rules, dict(imitate=0.25, rewire=1 / 12)


def fixed_social(m):
    # The immutable graph can be compiled to a static derivation graph,
    # one reaction per direction and discordant opinion pair.
    require(m.prob == 0, "MØD fixed graph required")
    species = [[graph(node(0, f"V{i}_{x}")) for x in range(2)] for i in range(m.n)]
    initial = {species[i][x]: 1 for i, x in enumerate(m.opinions)}

    def expand(builder, subset, universe):
        for i, j in m.edges:
            for a, b in ((i, j), (j, i)):
                for x in (0, 1):
                    partner = species[b][1 - x]
                    reaction = mod.Derivations()
                    reaction.left = [species[a][x], partner]
                    reaction.right = [species[a][1 - x], partner]
                    builder.addDerivation(reaction, mod.IsomorphismPolicy.Check)
        return False

    return initial, expand, (0.5, True)


def forest_components(sim):
    for v in sim.dg.vertices:
        count = sim.state(v)
        if not count:
            continue
        labels = {a.id: a.stringLabel for a in v.graph.vertices}
        if labels == {0: "F"}:
            yield count, ["free"], []
            continue
        roots = [i for i, label in labels.items() if label.startswith("R")]
        require(len(roots) == 1, "missing or duplicate MØD root")
        states = ["root" if i == roots[0] else "tree" for i in range(len(labels))]
        adjacency = [[] for _ in labels]
        for bond in v.graph.edges:
            i, j = bond.source.id, bond.target.id
            slot = "LR".index(bond.stringLabel)
            adjacency[i].append((j, slot))
            adjacency[j].append((i, slot))
        stack = [(roots[0], None)]
        directed = []
        seen = set()
        while stack:
            p, prev = stack.pop()
            require(p not in seen, "MØD cycle")
            seen.add(p)
            mask = 0
            for i, slot in adjacency[p]:
                if i != prev:
                    directed.append((p, slot, i))
                    stack.append((i, p))
                    mask |= 1 << slot
            expected = ("R" if prev is None else "T") + str(mask)
            require(labels[p] == expected, "invalid MØD vacancy mask")
        yield count, states, directed


def decode(m, sim):
    if m.d:
        return m.forest(forest_components(sim))
    opinions = {}
    for v in sim.dg.vertices:
        if sim.state(v):
            require(sim.state(v) == 1, "duplicate vertex")
            label, value = next(iter(v.graph.vertices)).stringLabel[1:].split("_")
            require(int(label) not in opinions, "duplicate opinion")
            opinions[int(label)] = int(value)
    return m.social(opinions)


def build(m, activity=None):
    if not m.small and not m.d:
        initial, expand, rate = fixed_social(m)
    else:
        initial, rules, rates = polymer(m) if m.d else small_social()
        expand = Simulator.ExpandByStrategy(rules)

        def rate(e):
            return sum(rates[r.name] for r in e.rules), True

    def checked_draw(total):
        activity.append(total)
        return Simulator.DrawTimeExponential()(total)

    return Simulator(initialState=initial, expandNetwork=expand,
                     draw=Simulator.DrawMassAction(reactionRate=rate),
                     drawTime=checked_draw if activity is not None else None)


def simulate(m, seed, observe=False):
    start = time.perf_counter_ns()
    with quiet_seed():
        mod.rngReseed(seed)
    if m.small:
        activity = []
        sim = build(m, activity)
        sim.simulate(iterations=1)
        require(len(sim.trace) == 1 and sim.time > 0, "missing first event")
        total = (7 / 12, 1.5, 2.5)[m.d]
        require(len(activity) == 1 and math.isclose(activity[0], total), "invalid rate")
        rule, = sim.trace[0].action.edge.rules
        return dict(seed=seed, kind=rule.name, time=sim.time)
    sim = build(m)
    ready = time.perf_counter_ns()
    points = []
    elapsed = 0
    prev = 0
    for t in TIMES if observe else (100,):
        begin = time.perf_counter_ns()
        sim.simulate(time=t - prev, advanceToEndTime=True, keepNetworkOpen=t < 100)
        elapsed += time.perf_counter_ns() - begin
        prev = t
        require(not len(sim.trace) or sim.trace[len(sim.trace) - 1].time <= t, "overshoot")
        state = decode(m, sim)
        points.append(observation(t, state))
    return dict(changes=len(sim.trace), observations=points, state_hash=state["state_hash"],
                process_ns=elapsed, init_ns=ready - start, tool_nulls=0,
                species=sim.dg.numVertices, reactions=sim.dg.numEdges)
