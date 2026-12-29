// Loaded after sequential tm.h. Use the pthread barrier branch of thread.h
// only: the default tree barrier in this STAMP revision needs powers of two.
#pragma once
#define SIMULATOR
#include "thread.h"
#undef SIMULATOR

void trace_start(long threads);
void trace_enter(long worker);
void trace_begin(unsigned site);
void trace_access(const void *field, int write);
void trace_end(void);
void trace_exit(void);
void trace_stop(void);

#undef TM_STARTUP
#undef TM_SHUTDOWN
#undef TM_THREAD_ENTER
#undef TM_THREAD_EXIT
#undef TM_BEGIN
#undef TM_BEGIN_RO
#undef TM_END
#undef TM_SHARED_READ
#undef TM_SHARED_READ_P
#undef TM_SHARED_READ_F
#undef TM_SHARED_WRITE
#undef TM_SHARED_WRITE_P
#undef TM_SHARED_WRITE_F

#define TM_STARTUP(n) trace_start(n)
#define TM_SHUTDOWN() trace_stop()
#define TM_THREAD_ENTER() trace_enter(thread_getId())
#define TM_THREAD_EXIT() trace_exit()
#define TM_BEGIN() trace_begin(__LINE__)
#define TM_BEGIN_RO() TM_BEGIN()
#define TM_END() trace_end()
#define TM_SHARED_READ(field) ({                          \
    __auto_type trace_source = &(field);                  \
    trace_access(trace_source, 0);                        \
    *trace_source;                                        \
})
#define TM_SHARED_READ_P TM_SHARED_READ
#define TM_SHARED_READ_F TM_SHARED_READ

// Finish nested reads on the right-hand side before emitting the write.
#define TM_SHARED_WRITE(field, value) ({                  \
    __auto_type trace_target = &(field);                  \
    *trace_target = (value);                              \
    trace_access(trace_target, 1);                        \
    *trace_target;                                        \
})
#define TM_SHARED_WRITE_P TM_SHARED_WRITE
#define TM_SHARED_WRITE_F TM_SHARED_WRITE
