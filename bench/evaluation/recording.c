// Linux/glibc only. Load into a dedicated smoke process, never a timed run.
// Observe every thread between residency boundaries (STAMP) or RUSAGE_SELF snapshots.
#define _GNU_SOURCE
#include <stdatomic.h>
#include <errno.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <unistd.h>

extern void *__libc_malloc(size_t);
extern void *__libc_calloc(size_t, size_t);
extern void *__libc_realloc(void *, size_t);
extern void __libc_free(void *);
extern void *__libc_memalign(size_t, size_t);

static atomic_bool active;
static atomic_ulong calls;
static unsigned long windows;

static void observe(void) {
    if (atomic_load(&active)) atomic_fetch_add(&calls, 1);
}

void *malloc(size_t n) { observe(); return __libc_malloc(n); }
void *calloc(size_t n, size_t b) { observe(); return __libc_calloc(n, b); }
void *realloc(void *p, size_t n) { observe(); return __libc_realloc(p, n); }
void free(void *p) { observe(); __libc_free(p); }
void *aligned_alloc(size_t a, size_t n) { observe(); return __libc_memalign(a, n); }
int posix_memalign(void **p, size_t a, size_t n) {
    observe();
    if (a < sizeof(void *) || (a & (a-1))) return EINVAL;
    void *result = __libc_memalign(a, n);
    if (!result) return ENOMEM;
    *p = result;
    return 0;
}

#ifdef STAMP_WINDOWS
int mlockall(int flags) {
    int rc = syscall(SYS_mlockall, flags);
    if (!rc && atomic_exchange(&active, 1)) _exit(92);
    return rc;
}
int munlockall(void) {
    if (!atomic_exchange(&active, 0)) _exit(93);
    windows++;
    return syscall(SYS_munlockall);
}
#else
int getrusage(__rusage_who_t who, struct rusage *out) {
    int rc = syscall(SYS_getrusage, who, out);
    if (!rc && who == RUSAGE_SELF) {
        if (atomic_load(&active)) {
            atomic_store(&active, 0);
            windows++;
            if (getenv("I19_INJECT_FAULT")) out->ru_minflt++;
        } else {
            atomic_store(&active, 1);
        }
    }
    return rc;
}

#endif

__attribute__((destructor))
static void check(void) {
    const char *expected = getenv("I19_WINDOWS");
    if (!expected || atomic_load(&active) || windows != strtoul(expected, NULL, 10)
        || atomic_load(&calls) != 0) _exit(90);
    if (getenv("COMPARISON_AUDIT")) {
        static const char message[] = "comparison-audit-ok\n";
        if (write(STDERR_FILENO, message, sizeof(message) - 1) != sizeof(message) - 1)
            _exit(91);
    }
}
