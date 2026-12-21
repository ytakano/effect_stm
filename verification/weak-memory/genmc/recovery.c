// TL2. One attempt writes x and y based on y, another blindly writes y.
// Retry a failed first attempt once. No other thread writes x.
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>

#if BITS == 32
typedef uint32_t word;
#define MAX_VERSION (UINT32_MAX >> 1)
#elif BITS == 64
typedef uint64_t word;
#define MAX_VERSION (UINT64_MAX >> 1)
#else
#error Select 32 or 64 bit metadata
#endif

#ifdef NEAR_LIMIT
#define BASE (MAX_VERSION - 1)
#else
#define BASE 0
#endif
static _Atomic word locks[2], clock_word = BASE;
static _Atomic uint32_t x = 60, y = 40;
static word peer_version, pair_version;
static bool lost_second, stale, exhausted, retried;
enum outcome { SUCCESS, CONFLICT, LIMIT };

static enum outcome update(bool pair)
{
    word rv = atomic_load(&clock_word);
    word seen = 0;
    uint32_t data = 0;
    if (pair) {
        seen = atomic_load(&locks[1]);
        data = atomic_load(&y);
        word after = atomic_load(&locks[1]);
        if (seen != after || (seen & 1) || (seen >> 1) > rv)
            return CONFLICT;
        assert((seen == 0 && data == 40) || (seen == ((BASE + 1) << 1) && data == 41));
    }
    word old_x = 0;
    if (pair) {
        old_x = atomic_load(&locks[0]);
        assert(old_x == 0);
        bool acquired = atomic_compare_exchange_strong(&locks[0], &old_x, old_x | 1);
        assert(acquired);
    }
    word old_y = atomic_load(&locks[1]);
    bool busy = old_y & 1;
    if (busy || !atomic_compare_exchange_strong(&locks[1], &old_y, old_y | 1)) {
        if (pair) {
            lost_second = !busy;
            atomic_store(&locks[0], old_x);
        }
        return CONFLICT;
    }
    // Both writers own y when reserving. No peer can advance the clock here.
    enum outcome failure = LIMIT;
    word now = atomic_load(&clock_word);
    if (now < MAX_VERSION) {
        word next = now + 1;
        bool reserved = atomic_compare_exchange_strong(&clock_word, &now, next);
        assert(reserved);
        if (pair) {
            assert(atomic_load(&locks[1]) == (old_y | 1));
            if (old_y != seen) {
                stale = true;
                failure = CONFLICT;
                goto rollback;
            }
            pair_version = next;
            atomic_store(&x, data);
        } else {
            peer_version = next;
        }
        atomic_store(&y, pair ? data + 2 : 41);
        if (pair)
            atomic_store_explicit(&locks[0], next << 1, PUBLISH);
        atomic_store_explicit(&locks[1], next << 1, PUBLISH);
        return SUCCESS;
    }
    if (pair)
        exhausted = true;
rollback:
    if (pair)
        atomic_store(&locks[0], old_x);
    atomic_store(&locks[1], old_y);
    return failure;
}

static void *peer(void *unused)
{
    update(false);
    return NULL;
}

int main(void)
{
    pthread_t worker;
    pthread_create(&worker, NULL, peer, NULL);
    if (update(true) == CONFLICT)
        retried = update(true) == SUCCESS;
    pthread_join(worker, NULL);

    word last = pair_version > peer_version ? pair_version : peer_version;
    assert(atomic_load(&clock_word) == BASE + (pair_version != 0) + (peer_version != 0) + stale);
    assert(atomic_load(&locks[0]) == (pair_version << 1));
    assert(atomic_load(&locks[1]) == (last << 1));
    uint32_t final_x = atomic_load(&x);
    uint32_t final_y = atomic_load(&y);
    if (pair_version == 0) {
        assert(final_x == 60);
        assert(final_y == (peer_version ? 41 : 40));
    } else if (peer_version == 0) {
        assert(final_x == 40 && final_y == 42);
    } else if (peer_version < pair_version) {
        assert(final_x == 41 && final_y == 43);
    } else {
        assert(final_x == 40 && final_y == 41);
    }
#ifdef PROBE
#define PARTIAL_RETRY (lost_second && retried)
#define STALE_RETRY (stale && retried)
    bool reached = PROBE;
    assert(!reached);
#endif
    return 0;
}
