// Two versioned cells, eight reader slots and two history entries per cell.
#include "common.h"

enum branch { UNCONFIRMED, HISTORICAL, FULL, REUSED, RECOVERED, PROMOTION_LOST, PROMOTED };

struct interval {
    _Atomic version from, until;
    _Atomic uint32_t value;
};

struct cell {
    _Atomic uint32_t value;
    _Atomic version from;
    struct interval history[2];
};

#ifdef WARM
// At version 6, three confirmed readers are still active. Only y has changed.
static _Atomic version seq = 6, readers[8] = {2, 4, 6};
static struct cell cells[2] = {{10, 2}, {60, 6, {{2, 4, 20}, {4, 6, 40}}}};
#else
static _Atomic version seq = 2, readers[8];
static struct cell cells[2] = {{10, 2}, {20, 2}};
#endif

static bool register_reader(version start, unsigned *index)
{
    for (unsigned i = 0; i < 8; ++i) {
        version empty = 0;
        if (atomic_compare_exchange_strong(&readers[i], &empty, start)) {
            if (atomic_load(&seq) == start) {
                *index = i;
                return true;
            }
            atomic_store(&readers[i], 0);
            REACHED(UNCONFIRMED);
            return false;
        }
    }
    return false;
}

static bool read_cell(unsigned slot, version start, bool registered, uint32_t expected)
{
    struct cell *c = &cells[slot];
    version s = start;
    _Atomic uint32_t *word = &c->value;
    if (registered) {
        s = atomic_load(&seq);
        if (s & 1)
            return false;
        if (atomic_load(&c->from) > start) {
            word = NULL;
            for (unsigned i = 0; i < 2; ++i) {
                struct interval *old = &c->history[i];
                version from = atomic_load(&old->from);
                if (from && from <= start && start < atomic_load(&old->until)) {
                    word = &old->value;
                    break;
                }
            }
            if (!word)
                return false;
#ifdef IGNORE_HISTORY
            word = &c->value;
#endif
        }
    }
    uint32_t candidate = atomic_load(word);
    if (atomic_load(&seq) != s)
        return false;
    assert(candidate == expected);
    if (start < s && slot == 1)
        REACHED(HISTORICAL);
    return true;
}

struct save {
    version from;
    unsigned index;
    uint32_t value;
};

static bool protected(version *stamps, version from, version until)
{
    for (unsigned i = 0; i < 8; ++i)
        if (from <= stamps[i] && stamps[i] < until)
            return true;
    return false;
}

static bool plan(struct cell *c, struct save *save, version *stamps)
{
    version from = atomic_load(&c->from);
    if (!protected(stamps, from, (version)-1))
        return true;
    for (unsigned i = 0; i < 2; ++i) {
        struct interval *old = &c->history[i];
        version prior = atomic_load(&old->from);
        if (!prior || !protected(stamps, prior, atomic_load(&old->until))) {
            save->from = from;
            save->index = i;
            save->value = atomic_load(&c->value);
            return true;
        }
    }
    return false;
}

enum outcome { LOST, EXHAUSTED, SUCCESS };

static enum outcome publish(version start, uint32_t x, uint32_t y)
{
    version expected = start;
    if (!atomic_compare_exchange_strong(&seq, &expected, start + 1))
        return LOST;
    version stamps[8];
    bool any = false;
    for (unsigned i = 0; i < 8; ++i) {
        stamps[i] = atomic_load(&readers[i]);
        any |= stamps[i] != 0;
    }
    struct save saves[2] = {0};
    if (any) {
        for (unsigned i = 0; i < 2; ++i) {
            if (!plan(&cells[i], &saves[i], stamps)) {
                atomic_store(&seq, start);
                assert(i == 1 && saves[0].from == 2);
                REACHED(FULL);
                return EXHAUSTED;
            }
        }
    }
    for (unsigned i = 0; i < 2; ++i) {
        struct save *save = &saves[i];
        if (save->from) {
            struct interval *old = &cells[i].history[save->index];
            atomic_store(&old->from, save->from);
            atomic_store(&old->until, start + 2);
            atomic_store(&old->value, save->value);
        }
        atomic_store(&cells[i].value, i == 0 ? x : y);
        atomic_store(&cells[i].from, start + 2);
    }
    atomic_store_explicit(&seq, start + 2, PUBLISH);
#ifdef WARM
    if (saves[1].from == 6 && saves[1].index == 0)
        REACHED(REUSED);
#endif
    return SUCCESS;
}

