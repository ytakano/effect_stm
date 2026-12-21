// Projection of PoolStore: one fixed header and one optional trailing segment.
// The packed word combines a unique generation and the published count.
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>

#define FIRST ((UINT64_C(1) << 32) | 1)
#define EMPTY (UINT64_C(2) << 32)
#define NEXT ((UINT64_C(3) << 32) | 1)

static _Atomic uint64_t current = FIRST;
static _Atomic uintptr_t users;
static _Atomic uint32_t lock, generation = 1, cell = 17;
static bool late, read_new;

static bool begin(void)
{
    uint32_t zero = 0;
    return atomic_compare_exchange_strong(&lock, &zero, 1);
}

static void release(void)
{
    atomic_store_explicit(&lock, 0, PUBLISH);
}

static void *manage(void *unused)
{
    if (!begin())
        return NULL;
    atomic_store(&generation, 2);
    release();
    atomic_store(&current, EMPTY);
    if (atomic_load(&users) != 0)
        return NULL;
    // Reclaim, stage a new allocation, then commit or cancel its publication.
    atomic_store(&cell, 0);
    atomic_store(&cell, 23);
    if (begin()) {
#ifndef CANCEL
        atomic_store(&generation, 3);
        release();
        atomic_store(&current, NEXT);
        return NULL;
#else
        release();
#endif
    }
    atomic_store(&cell, 0);
    return NULL;
}

static void inspect(void)
{
    uint64_t snap = atomic_load(&current);
    if (snap == EMPTY)
        return;
    uintptr_t n = atomic_load(&users);
    if (!atomic_compare_exchange_strong(&users, &n, n + 1))
        return;
    uint64_t now = atomic_load(&current);
    if (snap != now) {
        late = snap == FIRST && now == NEXT;
    } else if (begin()) {
        if (atomic_load(&generation) == snap >> 32) {
            read_new = snap == NEXT;
            assert(atomic_load(&cell) == (snap == FIRST ? 17 : 23));
#ifdef CANCEL
            assert(snap == FIRST);
#endif
        }
        release();
    }
    atomic_fetch_sub(&users, 1);
}

int main(void)
{
    pthread_t worker;
    pthread_create(&worker, NULL, manage, NULL);
    inspect();
    pthread_join(worker, NULL);
    assert(atomic_load(&lock) == 0 && atomic_load(&users) == 0);
    uint64_t final = atomic_load(&current);
    assert(atomic_load(&generation) == final >> 32);
    if (final == FIRST)
        assert(atomic_load(&cell) == 17);
    if (final == NEXT)
        assert(atomic_load(&cell) == 23);
#ifdef CANCEL
    assert(final != NEXT);
#endif
#ifdef PROBE_LATE
    assert(!late);
#endif
#ifdef PROBE_REUSE
    assert(!read_new);
#endif
    return 0;
}
