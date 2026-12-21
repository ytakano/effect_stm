// Two distinct participants. The mask check is the final poll that grants
// authority. Previous failed polls and priority arbitration are projected out.
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>

static _Atomic uint32_t writer[2], readers[2], data[2] = {60, 40};
static bool updated, returned, partial, upgraded;
static uint32_t x, y;

static bool read_lock(unsigned i, uint32_t bit)
{
    atomic_fetch_or(&readers[i], bit);
    if (atomic_load(&writer[i]) == 0)
        return true;
    atomic_fetch_and(&readers[i], ~bit);
    return false;
}

static bool write_lock(unsigned i, uint32_t bit)
{
    uint32_t zero = 0;
    if (!atomic_compare_exchange_strong(&writer[i], &zero, bit))
        return false;
    if ((atomic_load(&readers[i]) & ~bit) == 0)
        return true;
    // Failure on the current cell uses the original SC store.
    atomic_store(&writer[i], 0);
    return false;
}

static void *update(void *unused)
{
    if (!write_lock(0, 1))
        return NULL;
    if (!write_lock(1, 1)) {
        partial = true;
        atomic_store_explicit(&writer[0], 0, CLEANUP);
        return NULL;
    }
    atomic_store(&data[0], 30);
    atomic_store(&data[1], 70);
    atomic_store_explicit(&writer[0], 0, SUCCESS);
    atomic_store_explicit(&writer[1], 0, SUCCESS);
    updated = true;
    return NULL;
}

static void read_pair(void)
{
    if (!read_lock(1, 2))
        return;
    y = atomic_load(&data[1]);
    if (read_lock(0, 2)) {
        x = atomic_load(&data[0]);
        returned = true;
        assert(x + y == 100);
#ifdef UPGRADE
        if (write_lock(0, 2)) {
            atomic_store(&data[0], x + 1);
            atomic_store_explicit(&writer[0], 0, SUCCESS);
            upgraded = true;
        }
#endif
    }
    atomic_fetch_and(&readers[1], ~2u);
    if (returned)
        atomic_fetch_and(&readers[0], ~2u);
}

int main(void)
{
    pthread_t worker;
    pthread_create(&worker, NULL, update, NULL);
    read_pair();
    pthread_join(worker, NULL);
    assert(atomic_load(&readers[0]) == 0 && atomic_load(&readers[1]) == 0);
    assert(atomic_load(&writer[0]) == 0 && atomic_load(&writer[1]) == 0);
    if (returned)
        assert((x == 60 && y == 40) || (updated && x == 30 && y == 70));
    uint32_t final_x = updated ? 30 : 60;
    if (upgraded && (!updated || x == 30))
        final_x++;
    assert(atomic_load(&data[0]) == final_x);
    assert(atomic_load(&data[1]) == (updated ? 70 : 40));
#ifdef PROBE_PARTIAL
    assert(!partial);
#endif
#ifdef PROBE_UPGRADE
    assert(!upgraded);
#endif
    return 0;
}
