"""Independent checks for the five controls taken from reuse/probe.rs."""
from typing import NamedTuple

from ..records import encode, integer, require
from . import design


class Case(NamedTuple):
    case: str
    n: int
    period: int
    read_cap: int
    count: int

    @property
    def update(self):
        return self.case in ("ascending-64", "duplicate-64")


CASES = (
    Case("wide-unique-8", 8, 8, 64, 60000),
    Case("wide-cycle-8", 8, 4, 64, 60000),
    Case("pending-64", 64, 32, 64, 1500),
    Case("ascending-64", 64, 64, 128, 600),
    Case("duplicate-64", 64, 32, 128, 600),
)


def columns(case):
    # Include reads served by pending writes in the logical DSL read count.
    per_index = 4 if case.update else 2 if case.case == "pending-64" else 1
    return dict(case=case.case, reads=per_index * case.n, read_cap=case.read_cap,
                write_cap=64, mask="", period=case.period)


def diagnostics(case, reuse):
    """Replay logical addresses, including the modulo-64 filter and positional predictions."""
    reads, writes, seen = [], [], set()
    d = dict(slot=0, slot_hits=0, position_hits=0, pending=0, link=0, rereads=0,
             revalidate=0, revalidate_calls=0, loop_prepared=0, loop_extensions=0, prefetched=0)

    def pending(slot):
        # Each case appends new write addresses in ascending order.
        if writes and slot <= writes[-1]:
            for address in writes:
                d["pending"] += 1
                if address == slot:
                    return True
        return False

    def read(slot, position=None):
        if pending(slot):
            return
        predicted = position is not None and position < len(reads)
        d["slot"] += int(predicted)
        matched = predicted and reads[position] == slot
        d["position_hits"] += int(matched)
        if not matched and slot % 64 in seen:
            d["slot"] += reads.index(slot) + 1 if slot in reads else len(reads)
        repeated = slot in reads
        d["slot_hits"] += int(repeated)
        if matched or (repeated and reuse):
            d["rereads"] += 1
        else:
            d["revalidate_calls"] += 1
            d["revalidate"] += len(reads)
        if not repeated:
            reads.append(slot)
            seen.add(slot % 64)

    def write(slot):
        if not pending(slot):
            # Updates carry the exact preceding read position. Blind output
            # writes can collide with a key but never have a read dependency.
            if slot % 64 in seen:
                d["link"] += 1 if case.update else len(reads)
            writes.append(slot)

    if case.update:
        for i in range(case.n):
            read(64 + i)
            read(i % case.period)
        for i in range(case.n):
            read(64 + i, 2 * i)
            read(i % case.period, 2 * i + 1)
            write(i % case.period)
    else:
        for i in range(case.n):
            read(i % case.period)
            if case.case == "pending-64":
                write(64 + i)
                read(64 + i)
    d.update(slot_first=len(reads), cas_attempts=len(writes), finalize=len(reads) if writes else 0)
    d["scanned_entries"] = sum(d[k] for k in ("pending", "slot", "link", "revalidate", "finalize"))
    return d


def expected(case, arm, timed):
    requests = case.count if timed else 1
    if case.update:
        # Both passes see prior requests' increments. Only the second pass
        # also sees the increments from earlier visits within this request.
        visits = case.n // case.period
        first = case.n * (case.period + 1) + case.n * (visits - 1) // 2
        checksum = requests * (first + case.n * visits * (requests - 1))
    else:
        checksum = requests * (case.n % case.period + 1)
    row = dict(case=case.case, n=case.n, period=case.period, read_cap=case.read_cap,
               write_cap=64, cells=128, trial=arm, mode="time" if timed else "diag",
               requests=requests, checksum=checksum)
    if not timed:
        row.update(diagnostics(case, arm != "ordered"))
    return row


def check(rows, arm, timed):
    require(arm in design.ARMS["leading"] and len(rows) == len(CASES), "invalid dependent series")
    for row, case in zip(rows, CASES, strict=True):
        ref = expected(case, arm, timed)
        require(isinstance(row, dict), "invalid dependent row")
        if timed:
            require(integer(row.get("elapsed_ns")) and row["elapsed_ns"] > 0, "invalid duration")
            ref.update(elapsed_ns=row["elapsed_ns"])
        require(encode(row) == encode(ref), f"wrong dependent row {row}")
