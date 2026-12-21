// One worker updates a pair twice. The other copies x to z after reading both.
#include "common.h"

enum branch { REFRESH, DIFFERENT, SECOND_LOSS, ROUND_TRIP, SECOND_LIMIT };
static _Atomic version seq;
static _Atomic uint32_t data[3] = {60, 40, 0};
static unsigned transfers;
static uint32_t copied;

#ifdef SAME_FIRST
#define FIRST_X 60
#else
#define FIRST_X 30
#endif
#ifdef LIMITED
#define LIMIT 2
#else
#define LIMIT ((version)-1 - 1)
#endif

struct tx {
    version snapshot;
    unsigned count;
    uint32_t seen[2];
};

static bool refresh(struct tx *t)
{
    version s = atomic_load(&seq);
    if (s & 1)
        return false;
    for (unsigned i = 0; i < t->count; ++i) {
        if (atomic_load(&data[i]) != t->seen[i]) {
            REACHED(DIFFERENT);
            return false;
        }
    }
    if (atomic_load(&seq) != s)
        return false;
    t->snapshot = s;
    return true;
}

static bool read_next(struct tx *t)
{
    unsigned i = t->count;
    uint32_t candidate = atomic_load(&data[i]);
    if (atomic_load(&seq) != t->snapshot) {
        if (!refresh(t))
            return false;
#ifndef KEEP_STALE
        uint32_t previous = candidate;
        candidate = atomic_load(&data[i]);
#endif
        if (atomic_load(&seq) != t->snapshot)
            return false;
#ifndef KEEP_STALE
        if (candidate != previous)
            REACHED(REFRESH);
#endif
    }
#ifndef PAIR_ONLY
    // No other writer can have published here except the transfer worker.
    uint32_t x = t->snapshot == 2 ? FIRST_X : 60;
    uint32_t expected = i == 0 ? x : 100 - x;
    assert(candidate == expected);
#endif
    t->seen[t->count++] = candidate;
    return true;
}

static bool acquire(struct tx *t)
{
    version old = t->snapshot;
    if (old >= LIMIT)
        return false;
    version expected = old;
    if (atomic_compare_exchange_strong(&seq, &expected, old + 1))
        return true;
    if (!refresh(t))
        return false;
    if (t->snapshot >= LIMIT) {
        REACHED(SECOND_LIMIT);
        return false;
    }
    expected = t->snapshot;
    if (!atomic_compare_exchange_strong(&seq, &expected, t->snapshot + 1)) {
        if (t->count == 2)
            REACHED(SECOND_LOSS);
        return false;
    }
    if (t->count == 2 && old == 0 && t->snapshot == 4)
        REACHED(ROUND_TRIP);
    return true;
}

static void *transfer(void *unused)
{
    for (unsigned i = 0; i < 2; ++i) {
        struct tx t = {.snapshot = atomic_load(&seq)};
        if ((t.snapshot & 1) || !acquire(&t))
            break;
        uint32_t x = i == 0 ? FIRST_X : 60;
        atomic_store(&data[0], x);
        atomic_store(&data[1], 100 - x);
        atomic_store_explicit(&seq, t.snapshot + 2, PUBLISH);
        ++transfers;
    }
    return NULL;
}

static void *copy(void *unused)
{
    struct tx t = {.snapshot = atomic_load(&seq)};
    if ((t.snapshot & 1) || !read_next(&t) || !read_next(&t))
        return NULL;
    assert(t.seen[0] + t.seen[1] == 100);
    if (acquire(&t)) {
#ifndef PAIR_ONLY
        assert(t.seen[0] == (t.snapshot == 2 ? FIRST_X : 60));
#endif
        atomic_store(&data[2], t.seen[0]);
        atomic_store_explicit(&seq, t.snapshot + 2, PUBLISH);
        copied = t.seen[0];
    }
    return NULL;
}

int main(void)
{
    pthread_t a, b;
    pthread_create(&a, NULL, transfer, NULL);
    pthread_create(&b, NULL, copy, NULL);
    pthread_join(a, NULL);
    pthread_join(b, NULL);
    assert(atomic_load(&seq) == 2 * (transfers + (copied != 0)));
    uint32_t x = transfers == 1 ? FIRST_X : 60;
    assert(atomic_load(&data[0]) == x);
    assert(atomic_load(&data[1]) == 100 - x);
    assert(atomic_load(&data[2]) == copied);
    return 0;
}
