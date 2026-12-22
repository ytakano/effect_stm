// Fixed two-cell projection of crates/stm-backends/src/dctl.rs.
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
#define MAX_CLOCK ((word)-1)
#define LOCKED ((word)-1)
// On wide stores the two owners differ only above bit 31.
#define A_ID ((word)1)
#if BITS == 64
#define B_ID ((word)0x100000001ULL)
#else
#define B_ID ((word)2)
#endif
enum scenario {
    INC, SKEW, PAIR, REVERSE, CANCEL, REPEAT, BLIND, SELF, PEER, EXTERNAL, TORN, LIMIT, NEXT
};
enum status {
    NONE, READ_BUSY, READ_CHANGED, INVISIBLE, BUSY, LOST, REJECTED,
    SELF_STALE, OTHER_STALE, EXHAUSTED, UPDATED, READ_ONLY, ABORTED
};

struct stamp {
    word writer;
    word version;
};
struct trace {
    word me;
    word start, published;
    bool returned[2], writes[2], ticked;
    uint32_t observed[2], pending[2];
    struct stamp read[2], saved[2];
    enum status result;
    unsigned acquired;
};

// A, B have distinct scratch IDs A_ID, B_ID. Each has at most two attempts.
static struct trace a, a2, b, b2;
static _Atomic uint32_t value[2];
static _Atomic word owner[2];
static _Atomic word version[2], clock_word;

static bool visible(struct trace *t, const struct stamp *s)
{
    return s->writer == t->me || s->version < t->start;
}

static bool read_cell(struct trace *t, unsigned i)
{
    word before = atomic_load(&owner[i]);
    if (before == LOCKED) {
        t->result = READ_BUSY;
        return false;
    }
    uint32_t candidate = atomic_load(&value[i]);
    if (atomic_load(&owner[i]) != before) {
        t->result = READ_CHANGED;
        return false;
    }
    struct stamp s = {before, atomic_load(&version[i])};
    if (!visible(t, &s)) {
        t->result = INVISIBLE;
        return false;
    }
    t->read[i] = s;
    t->observed[i] = candidate;
    t->returned[i] = true;
    return true;
}

static bool acquire(struct trace *t, unsigned i)
{
    if (!t->writes[i])
        return true;
    word w = atomic_load(&owner[i]);
    if (w == LOCKED) {
        t->result = BUSY;
        return false;
    }
    if (!atomic_compare_exchange_strong(&owner[i], &w, LOCKED)) {
        t->result = LOST;
        return false;
    }
    t->saved[i] = (struct stamp){w, atomic_load(&version[i])};
    t->acquired++;
    if (!OVERWRITE && !visible(t, &t->saved[i])) {
        t->result = REJECTED;
        return false;
    }
    return true;
}

static bool validate(struct trace *t, unsigned i)
{
    if (!t->returned[i])
        return true;
    word w = atomic_load(&owner[i]);
    if (w == LOCKED) {
        if (t->writes[i]) {
            bool same_id = t->read[i].writer == t->saved[i].writer;
            bool same_version = t->read[i].version == t->saved[i].version;
#ifdef OMIT_ID
            same_id = true;
#endif
#ifdef OMIT_VERSION
            same_version = true;
#endif
            if (same_id && same_version)
                return true;
            t->result = SELF_STALE;
            return false;
        }
    } else if (w == t->read[i].writer && atomic_load(&version[i]) == t->read[i].version) {
        return true;
    }
    t->result = OTHER_STALE;
    return false;
}

static void tick(struct trace *t)
{
    word now = atomic_load(&clock_word);
    if (now == MAX_CLOCK) {
        t->result = EXHAUSTED;
        return;
    }
    word next = now + 1;
    t->ticked = atomic_compare_exchange_strong(&clock_word, &now, next);
}

static void save(struct trace *t, unsigned i)
{
    if (t->writes[i]) {
        atomic_store(&value[i], t->pending[i]);
        atomic_store(&version[i], t->published);
    }
}

static void publish(struct trace *t, unsigned i)
{
    if (t->writes[i])
        atomic_store_explicit(&owner[i], t->me, PUBLISH);
}

static void commit(struct trace *t)
{
    // Sorted write set. Only SKEW can read y before x.
    unsigned first = CASE == SKEW && t->me == B_ID;
    if (acquire(t, 0) && acquire(t, 1) && validate(t, first) && validate(t, 1 - first)) {
        word now = atomic_load(&clock_word);
        if (now < MAX_CLOCK) {
            t->published = now;
            save(t, 0);
            save(t, 1);
            publish(t, 0);
            publish(t, 1);
            t->result = UPDATED;
            return;
        }
        t->result = EXHAUSTED;
    }
    if (t->writes[0] && t->acquired)
        atomic_store(&owner[0], t->saved[0].writer);
    if (t->writes[1] && t->acquired > t->writes[0])
        atomic_store(&owner[1], t->saved[1].writer);
    if (t->result != EXHAUSTED)
        tick(t);
}

static bool observe(struct trace *t, unsigned i)
{
    if (read_cell(t, i))
        return true;
    tick(t);
    return false;
}

static void put(struct trace *t, unsigned i, uint32_t data)
{
    t->writes[i] = true;
    t->pending[i] = data;
}