static bool updated, promoted;
static version writer_start;

static void *writer(void *unused)
{
    version s = atomic_load(&seq);
    if (s & 1)
        return NULL;
    enum outcome result = publish(s, 18, 80);
#ifdef WARM
    // A write conflict enables registration for the next attempt.
    if (result == EXHAUSTED) {
        unsigned index;
        s = atomic_load(&seq);
        assert(s == 6);
        bool registered = register_reader(s, &index);
        assert(registered);
        atomic_store(&readers[index], 0);
        assert(atomic_load(&seq) == s);
        result = publish(s, 18, 80);
        if (result == SUCCESS)
            REACHED(RECOVERED);
    }
#endif
    updated = result == SUCCESS;
    writer_start = s;
    return NULL;
}

static void *reader(void *unused)
{
#ifdef WARM
    version s = 6;
    unsigned index = 2;
    uint32_t x = 10, y = 60;
#else
    version s = atomic_load(&seq);
    unsigned index;
    if ((s & 1) || !register_reader(s, &index))
        return NULL;
    uint32_t x = s == 2 ? 10 : 18, y = s == 2 ? 20 : 80;
#endif
    bool first = read_cell(0, s, true, x);
#ifdef PROMOTE
    atomic_store(&readers[index], 0);
    if (!first)
        return NULL;
    if (atomic_load(&seq) != s) {
        REACHED(PROMOTION_LOST);
        return NULL;
    }
    if (read_cell(1, s, false, y) && publish(s, 19, 90) == SUCCESS) {
        promoted = true;
        REACHED(PROMOTED);
    }
#else
    if (first)
        read_cell(1, s, true, y);
    atomic_store(&readers[index], 0);
#endif
    return NULL;
}

#ifdef WARM
static void *depart(void *unused)
{
    read_cell(1, 2, true, 20);
    atomic_store(&readers[0], 0);
    return NULL;
}
#endif

int main(void)
{
    pthread_t a, b;
    pthread_create(&a, NULL, writer, NULL);
    pthread_create(&b, NULL, reader, NULL);
#ifdef WARM
    pthread_t c;
    pthread_create(&c, NULL, depart, NULL);
    pthread_join(c, NULL);
#endif
    pthread_join(a, NULL);
    pthread_join(b, NULL);
#ifdef WARM
    bool found = read_cell(1, 4, true, 40);
    assert(found);
    atomic_store(&readers[1], 0);
    assert(atomic_load(&seq) == (updated ? 8 : 6));
    assert(atomic_load(&cells[0].value) == (updated ? 18 : 10));
    assert(atomic_load(&cells[1].value) == (updated ? 80 : 60));
    if (!updated) {
        assert(atomic_load(&cells[0].from) == 2);
        assert(atomic_load(&cells[1].from) == 6);
        assert(atomic_load(&cells[0].history[0].from) == 0);
        assert(atomic_load(&cells[1].history[0].from) == 2);
    }
#else
    assert(updated || promoted);
    assert(atomic_load(&seq) == 2 + 2 * (updated + promoted));
    uint32_t x = atomic_load(&cells[0].value);
    uint32_t y = atomic_load(&cells[1].value);
    if (updated && (!promoted || writer_start == 4))
        assert(x == 18 && y == 80);
    else
        assert(x == 19 && y == 90);
#endif
    for (unsigned i = 0; i < 8; ++i)
        assert(atomic_load(&readers[i]) == 0);
    return 0;
}
