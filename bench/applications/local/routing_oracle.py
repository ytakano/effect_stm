"""Reconstruct routing proposals and their distinct distance indices without STM logs."""
from functools import lru_cache
import hashlib
import struct
from typing import NamedTuple


def random_words(seed):
    """Independent SplitMix64 stream for reconstructing the recorded routing proposals."""
    mask = (1 << 64)-1
    state = seed
    while True:
        state = (state + 0x9e3779b97f4a7c15) & mask
        x = state
        x = ((x ^ (x >> 30)) * 0xbf58476d1ce4e5b9) & mask
        x = ((x ^ (x >> 27)) * 0x94d049bb133111eb) & mask
        yield x ^ (x >> 31)


def shuffle(rng, items):
    for n in range(len(items), 1, -1):
        threshold = (1 << 64) % n
        x = next(rng)
        while x < threshold:
            x = next(rng)
        j = x % n
        items[n-1], items[j] = items[j], items[n-1]


def batch(rng):
    vehicles = list(range(512))
    shuffle(rng, vehicles)
    return [(a, b, next(rng), next(rng)) for a, b in zip(vehicles[::2], vehicles[1::2], strict=True)]


class Distances(NamedTuple):
    distinct: int
    accepted: int
    triangles: int
    trace: str


@lru_cache(maxsize=64)
def distances(width, shape, rounds, initial_seed, seed):
    """Return total D and decision digest, including distances on rejected proposals."""
    initial = random_words(initial_seed)
    ids = list(range(1, 512*width+1))
    shuffle(initial, ids)
    visits = [(v % 256, 1+11*(i % width)+next(initial) % 16) for i, v in enumerate(ids)]
    routes = [visits[i:i+width] for i in range(0, len(visits), width)]
    window = {"tight": 12, "loose": 96}[shape]

    def cost(route, seen):
        total = clock = src = 0
        for dst, opening in [*route, (0, 8192)]:
            seen.add((src, dst))
            travel = 1+abs(src//16-dst//16)+abs(src % 16-dst % 16)
            clock = max(clock+travel, opening)
            total += travel+4*max(0, clock-opening-window)
            src = dst
        return total

    scores = [cost(route, set()) for route in routes]
    rng = random_words(seed)
    trace = hashlib.sha256()
    distinct = accepted = triangles = 0
    for _ in range(rounds):
        for a, b, u, v in batch(rng):
            i, j = u % width, v % width
            left, right = routes[a], routes[b]
            left[i], right[j] = right[j], left[i]
            seen = set()
            lcost, rcost = cost(left, seen), cost(right, seen)
            d = len(seen)
            distinct += d
            triangles += d*(d-1)//2
            gain = max(0, scores[a]+scores[b]-lcost-rcost)
            trace.update(struct.pack("<I", gain))
            if gain:
                accepted += d
                scores[a], scores[b] = lcost, rcost
            else:
                left[i], right[j] = right[j], left[i]
    return Distances(distinct, accepted, triangles, trace.hexdigest())
