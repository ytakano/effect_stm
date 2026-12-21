// Each worker commits one blind write and then starts a fresh read request.
// See busy_after_commit() in ../smt/scenarios.py for the matching graph.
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

static _Atomic word locks[2], clock_word;
static _Atomic uint32_t cells[2] = {60, 40};
static bool saw_busy[2];

static void attempt(unsigned own)
{
    unsigned peer = 1 - own;
    (void)atomic_load(&clock_word);
    word old = atomic_load(&locks[own]);
    if (!atomic_compare_exchange_strong(&locks[own], &old, old | 1))
        return;
    word now = atomic_load(&clock_word);
    if (!atomic_compare_exchange_strong(&clock_word, &now, now + 1)) {
        atomic_store(&locks[own], old);
        return;
    }
    atomic_store(&cells[own], 100);
    atomic_store_explicit(&locks[own], (now + 1) << 1, PUBLISH);

    word rv = atomic_load(&clock_word);
    word before = atomic_load(&locks[peer]);
    uint32_t data = atomic_load(&cells[peer]);
    word after = atomic_load(&locks[peer]);
    saw_busy[own] = (before & 1) != 0;
    if (before == after && !(before & 1) && (before >> 1) <= rv) {
        assert(data == (before ? 100 : (peer == 0 ? 60 : 40)));
    }
}

static void *other(void *unused)
{
    attempt(1);
    return NULL;
}

int main(void)
{
    pthread_t worker;
    pthread_create(&worker, NULL, other, NULL);
    attempt(0);
    pthread_join(worker, NULL);
#ifdef PROBE_BUSY
    assert(!saw_busy[0] || !saw_busy[1]);
#endif
    return 0;
}
