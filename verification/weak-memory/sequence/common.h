#include <assert.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdatomic.h>

#if BITS == 32
typedef uint32_t version;
#elif BITS == 64
typedef uint64_t version;
#else
#error Select 32 or 64 bit versions
#endif

// Probe builds intentionally stop at the requested branch only.
#ifdef PROBE
#define REACHED(branch) assert(PROBE != branch)
#else
#define REACHED(branch) ((void)0)
#endif
