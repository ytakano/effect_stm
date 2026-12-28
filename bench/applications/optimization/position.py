"""Speculative entry counts for proposal A, independent of the timed trials.

Only the successful Labyrinth reserve histograms come from measurement.
This models the final attempt's second pass with and without exact positions
saved during the first pass. It does not model the separate hash-index trial,
elapsed time, retry attempts, validation, tentative writes or commit work.
Neither local-search DSL has the two matching loops required by proposal A.
"""
import re

WORDS = 216
ENGINES = ("ss", "ss-grouped")
U16_MAX = (1 << 16) - 1
HISTOGRAM = tuple(f"m{i}" for i in range(WORDS + 1))


def accesses(m, engine):
    """Both passes read candidate index, candidate mask, then grid word.

    Normalize to worker zero and relabel the distinct packed grid words in
    order. Neither renaming changes equality or first-occurrence order. Four
    candidate pairs share an eight-word row. Each grid word is its own head.
    The cell backend has no separate group directory.
    """
    if type(m) is not int or not 0 <= m <= WORDS or engine not in ENGINES:
        raise ValueError("invalid reserve dimensions")
    slots, heads = [], []
    for i in range(m):
        first = WORDS + 2 * i
        slots.extend((first, first + 1, i))
        if engine == "ss-grouped":
            head = WORDS + 8 * (i // 4)
            heads.extend((head, head, i))
    return slots, heads


def encode(position):
    """Use one-based u16 positions. Zero is never evidence of absence."""
    return position + 1 if type(position) is int and 0 <= position < U16_MAX else 0


def lookup(entries, key, hint=0):
    """Return (zero-based position or None, entries compared).

    entries contains only the retained prefix of this attempt. A failed
    in-bounds hint costs one comparison before the ordinary forward search.
    """
    comparisons = 0
    if type(hint) is int and 1 <= hint <= U16_MAX and hint <= len(entries):
        comparisons = 1
        if entries[hint - 1] == key:
            return hint - 1, comparisons
    for position, entry in enumerate(entries):
        comparisons += 1
        if entry == key:
            return position, comparisons
    return None, comparisons


def second_pass(keys):
    """Save one checked position per access, including repeated heads."""
    entries, hints, positions = [], [], {}
    for key in keys:
        if key not in positions:
            positions[key] = len(entries)
            entries.append(key)
        hints.append(encode(positions[key]))

    # All second-pass keys are present, so the ordinary 64-bit negative
    # filters cannot skip a search. Earlier writes touch distinct grid words.
    linear = checked = 0
    for key, hint in zip(keys, hints, strict=True):
        original, scans = lookup(entries, key)
        found, checks = lookup(entries, key, hint)
        if original is None or original != found:
            raise ValueError("position changed the reserve read")
        linear += scans
        checked += checks
    return linear, checked


def count(value):
    # A single diagnostic round contains exactly 64 jobs, some unroutable.
    if isinstance(value, str) and re.fullmatch(r"0|[1-9][0-9]?", value):
        value = int(value)
    if type(value) is not int or not 0 <= value <= 64:
        raise ValueError("invalid reserve count")
    return value


def model(row):
    engine = row["engine"]
    if row["index"] != "none" or row["reread"] not in ("False", False):
        raise ValueError("expected the unmodified baseline")
    if not re.fullmatch("[0-9a-f]{64}", row["input_sha256"]):
        raise ValueError("invalid reserve input hash")
    bins = {k for k in row if re.fullmatch(r"m[+-]?[0-9]+", k)}
    if bins != set(HISTOGRAM):
        raise ValueError("wrong reserve histogram range")
    frequency = [count(row[k]) for k in HISTOGRAM]
    successful = count(row["successful"])
    if not successful or sum(frequency) != successful:
        raise ValueError("wrong number of successful reserves")

    sum_m = slot_linear = slot_checked = group_linear = group_checked = 0
    for m, n in enumerate(frequency):
        if n:
            slots, heads = accesses(m, engine)
            linear, checked = second_pass(slots)
            slot_linear += n * linear
            slot_checked += n * checked
            linear, checked = second_pass(heads)
            group_linear += n * linear
            group_checked += n * checked
            sum_m += n * m
    linear_total = slot_linear + group_linear
    checked_total = slot_checked + group_checked
    # Payload per executing worker at the declared capacity, excluding
    # padding, code, initialization, and any copies made by a future compiler.
    hint_bytes = 2 * 3 * WORDS
    return dict(comparison=row["comparison"], side=row["side"], engine=engine,
                input_sha256=row["input_sha256"], scope="success_second_pass_model",
                successful=successful, sum_m=sum_m, slot_linear=slot_linear,
                slot_checked=slot_checked, group_linear=group_linear, group_checked=group_checked,
                linear_total=linear_total, slot_only_total=slot_checked + group_linear,
                checked_total=checked_total, saved=linear_total - checked_total,
                slot_hint_bytes=hint_bytes,
                both_hint_bytes=hint_bytes * (2 if engine == "ss-grouped" else 1))


def compare(reserve_rows):
    """Produce one modeled total per layout from reserve.csv's A/A left side."""
    selected = {}
    for row in reserve_rows:
        if (row["comparison"], row["side"]) != ("aa", "left"):
            continue
        engine = row["engine"]
        if engine not in ENGINES or engine in selected:
            raise ValueError("unexpected or duplicate baseline engine")
        selected[engine] = model(row)
    if len(selected) != len(ENGINES):
        raise ValueError("missing baseline reserve histogram")
    if len({row["input_sha256"] for row in selected.values()}) != 1:
        raise ValueError("different reserve inputs")
    return [selected[engine] for engine in ENGINES]