static void attempt(struct trace *t, unsigned me, bool second)
{
    t->me = me == 1 ? A_ID : B_ID;
    t->start = atomic_load(&clock_word);
    unsigned own = me - 1;
    if (CASE == INC) {
        if (!observe(t, 0))
            return;
        put(t, 0, t->observed[0] + 1);
    } else if (CASE == SKEW) {
        if (!observe(t, own) || !observe(t, 1 - own))
            return;
        if (t->observed[1 - own] != 1) {
            t->result = READ_ONLY;
            return;
        }
        put(t, own, 0);
    } else if (CASE == NEXT) {
        if (second) {
            if (!observe(t, 1 - own))
                return;
            t->result = READ_ONLY;
            return;
        }
        put(t, own, 100);
    } else if (CASE >= PAIR && CASE <= REPEAT) {
        if (me == 2) {
            if (!observe(t, 0) || !observe(t, 1))
                return;
            assert(t->observed[0] + t->observed[1] == 100);
            t->result = CASE == CANCEL ? ABORTED : READ_ONLY;
            return;
        }
        uint32_t x = second ? 15 : (CASE == REVERSE ? 60 : 30);
        put(t, 0, x);
        put(t, 1, 100 - x);
    } else if (me == 1) {
        if (CASE != BLIND && !observe(t, 1))
            return;
        put(t, 0, 98);
        if (CASE != EXTERNAL)
            put(t, 1, 99);
    } else {
        put(t, 1, 21);
    }
    commit(t);
}

static void *peer(void *unused)
{
    (void)unused;
    attempt(&b, 2, false);
    if (CASE == NEXT || (CASE >= PAIR && CASE <= REPEAT && b.ticked))
        attempt(&b2, 2, true);
    return NULL;
}

struct state {
    uint32_t x, y;
    struct stamp sx, sy;
};

static struct state initial(void)
{
    struct state s = {.x = 10, .y = 20};
    if (CASE == INC)
        s.x = s.y = 0;
    if (CASE == SKEW)
        s.x = s.y = 1;
    if (CASE >= PAIR && CASE <= REPEAT) {
        s.x = CASE == REVERSE ? 30 : 60;
        s.y = 100 - s.x;
    }
    if (CASE == SELF || CASE == TORN)
        s.sy = (struct stamp){A_ID, 1};
    if (CASE == PEER || CASE == EXTERNAL)
        s.sy = (struct stamp){B_ID, 1};
    if (CASE == LIMIT)
        s.sy = (struct stamp){B_ID, MAX_CLOCK - 1};
    return s;
}

// Replay returned values, including a first response before a failed second read.
static bool replay(struct state *s, const struct trace *t)
{
    if ((t->returned[0] && t->observed[0] != s->x) ||
        (t->returned[1] && t->observed[1] != s->y))
        return false;
    if (t->result == UPDATED) {
        struct stamp p = {t->me, t->published};
        if (t->writes[0]) {
            s->x = t->pending[0];
            s->sx = p;
        }
        if (t->writes[1]) {
            s->y = t->pending[1];
            s->sy = p;
        }
    }
    return true;
}

static bool ordered(struct state f, struct trace *t, struct trace *u, struct trace *v, struct trace *w)
{
    struct state s = initial();
    return replay(&s, t) && replay(&s, u) && replay(&s, v) && replay(&s, w) &&
           s.x == f.x && s.y == f.y &&
           s.sx.writer == f.sx.writer && s.sx.version == f.sx.version &&
           s.sy.writer == f.sy.writer && s.sy.version == f.sy.version;
}

int main(void)
{
    struct state s = initial();
    word start = CASE == LIMIT ? MAX_CLOCK - 1 :
                 (CASE == PEER || CASE == EXTERNAL || CASE == TORN ? 2 : 1);
    atomic_init(&clock_word, start);
    atomic_init(&value[0], s.x);
    atomic_init(&value[1], s.y);
    atomic_init(&owner[0], s.sx.writer);
    atomic_init(&owner[1], s.sy.writer);
    atomic_init(&version[0], s.sx.version);
    atomic_init(&version[1], s.sy.version);

    pthread_t thread;
    pthread_create(&thread, NULL, peer, NULL);
    attempt(&a, 1, false);
    if (CASE == NEXT || CASE == REPEAT || (CASE == LIMIT && a.ticked))
        attempt(&a2, 1, true);
    pthread_join(thread, NULL);

    struct state final = {
        atomic_load(&value[0]), atomic_load(&value[1]),
        {atomic_load(&owner[0]), atomic_load(&version[0])},
        {atomic_load(&owner[1]), atomic_load(&version[1])}
    };
    bool legal = ordered(final, &a, &a2, &b, &b2) || ordered(final, &a, &b, &a2, &b2) ||
                 ordered(final, &a, &b, &b2, &a2) || ordered(final, &b, &b2, &a, &a2) ||
                 ordered(final, &b, &a, &b2, &a2) || ordered(final, &b, &a, &a2, &b2);
    assert(legal);
    unsigned ticks = a.ticked + a2.ticked + b.ticked + b2.ticked;
    assert(ticks <= MAX_CLOCK - start);
    assert(atomic_load(&clock_word) == start + ticks);
    if (CASE == NEXT) {
        assert(a.result == UPDATED && b.result == UPDATED);
        if (PUBLISH == memory_order_seq_cst)
            assert(a2.result != READ_BUSY || b2.result != READ_BUSY);
    }
#ifdef PROBE
    bool reached = PROBE;
    assert(!reached);
#endif
    return 0;
}
