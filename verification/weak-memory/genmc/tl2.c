// Handwritten projection of fixed-store TL2. Each worker makes one attempt.
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>

#if BITS == 32
typedef uint32_t word;
#elif BITS == 64
typedef uint64_t word;
#else
#error Select 32 or 64 bit metadata
#endif

#if CASE == 5
#define INITIAL_X 0
#define INITIAL_Y 0
#elif CASE == 6
#define INITIAL_X 1
#define INITIAL_Y 1
#elif CASE == 7
#ifdef REVERSE
#define INITIAL_X 30
#else
#define INITIAL_X 60
#endif
#define INITIAL_Y (100 - INITIAL_X)
#define NEXT_X (90 - INITIAL_X)
#else
#error Unknown case
#endif

static _Atomic uint32_t value[2] = {INITIAL_X, INITIAL_Y};
static _Atomic word locks[2], clock_word;

enum status { READ_CONFLICT, BUSY, LOCK_CAS, CLOCK_CAS, VALIDATION, UPDATED, READ_ONLY, ABORTED };

struct trace {
    bool returned[2];
    uint32_t observed[2];
    enum status result;
    word reserved;
};

// Only worker i writes history[i]. The checker reads it after joining both.
static struct trace history[2];

static bool read_cell(struct trace *t, unsigned i, word rv, word *version)
{
    word before = atomic_load(&locks[i]);
    uint32_t data = atomic_load(&value[i]);
    word after = atomic_load(&locks[i]);
    if (before != after || (before & 1) || (before >> 1) > rv)
        return false;
#if CASE == 7 && !defined(PAIR_ONLY)
    uint32_t old = i == 0 ? INITIAL_X : INITIAL_Y;
    uint32_t next = i == 0 ? NEXT_X : 100 - NEXT_X;
    assert((before == 0 && data == old) || (before == 2 && data == next));
#endif
    t->returned[i] = true;
    t->observed[i] = data;
    *version = before;
    return true;
}

static enum status attempt(unsigned worker)
{
    struct trace *t = &history[worker];
    word rv = atomic_load(&clock_word);
    word read_version[2];
#if CASE == 5
    unsigned own = 0;
    if (!read_cell(t, own, rv, &read_version[own]))
        return READ_CONFLICT;
    uint32_t pending = t->observed[own] + 1;
#elif CASE == 6
    unsigned own = worker;
    unsigned other = 1 - own;
    if (!read_cell(t, own, rv, &read_version[own]) ||
        !read_cell(t, other, rv, &read_version[other]))
        return READ_CONFLICT;
    if (t->observed[other] != 1)
        return READ_ONLY;
    uint32_t pending = 0;
#else
    if (worker == 1) {
        if (!read_cell(t, 0, rv, &read_version[0]) ||
            !read_cell(t, 1, rv, &read_version[1]))
            return READ_CONFLICT;
        assert(t->observed[0] + t->observed[1] == 100);
#ifdef CANCEL
        return ABORTED;
#else
        return READ_ONLY;
#endif
    }
    unsigned own = 0;
    uint32_t pending = NEXT_X;
#endif

    word saved = atomic_load(&locks[own]);
    if (saved & 1)
        return BUSY;
    if (!atomic_compare_exchange_strong(&locks[own], &saved, saved | 1))
        return LOCK_CAS;
#if CASE == 7
    // The sole updater cannot encounter another lock holder on y.
    word second = atomic_load(&locks[1]);
    assert(second == 0);
    bool acquired = atomic_compare_exchange_strong(&locks[1], &second, second | 1);
    assert(acquired);
#endif

    // With two attempts the real clock limit cannot be reached.
    word current = atomic_load(&clock_word);
    word wv = current + 1;
    if (!atomic_compare_exchange_strong(&clock_word, &current, wv)) {
        atomic_store(&locks[own], saved);
#if CASE == 7
        atomic_store(&locks[1], second);
#endif
        return CLOCK_CAS;
    }
    t->reserved = wv;
#if CASE != 7
    word check = atomic_load(&locks[own]);
    bool valid = ((check & 1) ? saved : check) == read_version[own];
#if CASE == 6
    if (valid)
        valid = atomic_load(&locks[other]) == read_version[other];
#endif
    if (!valid) {
        atomic_store(&locks[own], saved);
        return VALIDATION;
    }
#endif

    atomic_store(&value[own], pending);
#if CASE == 7
    atomic_store(&value[1], 100 - pending);
#endif
    atomic_store_explicit(&locks[own], wv << 1, PUBLISH);
#if CASE == 7
    atomic_store_explicit(&locks[1], wv << 1, PUBLISH);
#endif
    return UPDATED;
}

static void *first(void *unused)
{
    history[0].result = attempt(0);
    return NULL;
}

static void *second(void *unused)
{
    history[1].result = attempt(1);
    return NULL;
}

// Replay every returned value, including reads followed by conflict or abort.
// Only completed updates contribute writes, in the proposed serial order.
static bool replay(unsigned worker, uint32_t *x, uint32_t *y)
{
    const struct trace *t = &history[worker];
    if ((t->returned[0] && t->observed[0] != *x) ||
        (t->returned[1] && t->observed[1] != *y))
        return false;
    if (t->result == UPDATED) {
#if CASE == 5
        *x += 1;
#elif CASE == 6
        if (worker == 0)
            *x = 0;
        else
            *y = 0;
#else
        *x = NEXT_X;
        *y = 100 - NEXT_X;
#endif
    }
    return true;
}

static bool ordered(unsigned a, unsigned b, uint32_t final_x, uint32_t final_y)
{
    uint32_t x = INITIAL_X, y = INITIAL_Y;
    return replay(a, &x, &y) && replay(b, &x, &y) && x == final_x && y == final_y;
}

int main(void)
{
    pthread_t a, b;
    pthread_create(&a, NULL, first, NULL);
    pthread_create(&b, NULL, second, NULL);
    pthread_join(a, NULL);
    pthread_join(b, NULL);

    uint32_t x = atomic_load(&value[0]), y = atomic_load(&value[1]);
    assert(ordered(0, 1, x, y) || ordered(1, 0, x, y));
    word reservations = (history[0].reserved != 0) + (history[1].reserved != 0);
    assert(atomic_load(&clock_word) == reservations);
    word left = history[0].result == UPDATED ? history[0].reserved << 1 : 0;
    word right = history[1].result == UPDATED ? history[1].reserved << 1 : 0;
#if CASE == 5
    left = left > right ? left : right;
    right = 0;
#elif CASE == 6
    assert(x != 0 || y != 0);
#else
    assert(history[0].result == UPDATED);
    right = left;
#endif
    assert(atomic_load(&locks[0]) == left);
    assert(atomic_load(&locks[1]) == right);

#ifdef PROBE_STATUS
    assert(history[0].result != PROBE_STATUS && history[1].result != PROBE_STATUS);
#endif
#ifdef PROBE_NEW
    assert(!history[1].returned[1] || history[1].observed[0] != NEXT_X);
#endif
    return 0;
}
