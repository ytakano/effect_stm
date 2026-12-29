// Capture only. STAMP's outer thread_start barriers separate phases.
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include "trace.h"

_Static_assert(__BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__, "SGR1 needs little endian");
enum { MAX_WORKERS = 7 };
static FILE *stream;
static uint32_t workers, phase, turn, live, transactions, slots;
static uint32_t *ops, count, site;
static size_t capacity;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t ready[MAX_WORKERS];

// Link with --wrap=free. STAMP uses free (including P_FREE and TM_FREE), no
// realloc. Retain allocations until the one-case process exits to prevent
// different objects reusing an observed address, even across phases.
void __wrap_free(void *ptr) { (void)ptr; }

typedef struct {
    uintptr_t address;
    uint32_t id;
} Entry;
static Entry *table;
static size_t size;

static Entry *lookup(uintptr_t address)
{
    size_t i = ((address >> 2) * UINT64_C(11400714819323198485)) & (size - 1);
    while (table[i].address && table[i].address != address)
        i = (i + 1) & (size - 1);
    return &table[i];
}

static uint32_t field_id(uintptr_t address)
{
    if (slots >= size / 2) {
        Entry *old = table;
        size_t n = size;
        size = n ? 2 * n : 1024;
        table = calloc(size, sizeof(Entry));
        if (!table) abort();
        for (size_t i = 0; i < n; i++)
            if (old[i].address) *lookup(old[i].address) = old[i];
    }
    Entry *entry = lookup(address);
    if (!entry->address) {
        if (slots >= (1u << 31)) abort();
        *entry = (Entry){address, slots++};
    }
    return entry->id;
}

static void write_words(const uint32_t *data, uint32_t n)
{
    if (n && fwrite(data, sizeof(*data), n, stream) != n) exit(EXIT_FAILURE);
}

void trace_start(long threads)
{
    assert(threads > 0 && threads <= MAX_WORKERS && !stream);
    workers = threads;
    live = (1u << workers) - 1;
    for (uint32_t i = 0; i < workers; i++)
        if (pthread_cond_init(&ready[i], NULL)) abort();
    stream = fopen("trace.bin", "wbx");
    if (!stream || fseek(stream, 20, SEEK_SET)) exit(EXIT_FAILURE);
}

// Hold the mutex across non-transactional code too, so time spent recording
// or allocating cannot change the observed interleaving. Yield once per TM_END.
static void wait_turn(long worker)
{
    while (turn != worker)
        if (pthread_cond_wait(&ready[worker], &lock)) abort();
}

static void advance(void)
{
    do { turn = (turn + 1) % workers; } while (!(live & (1u << turn)));
    if (pthread_cond_signal(&ready[turn])) abort();
}

void trace_enter(long worker)
{
    if (pthread_mutex_lock(&lock)) abort();
    assert(worker >= 0 && worker < workers && (live & (1u << worker)));
    wait_turn(worker);
}

void trace_begin(unsigned line)
{
    assert(stream && !site && line);
    site = line;
    count = 0;
}

void trace_access(const void *field, int write)
{
    assert(site && field);
    if (count == UINT32_MAX) abort();
    if (count == capacity) {
        capacity = capacity ? 2 * capacity : 64;
        ops = reallocarray(ops, capacity, sizeof(*ops));
        if (!ops) abort();
    }
    ops[count++] = field_id((uintptr_t)field) | ((uint32_t)write << 31);
}

void trace_end(void)
{
    assert(site && transactions < UINT32_MAX);
    write_words((uint32_t[]){phase, turn, site, count}, 4);
    write_words(ops, count);
    transactions++;
    site = 0;
    uint32_t worker = turn;
    advance();
    wait_turn(worker);
}

void trace_exit(void)
{
    assert(!site);
    live &= ~(1u << turn);
    if (live) {
        advance();
    } else {
        phase++;
        turn = 0;
        live = (1u << workers) - 1;
    }
    if (pthread_mutex_unlock(&lock)) abort();
}

void trace_stop(void)
{
    assert(stream && !site && phase && live == (1u << workers) - 1);
    if (fseek(stream, 0, SEEK_SET) || fwrite("SGR1", 1, 4, stream) != 4)
        exit(EXIT_FAILURE);
    write_words((uint32_t[]){workers, phase, slots, transactions}, 4);
    if (ferror(stream) || fclose(stream)) exit(EXIT_FAILURE);
}
