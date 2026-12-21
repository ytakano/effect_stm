// RC11 calibration. Only the publication store changes between runs.
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>

static _Atomic uint32_t value, version;

static void *publish(void *unused)
{
    atomic_store_explicit(&value, 1, memory_order_relaxed);
    atomic_store_explicit(&version, 2, PUBLISH);
    return NULL;
}

static void *read_cell(void *unused)
{
    uint32_t before = atomic_load_explicit(&version, memory_order_acquire);
    uint32_t data = atomic_load_explicit(&value, memory_order_relaxed);
    uint32_t after = atomic_load_explicit(&version, memory_order_acquire);
    if (before == 2 && after == 2) {
#ifdef PROBE_NEW
        assert(data != 1);
#else
        assert(data != 0);
#endif
    }
    return NULL;
}

int main(void)
{
    pthread_t writer, reader;
    pthread_create(&writer, NULL, publish, NULL);
    pthread_create(&reader, NULL, read_cell, NULL);
    pthread_join(writer, NULL);
    pthread_join(reader, NULL);
    return 0;
}
