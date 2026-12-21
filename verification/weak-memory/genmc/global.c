// Global Lock: one update and one reader. Both may fail to begin.
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>

static _Atomic uint32_t lock, x = 60, y = 40;
static bool updated, read_new;

static bool begin(void)
{
    uint32_t zero = 0;
    return atomic_compare_exchange_strong(&lock, &zero, 1);
}

static void *update(void *unused)
{
    if (begin()) {
        atomic_store(&x, 30);
        atomic_store(&y, 70);
        atomic_store_explicit(&lock, 0, PUBLISH);
        updated = true;
    }
    return NULL;
}

int main(void)
{
    pthread_t worker;
    pthread_create(&worker, NULL, update, NULL);
    if (begin()) {
        uint32_t left = atomic_load(&x);
        uint32_t right = atomic_load(&y);
        assert(left + right == 100);
        read_new = left == 30;
        atomic_store_explicit(&lock, 0, PUBLISH);
    }
    pthread_join(worker, NULL);
    assert(atomic_load(&lock) == 0);
    assert(atomic_load(&x) == (updated ? 30 : 60));
    assert(atomic_load(&y) == (updated ? 70 : 40));
#ifdef PROBE_NEW
    assert(!read_new);
#endif
    return 0;
}
