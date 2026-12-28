// Sequential diagnostic only. Field IDs and the split are local to a transaction.
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include "trace.h"

static FILE *stream;
static int active;
static size_t length, split, fields, pending, field_capacity, free_capacity;
static uintptr_t *addresses;
static void **deferred;
static size_t transactions, reads, writes;

static void *grow(void *items, size_t *capacity, size_t width)
{
    if (*capacity > SIZE_MAX / 2) abort();
    *capacity = *capacity ? *capacity * 2 : 64;
    items = reallocarray(items, *capacity, width);
    if (!items) abort();
    return items;
}

void trace_start(long threads)
{
    assert(threads == 1 && !stream);
    stream = fopen("trace.jsonl", "wx");
    if (!stream) {
        perror("trace.jsonl");
        exit(EXIT_FAILURE);
    }
}

void trace_begin(int site)
{
    assert(stream && !active);
    active = 1;
    length = fields = 0;
    split = SIZE_MAX;
    fprintf(stream, "{\"site\":%d,\"ops\":[", site);
}

void trace_access(char kind, const void *field, const char *function)
{
    assert(active);
    size_t id = 0;
    while (id < fields && addresses[id] != (uintptr_t)field) ++id;
    if (id == fields) {
        if (fields == field_capacity)
            addresses = grow(addresses, &field_capacity, sizeof(*addresses));
        addresses[fields++] = (uintptr_t)field;
    }
    fprintf(stream, "%s[\"%c\",%zu,\"%s\"]", length ? "," : "", kind, id, function);
    ++length;
    if (kind == 'R') ++reads;
    else ++writes;
}

void trace_split(void)
{
    assert(active);
    if (split == SIZE_MAX) split = length;
}

// Prevent the allocator from recycling a shared address within the same trace.
void trace_free(void *ptr)
{
    if (!active) {
        free(ptr);
        return;
    }
    if (pending == free_capacity)
        deferred = grow(deferred, &free_capacity, sizeof(*deferred));
    deferred[pending++] = ptr;
}

void trace_end(void)
{
    assert(active);
    if (split == SIZE_MAX) fputs("],\"split\":null}\n", stream);
    else fprintf(stream, "],\"split\":%zu}\n", split);
    ++transactions;
    active = 0;
    for (size_t i = 0; i < pending; ++i) free(deferred[i]);
    pending = 0;
}

void trace_stop(void)
{
    assert(stream && !active);
    if (ferror(stream) || fclose(stream)) exit(EXIT_FAILURE);
    free(deferred);
    free(addresses);
    fprintf(stderr, "%zu %zu %zu\n", transactions, reads, writes);
}
