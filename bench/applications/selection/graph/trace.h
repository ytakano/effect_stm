// Loaded after the pinned sequential tm.h. Record a field once per macro call.
#pragma once

void trace_start(long threads);
void trace_begin(int site);
void trace_access(char kind, const void *field, const char *function);
void trace_split(void);
void trace_free(void *ptr);
void trace_end(void);
void trace_stop(void);

#undef TM_STARTUP
#undef TM_SHUTDOWN
#undef TM_BEGIN
#undef TM_BEGIN_RO
#undef TM_END
#undef TM_FREE
#undef TM_SHARED_READ
#undef TM_SHARED_READ_P
#undef TM_SHARED_READ_F
#undef TM_SHARED_WRITE
#undef TM_SHARED_WRITE_P
#undef TM_SHARED_WRITE_F

#define TM_STARTUP(n) trace_start(n)
#define TM_SHUTDOWN() trace_stop()
#define TM_BEGIN() trace_begin(__LINE__)
#define TM_BEGIN_RO() TM_BEGIN()
#define TM_END() trace_end()
#define TM_FREE(ptr) trace_free(ptr)
#define TM_SHARED_READ(field) ({                          \
    __auto_type trace_source = &(field);                  \
    trace_access('R', trace_source, __func__);            \
    *trace_source;                                        \
})
#define TM_SHARED_READ_P TM_SHARED_READ
#define TM_SHARED_READ_F TM_SHARED_READ

// Finish nested reads on the right-hand side before emitting the write.
#define TM_SHARED_WRITE(field, value) ({                  \
    __auto_type trace_target = &(field);                  \
    *trace_target = (value);                              \
    trace_access('W', trace_target, __func__);            \
    *trace_target;                                        \
})
#define TM_SHARED_WRITE_P TM_SHARED_WRITE
#define TM_SHARED_WRITE_F TM_SHARED_WRITE
