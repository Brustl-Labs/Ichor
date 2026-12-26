//! Isolated unsafe concurrency, atomic memory-ordering, synchronization primitive,
//! and M:N work-stealing executor C11 runtime helpers used exclusively by
//! `std/sync/` and `std/tasks/` modules.
//!
//! Only emitted when the MIR program actually calls at least one `sync_*` or `task_rt_*` intrinsic.

pub const SYNC_RUNTIME_HEADERS: &str = r#"#if defined(__linux__) && !defined(_GNU_SOURCE)
#define _GNU_SOURCE
#endif
"#;

pub const SYNC_RUNTIME_BODY: &str = r#"
#ifndef ICHOR_RT_API
#define ICHOR_RT_API static inline
#endif

#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdalign.h>
#include <time.h>
#include <unistd.h>

/* ======================== Platform & Timing Helpers ======================== */

ICHOR_RT_API int64_t ichor_sync_cache_line_size(void) {
#if defined(__aarch64__) && defined(__APPLE__)
    return 128;
#else
    return 64;
#endif
}

ICHOR_RT_API int64_t ichor_sync_hw_concurrency(void) {
    long n = sysconf(_SC_NPROCESSORS_ONLN);
    return (n > 0) ? (int64_t)n : 1;
}

ICHOR_RT_API void ichor_sync_cpu_relax(void) {
#if defined(__x86_64__) || defined(__i386__)
    __builtin_ia32_pause();
#elif defined(__aarch64__)
    __asm__ __volatile__("yield" ::: "memory");
#else
    sched_yield();
#endif
}

ICHOR_RT_API void ichor_sync_thread_yield(void) {
    sched_yield();
}

ICHOR_RT_API void ichor_sync_sleep_ns(int64_t ns) {
    if (ns <= 0) return;
    struct timespec req;
    req.tv_sec = (time_t)(ns / 1000000000LL);
    req.tv_nsec = (long)(ns % 1000000000LL);
    nanosleep(&req, NULL);
}

ICHOR_RT_API int64_t ichor_task_rt_monotonic_ns(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) return 0;
    return (int64_t)ts.tv_sec * 1000000000LL + (int64_t)ts.tv_nsec;
}

/* ======================== Memory Ordering & Atomics ======================== */

static inline memory_order ichor_to_mem_order(int64_t ord) {
    switch (ord) {
        case 0: return memory_order_relaxed;
        case 1: return memory_order_acquire;
        case 2: return memory_order_release;
        case 3: return memory_order_acq_rel;
        default: return memory_order_seq_cst;
    }
}

typedef struct {
    _Alignas(64) _Atomic int64_t val;
} ichor_atomic_cell_t;

ICHOR_RT_API uint64_t ichor_sync_atomic_create(int64_t init) {
    ichor_atomic_cell_t* c = NULL;
    if (posix_memalign((void**)&c, 64, sizeof(ichor_atomic_cell_t)) != 0 || !c) return 0;
    atomic_init(&c->val, init);
    return (uint64_t)(uintptr_t)c;
}

ICHOR_RT_API void ichor_sync_atomic_destroy(uint64_t h) {
    if (h) free((void*)(uintptr_t)h);
}

ICHOR_RT_API int64_t ichor_sync_atomic_load(uint64_t h, int64_t ord) {
    if (!h) return 0;
    ichor_atomic_cell_t* c = (ichor_atomic_cell_t*)(uintptr_t)h;
    memory_order mo = ichor_to_mem_order(ord);
    if (mo == memory_order_release || mo == memory_order_acq_rel) mo = memory_order_acquire;
    return atomic_load_explicit(&c->val, mo);
}

ICHOR_RT_API void ichor_sync_atomic_store(uint64_t h, int64_t v, int64_t ord) {
    if (!h) return;
    ichor_atomic_cell_t* c = (ichor_atomic_cell_t*)(uintptr_t)h;
    memory_order mo = ichor_to_mem_order(ord);
    if (mo == memory_order_acquire || mo == memory_order_acq_rel) mo = memory_order_release;
    atomic_store_explicit(&c->val, v, mo);
}

ICHOR_RT_API int64_t ichor_sync_atomic_fetch_add(uint64_t h, int64_t d, int64_t ord) {
    if (!h) return 0;
    ichor_atomic_cell_t* c = (ichor_atomic_cell_t*)(uintptr_t)h;
    return atomic_fetch_add_explicit(&c->val, d, ichor_to_mem_order(ord));
}

ICHOR_RT_API int64_t ichor_sync_atomic_fetch_sub(uint64_t h, int64_t d, int64_t ord) {
    if (!h) return 0;
    ichor_atomic_cell_t* c = (ichor_atomic_cell_t*)(uintptr_t)h;
    return atomic_fetch_sub_explicit(&c->val, d, ichor_to_mem_order(ord));
}

ICHOR_RT_API int64_t ichor_sync_atomic_swap(uint64_t h, int64_t v, int64_t ord) {
    if (!h) return 0;
    ichor_atomic_cell_t* c = (ichor_atomic_cell_t*)(uintptr_t)h;
    return atomic_exchange_explicit(&c->val, v, ichor_to_mem_order(ord));
}

ICHOR_RT_API bool ichor_sync_atomic_cas(uint64_t h, int64_t expected, int64_t desired, int64_t succ, int64_t fail) {
    if (!h) return false;
    ichor_atomic_cell_t* c = (ichor_atomic_cell_t*)(uintptr_t)h;
    memory_order fmo = ichor_to_mem_order(fail);
    if (fmo == memory_order_release || fmo == memory_order_acq_rel) fmo = memory_order_acquire;
    int64_t exp = expected;
    return atomic_compare_exchange_strong_explicit(&c->val, &exp, desired, ichor_to_mem_order(succ), fmo);
}

ICHOR_RT_API int64_t ichor_sync_atomic_fetch_and(uint64_t h, int64_t m, int64_t ord) {
    if (!h) return 0;
    ichor_atomic_cell_t* c = (ichor_atomic_cell_t*)(uintptr_t)h;
    return atomic_fetch_and_explicit(&c->val, m, ichor_to_mem_order(ord));
}

ICHOR_RT_API int64_t ichor_sync_atomic_fetch_or(uint64_t h, int64_t m, int64_t ord) {
    if (!h) return 0;
    ichor_atomic_cell_t* c = (ichor_atomic_cell_t*)(uintptr_t)h;
    return atomic_fetch_or_explicit(&c->val, m, ichor_to_mem_order(ord));
}

ICHOR_RT_API int64_t ichor_sync_atomic_fetch_xor(uint64_t h, int64_t m, int64_t ord) {
    if (!h) return 0;
    ichor_atomic_cell_t* c = (ichor_atomic_cell_t*)(uintptr_t)h;
    return atomic_fetch_xor_explicit(&c->val, m, ichor_to_mem_order(ord));
}

ICHOR_RT_API void ichor_sync_atomic_fence(int64_t ord) {
    atomic_thread_fence(ichor_to_mem_order(ord));
}

/* ======================== Mutex ======================== */

typedef struct {
    _Alignas(64) pthread_mutex_t mu;
    int64_t value;
} ichor_mutex_t;

ICHOR_RT_API uint64_t ichor_sync_mutex_create(int64_t init) {
    ichor_mutex_t* m = NULL;
    if (posix_memalign((void**)&m, 64, sizeof(ichor_mutex_t)) != 0 || !m) return 0;
    pthread_mutex_init(&m->mu, NULL);
    m->value = init;
    return (uint64_t)(uintptr_t)m;
}

ICHOR_RT_API void ichor_sync_mutex_destroy(uint64_t h) {
    if (!h) return;
    ichor_mutex_t* m = (ichor_mutex_t*)(uintptr_t)h;
    pthread_mutex_destroy(&m->mu);
    free(m);
}

ICHOR_RT_API void ichor_sync_mutex_lock(uint64_t h) {
    if (!h) return;
    pthread_mutex_lock(&((ichor_mutex_t*)(uintptr_t)h)->mu);
}

ICHOR_RT_API bool ichor_sync_mutex_try_lock(uint64_t h) {
    if (!h) return false;
    return pthread_mutex_trylock(&((ichor_mutex_t*)(uintptr_t)h)->mu) == 0;
}

ICHOR_RT_API void ichor_sync_mutex_unlock(uint64_t h) {
    if (!h) return;
    pthread_mutex_unlock(&((ichor_mutex_t*)(uintptr_t)h)->mu);
}

ICHOR_RT_API int64_t ichor_sync_mutex_get(uint64_t h) {
    if (!h) return 0;
    return ((ichor_mutex_t*)(uintptr_t)h)->value;
}

ICHOR_RT_API void ichor_sync_mutex_set(uint64_t h, int64_t v) {
    if (!h) return;
    ((ichor_mutex_t*)(uintptr_t)h)->value = v;
}

/* ======================== Reusable Generation Barrier ======================== */

typedef struct {
    pthread_mutex_t mu;
    pthread_cond_t cv;
    int64_t parties;
    int64_t count;
    uint64_t generation;
} ichor_barrier_t;

ICHOR_RT_API uint64_t ichor_sync_barrier_create(int64_t parties) {
    if (parties <= 0) parties = 1;
    ichor_barrier_t* b = (ichor_barrier_t*)calloc(1, sizeof(ichor_barrier_t));
    if (!b) return 0;
    pthread_mutex_init(&b->mu, NULL);
    pthread_cond_init(&b->cv, NULL);
    b->parties = parties;
    b->count = 0;
    b->generation = 0;
    return (uint64_t)(uintptr_t)b;
}

ICHOR_RT_API void ichor_sync_barrier_destroy(uint64_t h) {
    if (!h) return;
    ichor_barrier_t* b = (ichor_barrier_t*)(uintptr_t)h;
    pthread_cond_destroy(&b->cv);
    pthread_mutex_destroy(&b->mu);
    free(b);
}

ICHOR_RT_API bool ichor_sync_barrier_wait(uint64_t h) {
    if (!h) return false;
    ichor_barrier_t* b = (ichor_barrier_t*)(uintptr_t)h;
    pthread_mutex_lock(&b->mu);
    uint64_t gen = b->generation;
    b->count += 1;
    if (b->count >= b->parties) {
        b->count = 0;
        b->generation += 1;
        pthread_cond_broadcast(&b->cv);
        pthread_mutex_unlock(&b->mu);
        return true; /* leader */
    }
    while (b->generation == gen) {
        pthread_cond_wait(&b->cv, &b->mu);
    }
    pthread_mutex_unlock(&b->mu);
    return false;
}

/* ======================== Semaphore ======================== */

typedef struct {
    pthread_mutex_t mu;
    pthread_cond_t cv;
    int64_t permits;
} ichor_sem_t;

ICHOR_RT_API uint64_t ichor_sync_sem_create(int64_t permits) {
    if (permits < 0) permits = 0;
    ichor_sem_t* s = (ichor_sem_t*)calloc(1, sizeof(ichor_sem_t));
    if (!s) return 0;
    pthread_mutex_init(&s->mu, NULL);
    pthread_cond_init(&s->cv, NULL);
    s->permits = permits;
    return (uint64_t)(uintptr_t)s;
}

ICHOR_RT_API void ichor_sync_sem_destroy(uint64_t h) {
    if (!h) return;
    ichor_sem_t* s = (ichor_sem_t*)(uintptr_t)h;
    pthread_cond_destroy(&s->cv);
    pthread_mutex_destroy(&s->mu);
    free(s);
}

ICHOR_RT_API void ichor_sync_sem_acquire(uint64_t h) {
    if (!h) return;
    ichor_sem_t* s = (ichor_sem_t*)(uintptr_t)h;
    pthread_mutex_lock(&s->mu);
    while (s->permits <= 0) {
        pthread_cond_wait(&s->cv, &s->mu);
    }
    s->permits -= 1;
    pthread_mutex_unlock(&s->mu);
}

ICHOR_RT_API bool ichor_sync_sem_try_acquire(uint64_t h) {
    if (!h) return false;
    ichor_sem_t* s = (ichor_sem_t*)(uintptr_t)h;
    pthread_mutex_lock(&s->mu);
    bool ok = false;
    if (s->permits > 0) {
        s->permits -= 1;
        ok = true;
    }
    pthread_mutex_unlock(&s->mu);
    return ok;
}

ICHOR_RT_API void ichor_sync_sem_release(uint64_t h, int64_t count) {
    if (!h || count <= 0) return;
    ichor_sem_t* s = (ichor_sem_t*)(uintptr_t)h;
    pthread_mutex_lock(&s->mu);
    s->permits += count;
    if (count == 1) pthread_cond_signal(&s->cv);
    else pthread_cond_broadcast(&s->cv);
    pthread_mutex_unlock(&s->mu);
}

ICHOR_RT_API int64_t ichor_sync_sem_available(uint64_t h) {
    if (!h) return 0;
    ichor_sem_t* s = (ichor_sem_t*)(uintptr_t)h;
    pthread_mutex_lock(&s->mu);
    int64_t p = s->permits;
    pthread_mutex_unlock(&s->mu);
    return p;
}

/* ======================== Countdown Latch ======================== */

typedef struct {
    pthread_mutex_t mu;
    pthread_cond_t cv;
    int64_t count;
} ichor_latch_t;

ICHOR_RT_API uint64_t ichor_sync_latch_create(int64_t count) {
    if (count < 0) count = 0;
    ichor_latch_t* l = (ichor_latch_t*)calloc(1, sizeof(ichor_latch_t));
    if (!l) return 0;
    pthread_mutex_init(&l->mu, NULL);
    pthread_cond_init(&l->cv, NULL);
    l->count = count;
    return (uint64_t)(uintptr_t)l;
}

ICHOR_RT_API void ichor_sync_latch_destroy(uint64_t h) {
    if (!h) return;
    ichor_latch_t* l = (ichor_latch_t*)(uintptr_t)h;
    pthread_cond_destroy(&l->cv);
    pthread_mutex_destroy(&l->mu);
    free(l);
}

ICHOR_RT_API void ichor_sync_latch_count_down(uint64_t h) {
    if (!h) return;
    ichor_latch_t* l = (ichor_latch_t*)(uintptr_t)h;
    pthread_mutex_lock(&l->mu);
    if (l->count > 0) {
        l->count -= 1;
        if (l->count == 0) pthread_cond_broadcast(&l->cv);
    }
    pthread_mutex_unlock(&l->mu);
}

ICHOR_RT_API void ichor_sync_latch_wait(uint64_t h) {
    if (!h) return;
    ichor_latch_t* l = (ichor_latch_t*)(uintptr_t)h;
    pthread_mutex_lock(&l->mu);
    while (l->count > 0) {
        pthread_cond_wait(&l->cv, &l->mu);
    }
    pthread_mutex_unlock(&l->mu);
}

ICHOR_RT_API bool ichor_sync_latch_try_wait(uint64_t h) {
    if (!h) return true;
    ichor_latch_t* l = (ichor_latch_t*)(uintptr_t)h;
    pthread_mutex_lock(&l->mu);
    bool done = (l->count <= 0);
    pthread_mutex_unlock(&l->mu);
    return done;
}

ICHOR_RT_API int64_t ichor_sync_latch_count(uint64_t h) {
    if (!h) return 0;
    ichor_latch_t* l = (ichor_latch_t*)(uintptr_t)h;
    pthread_mutex_lock(&l->mu);
    int64_t c = l->count;
    pthread_mutex_unlock(&l->mu);
    return c;
}

/* ======================== Bounded & Unbounded MPMC Channels ======================== */

typedef struct {
    _Alignas(64) pthread_mutex_t mu;
    pthread_cond_t not_empty;
    pthread_cond_t not_full;
    int64_t* buf;
    int64_t cap;
    int64_t head;
    int64_t tail;
    int64_t len;
    bool bounded;
    bool closed;
} ichor_chan_t;

ICHOR_RT_API uint64_t ichor_sync_chan_bounded_create(int64_t cap) {
    if (cap <= 0) cap = 1;
    ichor_chan_t* ch = NULL;
    if (posix_memalign((void**)&ch, 64, sizeof(ichor_chan_t)) != 0 || !ch) return 0;
    memset(ch, 0, sizeof(ichor_chan_t));
    ch->buf = (int64_t*)malloc((size_t)cap * sizeof(int64_t));
    if (!ch->buf) { free(ch); return 0; }
    pthread_mutex_init(&ch->mu, NULL);
    pthread_cond_init(&ch->not_empty, NULL);
    pthread_cond_init(&ch->not_full, NULL);
    ch->cap = cap;
    ch->bounded = true;
    return (uint64_t)(uintptr_t)ch;
}

ICHOR_RT_API uint64_t ichor_sync_chan_unbounded_create(void) {
    ichor_chan_t* ch = NULL;
    if (posix_memalign((void**)&ch, 64, sizeof(ichor_chan_t)) != 0 || !ch) return 0;
    memset(ch, 0, sizeof(ichor_chan_t));
    ch->cap = 64;
    ch->buf = (int64_t*)malloc((size_t)ch->cap * sizeof(int64_t));
    if (!ch->buf) { free(ch); return 0; }
    pthread_mutex_init(&ch->mu, NULL);
    pthread_cond_init(&ch->not_empty, NULL);
    pthread_cond_init(&ch->not_full, NULL);
    ch->bounded = false;
    return (uint64_t)(uintptr_t)ch;
}

ICHOR_RT_API void ichor_sync_chan_destroy(uint64_t h) {
    if (!h) return;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    pthread_cond_destroy(&ch->not_empty);
    pthread_cond_destroy(&ch->not_full);
    pthread_mutex_destroy(&ch->mu);
    free(ch->buf);
    free(ch);
}

static inline bool ichor_chan_grow_locked(ichor_chan_t* ch) {
    int64_t new_cap = ch->cap * 2;
    int64_t* nbuf = (int64_t*)malloc((size_t)new_cap * sizeof(int64_t));
    if (!nbuf) return false;
    for (int64_t i = 0; i < ch->len; ++i) {
        nbuf[i] = ch->buf[(ch->head + i) % ch->cap];
    }
    free(ch->buf);
    ch->buf = nbuf;
    ch->cap = new_cap;
    ch->head = 0;
    ch->tail = ch->len;
    return true;
}

ICHOR_RT_API int64_t ichor_sync_chan_send(uint64_t h, int64_t val) {
    if (!h) return -1;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    pthread_mutex_lock(&ch->mu);
    if (ch->bounded) {
        while (!ch->closed && ch->len >= ch->cap) {
            pthread_cond_wait(&ch->not_full, &ch->mu);
        }
    }
    if (ch->closed) {
        pthread_mutex_unlock(&ch->mu);
        return -1;
    }
    if (!ch->bounded && ch->len >= ch->cap) {
        if (!ichor_chan_grow_locked(ch)) {
            pthread_mutex_unlock(&ch->mu);
            return -12;
        }
    }
    ch->buf[ch->tail] = val;
    ch->tail = (ch->tail + 1) % ch->cap;
    ch->len += 1;
    pthread_cond_signal(&ch->not_empty);
    pthread_mutex_unlock(&ch->mu);
    return 0;
}

ICHOR_RT_API int64_t ichor_sync_chan_try_send(uint64_t h, int64_t val) {
    if (!h) return -1;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    pthread_mutex_lock(&ch->mu);
    if (ch->closed) {
        pthread_mutex_unlock(&ch->mu);
        return -1;
    }
    if (ch->bounded && ch->len >= ch->cap) {
        pthread_mutex_unlock(&ch->mu);
        return 1; /* full */
    }
    if (!ch->bounded && ch->len >= ch->cap) {
        if (!ichor_chan_grow_locked(ch)) {
            pthread_mutex_unlock(&ch->mu);
            return -12;
        }
    }
    ch->buf[ch->tail] = val;
    ch->tail = (ch->tail + 1) % ch->cap;
    ch->len += 1;
    pthread_cond_signal(&ch->not_empty);
    pthread_mutex_unlock(&ch->mu);
    return 0;
}

ICHOR_RT_API int64_t ichor_sync_chan_recv(uint64_t h, uint64_t out_ptr) {
    if (!h) return -1;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    pthread_mutex_lock(&ch->mu);
    while (ch->len == 0 && !ch->closed) {
        pthread_cond_wait(&ch->not_empty, &ch->mu);
    }
    if (ch->len == 0 && ch->closed) {
        pthread_mutex_unlock(&ch->mu);
        return -1;
    }
    int64_t val = ch->buf[ch->head];
    ch->head = (ch->head + 1) % ch->cap;
    ch->len -= 1;
    if (out_ptr) *((int64_t*)(uintptr_t)out_ptr) = val;
    if (ch->bounded) pthread_cond_signal(&ch->not_full);
    pthread_mutex_unlock(&ch->mu);
    return 0;
}

ICHOR_RT_API int64_t ichor_sync_chan_try_recv(uint64_t h, uint64_t out_ptr) {
    if (!h) return -1;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    pthread_mutex_lock(&ch->mu);
    if (ch->len == 0) {
        int64_t rc = ch->closed ? -1 : 1;
        pthread_mutex_unlock(&ch->mu);
        return rc;
    }
    int64_t val = ch->buf[ch->head];
    ch->head = (ch->head + 1) % ch->cap;
    ch->len -= 1;
    if (out_ptr) *((int64_t*)(uintptr_t)out_ptr) = val;
    if (ch->bounded) pthread_cond_signal(&ch->not_full);
    pthread_mutex_unlock(&ch->mu);
    return 0;
}

ICHOR_RT_API void ichor_sync_chan_close(uint64_t h) {
    if (!h) return;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    pthread_mutex_lock(&ch->mu);
    ch->closed = true;
    pthread_cond_broadcast(&ch->not_empty);
    pthread_cond_broadcast(&ch->not_full);
    pthread_mutex_unlock(&ch->mu);
}

ICHOR_RT_API bool ichor_sync_chan_is_closed(uint64_t h) {
    if (!h) return true;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    pthread_mutex_lock(&ch->mu);
    bool c = ch->closed;
    pthread_mutex_unlock(&ch->mu);
    return c;
}

ICHOR_RT_API int64_t ichor_sync_chan_len(uint64_t h) {
    if (!h) return 0;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    pthread_mutex_lock(&ch->mu);
    int64_t l = ch->len;
    pthread_mutex_unlock(&ch->mu);
    return l;
}

/* ======================== Cancel Token ======================== */

typedef struct ichor_cancel_tok_s {
    _Alignas(64) _Atomic int64_t cancelled;
    _Atomic int64_t refcount;
    struct ichor_cancel_tok_s* parent;
} ichor_cancel_tok_t;

static inline void ichor_cancel_tok_retain(ichor_cancel_tok_t* t) {
    if (!t) return;
    atomic_fetch_add_explicit(&t->refcount, 1, memory_order_relaxed);
}

static inline void ichor_cancel_tok_release(ichor_cancel_tok_t* t) {
    while (t) {
        if (atomic_fetch_sub_explicit(&t->refcount, 1, memory_order_acq_rel) == 1) {
            ichor_cancel_tok_t* parent = t->parent;
            free(t);
            t = parent;
        } else {
            break;
        }
    }
}

ICHOR_RT_API uint64_t ichor_task_rt_cancel_token_create(uint64_t parent_h) {
    ichor_cancel_tok_t* t = NULL;
    if (posix_memalign((void**)&t, 64, sizeof(ichor_cancel_tok_t)) != 0 || !t) return 0;
    atomic_init(&t->cancelled, 0);
    atomic_init(&t->refcount, 1);
    t->parent = (ichor_cancel_tok_t*)(uintptr_t)parent_h;
    ichor_cancel_tok_retain(t->parent);
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API void ichor_task_rt_cancel_token_cancel(uint64_t h) {
    if (!h) return;
    ichor_cancel_tok_t* t = (ichor_cancel_tok_t*)(uintptr_t)h;
    atomic_store_explicit(&t->cancelled, 1, memory_order_release);
}

static inline bool ichor_cancel_tok_check(ichor_cancel_tok_t* t) {
    while (t) {
        if (atomic_load_explicit(&t->cancelled, memory_order_acquire) != 0) return true;
        t = t->parent;
    }
    return false;
}

ICHOR_RT_API bool ichor_task_rt_cancel_token_is_cancelled(uint64_t h) {
    return ichor_cancel_tok_check((ichor_cancel_tok_t*)(uintptr_t)h);
}

ICHOR_RT_API void ichor_task_rt_cancel_token_destroy(uint64_t h) {
    if (h) ichor_cancel_tok_release((ichor_cancel_tok_t*)(uintptr_t)h);
}

/* ======================== M:N Work-Stealing Executor + Blocking Pool ======================== */

#define ICHOR_DEQUE_CAP 4096
#define ICHOR_DEQUE_MASK (ICHOR_DEQUE_CAP - 1)
#define ICHOR_COOP_BUDGET_INIT 128

#define ICHOR_POLL_PENDING 0
#define ICHOR_POLL_READY 1
#define ICHOR_POLL_CANCELLED 2

#define ICHOR_TASK_POLL_IDLE 0
#define ICHOR_TASK_POLL_SCHEDULED 1
#define ICHOR_TASK_POLL_RUNNING 2
#define ICHOR_TASK_POLL_RUNNING_NOTIFIED 3
#define ICHOR_TASK_POLL_COMPLETE 4

typedef int64_t (*ichor_task_fn_t)(uint64_t);
typedef int64_t (*ichor_poll_fn_t)(uint64_t, uint64_t);
typedef void* (*ichor_void_fn_t)(void*);

typedef enum {
    ICHOR_TASK_KIND_SYNC = 0,
    ICHOR_TASK_KIND_POLL = 1,
    ICHOR_TASK_KIND_VOID_PTR = 2
} ichor_task_kind_t;

struct ichor_rt_s;
struct ichor_scope_group_s;

typedef struct ichor_task_s {
    ichor_task_kind_t kind;
    ichor_task_fn_t fn;
    ichor_poll_fn_t poll_fn;
    ichor_void_fn_t void_fn;
    uint64_t arg;
    void* void_arg;
    bool read_result_i64;
    bool free_arg_on_done;
    struct ichor_rt_s* rt;
    struct ichor_scope_group_s* group;
    ichor_cancel_tok_t* cancel_tok;
    _Atomic int64_t poll_state;
    _Atomic int64_t cancelled;
    _Atomic int64_t done;
    int64_t result;
    _Atomic int64_t refcount; /* 1 for handle + 1 for runtime execution (or 1 for detached) */
    pthread_mutex_t mu;
    pthread_cond_t cv;
    struct ichor_task_s* next; /* for global overflow / blocking queue */
} ichor_task_t;

typedef struct ichor_scope_group_s {
    struct ichor_rt_s* rt;
    ichor_cancel_tok_t* cancel;
    bool cancel_on_error;
    pthread_mutex_t mu;
    pthread_cond_t done_cv;
    ichor_task_t** tasks;
    size_t len;
    size_t cap;
    _Atomic int64_t remaining;
    _Atomic int64_t failed;
    int64_t first_err;
    int64_t completed;
    int64_t cancelled;
    int64_t sum;
} ichor_scope_group_t;

typedef struct {
    _Alignas(64) _Atomic int64_t top;
    _Alignas(64) _Atomic int64_t bottom;
    _Alignas(64) _Atomic(ichor_task_t*) buffer[ICHOR_DEQUE_CAP];
} ichor_ws_deque_t;

struct ichor_rt_s;

typedef struct {
    struct ichor_rt_s* rt;
    int64_t worker_id;
    uint64_t rng_state;
    pthread_t thread;
    ichor_ws_deque_t deque;
} ichor_worker_t;

typedef struct ichor_rt_s {
    int64_t num_workers;
    ichor_worker_t* workers;

    /* Global overflow injection queue */
    _Alignas(64) pthread_mutex_t global_mu;
    pthread_cond_t global_cv;
    ichor_task_t* global_head;
    ichor_task_t* global_tail;
    _Atomic int64_t global_len;
    _Atomic int64_t shutdown;
    _Atomic int64_t steal_count;
    _Atomic int64_t active_tasks;

    /* Dedicated blocking thread pool (prevents w5 fixed-pool starvation) */
    _Alignas(64) pthread_mutex_t blk_mu;
    pthread_cond_t blk_cv;
    ichor_task_t* blk_head;
    ichor_task_t* blk_tail;
    int64_t blk_threads_count;
    int64_t blk_idle_threads;
    int64_t blk_max_threads;
    pthread_t blk_threads[64];
} ichor_rt_t;

static _Thread_local ichor_worker_t* ichor_tls_worker = NULL;
static _Thread_local ichor_task_t* ichor_tls_current_task = NULL;
static _Thread_local int64_t ichor_tls_coop_budget = ICHOR_COOP_BUDGET_INIT;

ICHOR_RT_API bool ichor_task_rt_current_cancelled(void) {
    ichor_task_t* t = ichor_tls_current_task;
    if (!t) return false;
    if (atomic_load_explicit(&t->cancelled, memory_order_acquire) != 0) return true;
    return ichor_cancel_tok_check(t->cancel_tok);
}

ICHOR_RT_API bool ichor_task_rt_coop_tick(void) {
    ichor_tls_coop_budget -= 1;
    if (ichor_tls_coop_budget <= 0) {
        ichor_tls_coop_budget = ICHOR_COOP_BUDGET_INIT;
        return true;
    }
    return false;
}

ICHOR_RT_API void ichor_task_rt_yield_now(void) {
    ichor_tls_coop_budget = ICHOR_COOP_BUDGET_INIT;
    sched_yield();
}

static inline void ichor_rt_schedule_task(ichor_rt_t* rt, ichor_task_t* task);
ICHOR_RT_API void ichor_task_rt_waker_wake(uint64_t waker_h);

static inline void ichor_task_release(ichor_task_t* t) {
    if (!t) return;
    if (atomic_fetch_sub_explicit(&t->refcount, 1, memory_order_acq_rel) == 1) {
        if (t->cancel_tok) {
            ichor_cancel_tok_release(t->cancel_tok);
            t->cancel_tok = NULL;
        }
        pthread_cond_destroy(&t->cv);
        pthread_mutex_destroy(&t->mu);
        free(t);
    }
}

static inline void ichor_task_complete(ichor_task_t* t, int64_t res) {
    if (t->free_arg_on_done && t->arg != 0) {
        free((void*)(uintptr_t)t->arg);
        t->arg = 0;
    }
    pthread_mutex_lock(&t->mu);
    t->result = res;
    atomic_store_explicit(&t->poll_state, ICHOR_TASK_POLL_COMPLETE, memory_order_release);
    atomic_store_explicit(&t->done, 1, memory_order_release);
    pthread_cond_broadcast(&t->cv);
    pthread_mutex_unlock(&t->mu);

    ichor_scope_group_t* g = t->group;
    if (g) {
        pthread_mutex_lock(&g->mu);
        if (g->cancel_on_error) {
            if (res < 0) {
                if (res == -125) {
                    g->cancelled += 1;
                }
                if (atomic_exchange_explicit(&g->failed, 1, memory_order_acq_rel) == 0) {
                    g->first_err = res;
                    if (g->cancel) {
                        atomic_store_explicit(&g->cancel->cancelled, 1, memory_order_release);
                    }
                    for (size_t i = 0; i < g->len; ++i) {
                        ichor_task_t* sib = g->tasks[i];
                        if (sib && sib != t) {
                            atomic_store_explicit(&sib->cancelled, 1, memory_order_release);
                            if (sib->kind == ICHOR_TASK_KIND_POLL) {
                                ichor_task_rt_waker_wake((uint64_t)(uintptr_t)sib);
                            }
                        }
                    }
                }
            } else {
                g->completed += 1;
                g->sum += res;
            }
        } else {
            g->completed += 1;
        }
        int64_t rem = atomic_fetch_sub_explicit(&g->remaining, 1, memory_order_acq_rel) - 1;
        if (rem == 0) {
            pthread_cond_broadcast(&g->done_cv);
        }
        pthread_mutex_unlock(&g->mu);
    }
}

/* Lock-free Chase-Lev deque operations */
static inline bool ichor_deque_push(ichor_ws_deque_t* d, ichor_task_t* task) {
    int64_t b = atomic_load_explicit(&d->bottom, memory_order_relaxed);
    int64_t t = atomic_load_explicit(&d->top, memory_order_acquire);
    if (b - t >= ICHOR_DEQUE_CAP - 1) {
        return false; /* full -> spill to global queue */
    }
    atomic_store_explicit(&d->buffer[b & ICHOR_DEQUE_MASK], task, memory_order_relaxed);
    atomic_store_explicit(&d->bottom, b + 1, memory_order_release);
    return true;
}

static inline ichor_task_t* ichor_deque_pop(ichor_ws_deque_t* d) {
    int64_t b = atomic_load_explicit(&d->bottom, memory_order_relaxed) - 1;
    atomic_store_explicit(&d->bottom, b, memory_order_seq_cst);
    int64_t t = atomic_load_explicit(&d->top, memory_order_seq_cst);
    ichor_task_t* task = NULL;
    if (t <= b) {
        task = atomic_load_explicit(&d->buffer[b & ICHOR_DEQUE_MASK], memory_order_relaxed);
        if (t == b) {
            int64_t exp = t;
            if (!atomic_compare_exchange_strong_explicit(
                    &d->top, &exp, t + 1, memory_order_seq_cst, memory_order_relaxed)) {
                task = NULL;
            }
            atomic_store_explicit(&d->bottom, b + 1, memory_order_release);
        }
    } else {
        atomic_store_explicit(&d->bottom, b + 1, memory_order_release);
    }
    return task;
}

static inline ichor_task_t* ichor_deque_steal(ichor_ws_deque_t* d) {
    int64_t t = atomic_load_explicit(&d->top, memory_order_seq_cst);
    int64_t b = atomic_load_explicit(&d->bottom, memory_order_seq_cst);
    if (t < b) {
        ichor_task_t* task = atomic_load_explicit(&d->buffer[t & ICHOR_DEQUE_MASK], memory_order_relaxed);
        int64_t exp = t;
        if (atomic_compare_exchange_strong_explicit(
                &d->top, &exp, t + 1, memory_order_seq_cst, memory_order_relaxed)) {
            return task;
        }
    }
    return NULL;
}

static inline void ichor_rt_push_global(ichor_rt_t* rt, ichor_task_t* task) {
    pthread_mutex_lock(&rt->global_mu);
    task->next = NULL;
    if (rt->global_tail) {
        rt->global_tail->next = task;
        rt->global_tail = task;
    } else {
        rt->global_head = task;
        rt->global_tail = task;
    }
    atomic_fetch_add_explicit(&rt->global_len, 1, memory_order_release);
    pthread_cond_signal(&rt->global_cv);
    pthread_mutex_unlock(&rt->global_mu);
}

static inline ichor_task_t* ichor_rt_pop_global_locked(ichor_rt_t* rt) {
    ichor_task_t* t = rt->global_head;
    if (t) {
        rt->global_head = t->next;
        if (!rt->global_head) rt->global_tail = NULL;
        t->next = NULL;
        atomic_fetch_sub_explicit(&rt->global_len, 1, memory_order_release);
    }
    return t;
}

static inline void ichor_rt_schedule_task(ichor_rt_t* rt, ichor_task_t* task) {
    ichor_worker_t* w = ichor_tls_worker;
    if (w && w->rt == rt) {
        if (ichor_deque_push(&w->deque, task)) {
            pthread_mutex_lock(&rt->global_mu);
            pthread_cond_signal(&rt->global_cv);
            pthread_mutex_unlock(&rt->global_mu);
            return;
        }
    }
    ichor_rt_push_global(rt, task);
}

ICHOR_RT_API void ichor_task_rt_waker_wake(uint64_t waker_h) {
    if (!waker_h) return;
    ichor_task_t* task = (ichor_task_t*)(uintptr_t)waker_h;
    int64_t st = atomic_load_explicit(&task->poll_state, memory_order_acquire);
    for (;;) {
        if (st == ICHOR_TASK_POLL_COMPLETE ||
            st == ICHOR_TASK_POLL_SCHEDULED ||
            st == ICHOR_TASK_POLL_RUNNING_NOTIFIED) {
            return;
        }
        if (st == ICHOR_TASK_POLL_RUNNING) {
            if (atomic_compare_exchange_weak_explicit(
                    &task->poll_state, &st, ICHOR_TASK_POLL_RUNNING_NOTIFIED,
                    memory_order_acq_rel, memory_order_acquire)) {
                return;
            }
            continue;
        }
        if (st == ICHOR_TASK_POLL_IDLE) {
            if (atomic_compare_exchange_weak_explicit(
                    &task->poll_state, &st, ICHOR_TASK_POLL_SCHEDULED,
                    memory_order_acq_rel, memory_order_acquire)) {
                if (task->rt) {
                    ichor_rt_schedule_task(task->rt, task);
                }
                return;
            }
            continue;
        }
        return;
    }
}

static inline void ichor_rt_exec_task(ichor_rt_t* rt, ichor_task_t* task) {
    if (atomic_load_explicit(&task->cancelled, memory_order_acquire) != 0 ||
        ichor_cancel_tok_check(task->cancel_tok)) {
        ichor_task_complete(task, -125 /* ECANCELED */);
        atomic_fetch_sub_explicit(&rt->active_tasks, 1, memory_order_release);
        ichor_task_release(task);
        return;
    }

    ichor_task_t* prev_task = ichor_tls_current_task;
    ichor_tls_current_task = task;
    ichor_tls_coop_budget = ICHOR_COOP_BUDGET_INIT;

    if (task->kind == ICHOR_TASK_KIND_POLL) {
        atomic_store_explicit(&task->poll_state, ICHOR_TASK_POLL_RUNNING, memory_order_release);
        int64_t status = task->poll_fn(task->arg, (uint64_t)(uintptr_t)task);
        ichor_tls_current_task = prev_task;
        if (status == ICHOR_POLL_PENDING) {
            int64_t st = atomic_load_explicit(&task->poll_state, memory_order_acquire);
            for (;;) {
                if (st == ICHOR_TASK_POLL_RUNNING_NOTIFIED) {
                    if (atomic_compare_exchange_weak_explicit(
                            &task->poll_state, &st, ICHOR_TASK_POLL_SCHEDULED,
                            memory_order_acq_rel, memory_order_acquire)) {
                        ichor_rt_push_global(rt, task);
                        return;
                    }
                    continue;
                }
                if (st == ICHOR_TASK_POLL_RUNNING) {
                    if (atomic_compare_exchange_weak_explicit(
                            &task->poll_state, &st, ICHOR_TASK_POLL_IDLE,
                            memory_order_acq_rel, memory_order_acquire)) {
                        return;
                    }
                    continue;
                }
                return;
            }
        } else if (status == ICHOR_POLL_CANCELLED) {
            ichor_task_complete(task, -125 /* ECANCELED */);
            atomic_fetch_sub_explicit(&rt->active_tasks, 1, memory_order_release);
            ichor_task_release(task);
        } else {
            int64_t out_val = 0;
            if (task->read_result_i64 && task->arg != 0) {
                out_val = ((int64_t*)(uintptr_t)task->arg)[1];
            }
            ichor_task_complete(task, out_val);
            atomic_fetch_sub_explicit(&rt->active_tasks, 1, memory_order_release);
            ichor_task_release(task);
        }
    } else if (task->kind == ICHOR_TASK_KIND_VOID_PTR) {
        task->void_fn(task->void_arg);
        ichor_tls_current_task = prev_task;
        ichor_task_complete(task, 0);
        atomic_fetch_sub_explicit(&rt->active_tasks, 1, memory_order_release);
        ichor_task_release(task);
    } else {
        int64_t res = task->fn(task->arg);
        ichor_tls_current_task = prev_task;
        ichor_task_complete(task, res);
        atomic_fetch_sub_explicit(&rt->active_tasks, 1, memory_order_release);
        ichor_task_release(task);
    }
}

static inline ichor_task_t* ichor_worker_find_task(ichor_worker_t* w) {
    ichor_rt_t* rt = w->rt;
    /* 1. Try local deque LIFO */
    ichor_task_t* t = ichor_deque_pop(&w->deque);
    if (t) return t;

    /* 2. Try global overflow queue */
    if (atomic_load_explicit(&rt->global_len, memory_order_acquire) > 0) {
        pthread_mutex_lock(&rt->global_mu);
        t = ichor_rt_pop_global_locked(rt);
        pthread_mutex_unlock(&rt->global_mu);
        if (t) return t;
    }

    /* 3. Work-stealing from peer workers via xorshift64 */
    if (rt->num_workers > 1) {
        uint64_t x = w->rng_state;
        x ^= x << 13; x ^= x >> 7; x ^= x << 17;
        w->rng_state = x ? x : 0x9e3779b97f4a7c15ULL;
        int64_t start = (int64_t)(w->rng_state % (uint64_t)rt->num_workers);
        for (int64_t i = 0; i < rt->num_workers; ++i) {
            int64_t victim = (start + i) % rt->num_workers;
            if (victim == w->worker_id) continue;
            t = ichor_deque_steal(&rt->workers[victim].deque);
            if (t) {
                atomic_fetch_add_explicit(&rt->steal_count, 1, memory_order_relaxed);
                return t;
            }
        }
    }
    return NULL;
}

static void* ichor_worker_main(void* arg) {
    ichor_worker_t* w = (ichor_worker_t*)arg;
    ichor_rt_t* rt = w->rt;
    ichor_tls_worker = w;

    for (;;) {
        ichor_task_t* t = ichor_worker_find_task(w);
        if (t) {
            ichor_rt_exec_task(rt, t);
            continue;
        }
        /* Brief spin before parking to catch bursty steals with low latency */
        bool found = false;
        for (int spin = 0; spin < 32; ++spin) {
            ichor_sync_cpu_relax();
            t = ichor_worker_find_task(w);
            if (t) {
                ichor_rt_exec_task(rt, t);
                found = true;
                break;
            }
        }
        if (found) continue;

        pthread_mutex_lock(&rt->global_mu);
        t = ichor_rt_pop_global_locked(rt);
        if (t) {
            pthread_mutex_unlock(&rt->global_mu);
            ichor_rt_exec_task(rt, t);
            continue;
        }
        if (atomic_load_explicit(&rt->shutdown, memory_order_acquire) != 0 &&
            atomic_load_explicit(&rt->active_tasks, memory_order_acquire) <= 0) {
            pthread_mutex_unlock(&rt->global_mu);
            break;
        }
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_nsec += 1000000L; /* 1ms max park so peer deque pushes are never missed */
        if (ts.tv_nsec >= 1000000000L) { ts.tv_sec += 1; ts.tv_nsec -= 1000000000L; }
        pthread_cond_timedwait(&rt->global_cv, &rt->global_mu, &ts);
        pthread_mutex_unlock(&rt->global_mu);
    }

    ichor_tls_worker = NULL;
    return NULL;
}

static void* ichor_blocking_worker_main(void* arg) {
    ichor_rt_t* rt = (ichor_rt_t*)arg;
    for (;;) {
        pthread_mutex_lock(&rt->blk_mu);
        while (!rt->blk_head && atomic_load_explicit(&rt->shutdown, memory_order_acquire) == 0) {
            rt->blk_idle_threads += 1;
            pthread_cond_wait(&rt->blk_cv, &rt->blk_mu);
            rt->blk_idle_threads -= 1;
        }
        ichor_task_t* task = rt->blk_head;
        if (task) {
            rt->blk_head = task->next;
            if (!rt->blk_head) rt->blk_tail = NULL;
            task->next = NULL;
        }
        pthread_mutex_unlock(&rt->blk_mu);

        if (!task) {
            if (atomic_load_explicit(&rt->shutdown, memory_order_acquire) != 0) break;
            continue;
        }

        if (atomic_load_explicit(&task->cancelled, memory_order_acquire) != 0 ||
            ichor_cancel_tok_check(task->cancel_tok)) {
            ichor_task_complete(task, -125);
        } else {
            ichor_task_t* prev = ichor_tls_current_task;
            ichor_tls_current_task = task;
            int64_t res = task->fn(task->arg);
            ichor_tls_current_task = prev;
            ichor_task_complete(task, res);
        }
        ichor_task_release(task);
    }
    return NULL;
}

ICHOR_RT_API uint64_t ichor_task_rt_create(int64_t num_workers) {
    if (num_workers <= 0) num_workers = ichor_sync_hw_concurrency();
    if (num_workers > 64) num_workers = 64;
    ichor_rt_t* rt = NULL;
    if (posix_memalign((void**)&rt, 64, sizeof(ichor_rt_t)) != 0 || !rt) return 0;
    memset(rt, 0, sizeof(ichor_rt_t));
    rt->num_workers = num_workers;
    rt->blk_max_threads = 64;
    pthread_mutex_init(&rt->global_mu, NULL);
    pthread_cond_init(&rt->global_cv, NULL);
    pthread_mutex_init(&rt->blk_mu, NULL);
    pthread_cond_init(&rt->blk_cv, NULL);
    atomic_init(&rt->shutdown, 0);
    atomic_init(&rt->steal_count, 0);
    atomic_init(&rt->active_tasks, 0);

    if (posix_memalign((void**)&rt->workers, 64, (size_t)num_workers * sizeof(ichor_worker_t)) != 0 || !rt->workers) {
        pthread_cond_destroy(&rt->global_cv);
        pthread_mutex_destroy(&rt->global_mu);
        pthread_cond_destroy(&rt->blk_cv);
        pthread_mutex_destroy(&rt->blk_mu);
        free(rt);
        return 0;
    }
    memset(rt->workers, 0, (size_t)num_workers * sizeof(ichor_worker_t));
    for (int64_t i = 0; i < num_workers; ++i) {
        rt->workers[i].rt = rt;
        rt->workers[i].worker_id = i;
        rt->workers[i].rng_state = 0x9e3779b97f4a7c15ULL ^ ((uint64_t)(i + 1) * 0xbf58476d1ce4e5b9ULL);
        atomic_init(&rt->workers[i].deque.top, 0);
        atomic_init(&rt->workers[i].deque.bottom, 0);
    }
    for (int64_t i = 0; i < num_workers; ++i) {
        if (pthread_create(&rt->workers[i].thread, NULL, ichor_worker_main, &rt->workers[i]) != 0) {
            atomic_store_explicit(&rt->shutdown, 1, memory_order_release);
            pthread_mutex_lock(&rt->global_mu);
            pthread_cond_broadcast(&rt->global_cv);
            pthread_mutex_unlock(&rt->global_mu);
            for (int64_t j = 0; j < i; ++j) {
                pthread_join(rt->workers[j].thread, NULL);
            }
            pthread_cond_destroy(&rt->global_cv);
            pthread_mutex_destroy(&rt->global_mu);
            pthread_cond_destroy(&rt->blk_cv);
            pthread_mutex_destroy(&rt->blk_mu);
            free(rt->workers);
            free(rt);
            return 0;
        }
    }
    return (uint64_t)(uintptr_t)rt;
}

ICHOR_RT_API void ichor_task_rt_destroy(uint64_t rt_h) {
    if (!rt_h) return;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    atomic_store_explicit(&rt->shutdown, 1, memory_order_release);

    pthread_mutex_lock(&rt->global_mu);
    pthread_cond_broadcast(&rt->global_cv);
    pthread_mutex_unlock(&rt->global_mu);

    for (int64_t i = 0; i < rt->num_workers; ++i) {
        pthread_join(rt->workers[i].thread, NULL);
    }

    int64_t joined = 0;
    for (;;) {
        pthread_mutex_lock(&rt->blk_mu);
        pthread_cond_broadcast(&rt->blk_cv);
        if (joined >= rt->blk_threads_count) {
            pthread_mutex_unlock(&rt->blk_mu);
            break;
        }
        pthread_t tid = rt->blk_threads[joined++];
        pthread_mutex_unlock(&rt->blk_mu);
        pthread_join(tid, NULL);
    }

    pthread_cond_destroy(&rt->global_cv);
    pthread_mutex_destroy(&rt->global_mu);
    pthread_cond_destroy(&rt->blk_cv);
    pthread_mutex_destroy(&rt->blk_mu);
    free(rt->workers);
    free(rt);
}

ICHOR_RT_API int64_t ichor_task_rt_worker_count(uint64_t rt_h) {
    if (!rt_h) return 0;
    return ((ichor_rt_t*)(uintptr_t)rt_h)->num_workers;
}

ICHOR_RT_API int64_t ichor_task_rt_steal_count(uint64_t rt_h) {
    if (!rt_h) return 0;
    return atomic_load_explicit(&((ichor_rt_t*)(uintptr_t)rt_h)->steal_count, memory_order_relaxed);
}

static inline ichor_task_t* ichor_alloc_task(
    ichor_rt_t* rt,
    ichor_task_kind_t kind,
    uint64_t fn_ptr,
    uint64_t arg,
    uint64_t cancel_tok_h,
    bool read_result_i64,
    bool free_arg_on_done,
    ichor_scope_group_t* group,
    int64_t init_refcount
) {
    ichor_task_t* t = (ichor_task_t*)calloc(1, sizeof(ichor_task_t));
    if (!t) return NULL;
    t->kind = kind;
    if (kind == ICHOR_TASK_KIND_POLL) {
        t->poll_fn = (ichor_poll_fn_t)(uintptr_t)fn_ptr;
    } else if (kind == ICHOR_TASK_KIND_VOID_PTR) {
        t->void_fn = (ichor_void_fn_t)(uintptr_t)fn_ptr;
        t->void_arg = (void*)(uintptr_t)arg;
    } else {
        t->fn = (ichor_task_fn_t)(uintptr_t)fn_ptr;
    }
    t->arg = arg;
    t->read_result_i64 = read_result_i64;
    t->free_arg_on_done = free_arg_on_done;
    t->rt = rt;
    t->group = group;
    t->cancel_tok = (ichor_cancel_tok_t*)(uintptr_t)cancel_tok_h;
    ichor_cancel_tok_retain(t->cancel_tok);
    atomic_init(&t->poll_state, ICHOR_TASK_POLL_SCHEDULED);
    atomic_init(&t->cancelled, 0);
    atomic_init(&t->done, 0);
    atomic_init(&t->refcount, init_refcount);
    pthread_mutex_init(&t->mu, NULL);
    pthread_cond_init(&t->cv, NULL);
    return t;
}

static pthread_once_t ichor_default_rt_once = PTHREAD_ONCE_INIT;
static uint64_t ichor_default_rt_handle = 0;

static void ichor_default_rt_atexit(void) {
    if (ichor_default_rt_handle != 0) {
        ichor_task_rt_destroy(ichor_default_rt_handle);
        ichor_default_rt_handle = 0;
    }
}

static void ichor_default_rt_init(void) {
    ichor_default_rt_handle = ichor_task_rt_create(0);
    if (ichor_default_rt_handle != 0) {
        atexit(ichor_default_rt_atexit);
    }
}

ICHOR_RT_API uint64_t ichor_task_rt_default(void) {
    pthread_once(&ichor_default_rt_once, ichor_default_rt_init);
    return ichor_default_rt_handle;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn(uint64_t rt_h, uint64_t fn_ptr, uint64_t arg) {
    if (!rt_h || !fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(rt, ICHOR_TASK_KIND_SYNC, fn_ptr, arg, 0, false, false, NULL, 2);
    if (!t) return 0;
    atomic_fetch_add_explicit(&rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(rt, t);
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn_with_cancel(uint64_t rt_h, uint64_t fn_ptr, uint64_t arg, uint64_t cancel_tok_h) {
    if (!rt_h || !fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(rt, ICHOR_TASK_KIND_SYNC, fn_ptr, arg, cancel_tok_h, false, false, NULL, 2);
    if (!t) return 0;
    atomic_fetch_add_explicit(&rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(rt, t);
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn_poll(uint64_t rt_h, uint64_t poll_fn_ptr, uint64_t state_ptr, uint64_t cancel_tok_h) {
    if (!rt_h || !poll_fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(rt, ICHOR_TASK_KIND_POLL, poll_fn_ptr, state_ptr, cancel_tok_h, true, false, NULL, 2);
    if (!t) return 0;
    atomic_fetch_add_explicit(&rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(rt, t);
    return (uint64_t)(uintptr_t)t;
}

static inline uint64_t ichor_task_rt_spawn_blocking_internal(
    uint64_t rt_h,
    uint64_t fn_ptr,
    uint64_t arg,
    uint64_t cancel_tok_h,
    ichor_scope_group_t* group
) {
    if (!rt_h || !fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(rt, ICHOR_TASK_KIND_SYNC, fn_ptr, arg, cancel_tok_h, false, false, group, 2);
    if (!t) return 0;

    pthread_mutex_lock(&rt->blk_mu);
    if (atomic_load_explicit(&rt->shutdown, memory_order_acquire) != 0) {
        pthread_mutex_unlock(&rt->blk_mu);
        if (t->cancel_tok) ichor_cancel_tok_release(t->cancel_tok);
        pthread_cond_destroy(&t->cv);
        pthread_mutex_destroy(&t->mu);
        free(t);
        return 0;
    }
    ichor_task_t* prev_tail = rt->blk_tail;
    if (prev_tail) {
        prev_tail->next = t;
        rt->blk_tail = t;
    } else {
        rt->blk_head = t;
        rt->blk_tail = t;
    }
    if (rt->blk_idle_threads == 0 && rt->blk_threads_count < rt->blk_max_threads) {
        pthread_t tid;
        if (pthread_create(&tid, NULL, ichor_blocking_worker_main, rt) == 0) {
            rt->blk_threads[rt->blk_threads_count++] = tid;
        } else if (rt->blk_threads_count == 0) {
            if (prev_tail) {
                prev_tail->next = NULL;
                rt->blk_tail = prev_tail;
            } else {
                rt->blk_head = NULL;
                rt->blk_tail = NULL;
            }
            pthread_mutex_unlock(&rt->blk_mu);
            if (t->cancel_tok) ichor_cancel_tok_release(t->cancel_tok);
            pthread_cond_destroy(&t->cv);
            pthread_mutex_destroy(&t->mu);
            free(t);
            return 0;
        }
    }
    pthread_cond_signal(&rt->blk_cv);
    pthread_mutex_unlock(&rt->blk_mu);
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn_blocking(uint64_t rt_h, uint64_t fn_ptr, uint64_t arg, uint64_t cancel_tok_h) {
    return ichor_task_rt_spawn_blocking_internal(rt_h, fn_ptr, arg, cancel_tok_h, NULL);
}

ICHOR_RT_API int64_t ichor_task_rt_join(uint64_t handle_h) {
    if (!handle_h) return 0;
    ichor_task_t* t = (ichor_task_t*)(uintptr_t)handle_h;

    /* Worker-assisted join: if called on a worker thread, help run tasks while waiting so nested fork-join never deadlocks! */
    ichor_worker_t* w = ichor_tls_worker;
    if (w) {
        while (atomic_load_explicit(&t->done, memory_order_acquire) == 0) {
            ichor_task_t* help = ichor_worker_find_task(w);
            if (help) {
                ichor_rt_exec_task(w->rt, help);
            } else {
                ichor_sync_cpu_relax();
            }
        }
        return t->result;
    }

    pthread_mutex_lock(&t->mu);
    while (atomic_load_explicit(&t->done, memory_order_acquire) == 0) {
        pthread_cond_wait(&t->cv, &t->mu);
    }
    int64_t res = t->result;
    pthread_mutex_unlock(&t->mu);
    return res;
}

ICHOR_RT_API int64_t ichor_task_rt_try_join(uint64_t handle_h, uint64_t out_ptr) {
    if (!handle_h) return -1;
    ichor_task_t* t = (ichor_task_t*)(uintptr_t)handle_h;
    if (atomic_load_explicit(&t->done, memory_order_acquire) == 0) {
        return 1; /* pending */
    }
    if (out_ptr) *((int64_t*)(uintptr_t)out_ptr) = t->result;
    return 0; /* ready */
}

ICHOR_RT_API void ichor_task_rt_cancel(uint64_t handle_h) {
    if (!handle_h) return;
    ichor_task_t* t = (ichor_task_t*)(uintptr_t)handle_h;
    atomic_store_explicit(&t->cancelled, 1, memory_order_release);
    if (t->kind == ICHOR_TASK_KIND_POLL) {
        ichor_task_rt_waker_wake(handle_h);
    }
}

ICHOR_RT_API bool ichor_task_rt_is_cancelled(uint64_t handle_h) {
    if (!handle_h) return false;
    ichor_task_t* t = (ichor_task_t*)(uintptr_t)handle_h;
    return atomic_load_explicit(&t->cancelled, memory_order_acquire) != 0 ||
           ichor_cancel_tok_check(t->cancel_tok);
}

ICHOR_RT_API void ichor_task_rt_handle_destroy(uint64_t handle_h) {
    if (!handle_h) return;
    ichor_task_release((ichor_task_t*)(uintptr_t)handle_h);
}

ICHOR_RT_API int64_t ichor_task_rt_block_on_poll(uint64_t poll_fn_ptr, uint64_t frame_ptr) {
    if (!poll_fn_ptr) return 0;
    uint64_t rt_h = ichor_task_rt_default();
    if (!rt_h) {
        ichor_poll_fn_t pfn = (ichor_poll_fn_t)(uintptr_t)poll_fn_ptr;
        while (pfn(frame_ptr, 0) == ICHOR_POLL_PENDING) {
            sched_yield();
        }
        return 0;
    }
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(rt, ICHOR_TASK_KIND_POLL, poll_fn_ptr, frame_ptr, 0, false, false, NULL, 2);
    if (!t) return 0;
    atomic_fetch_add_explicit(&rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(rt, t);
    int64_t res = ichor_task_rt_join((uint64_t)(uintptr_t)t);
    ichor_task_release(t);
    return res;
}

/* ======================== RwLock ======================== */

typedef struct {
    _Alignas(64) pthread_rwlock_t rw;
    int64_t value;
} ichor_rwlock_t;

ICHOR_RT_API uint64_t ichor_sync_rwlock_create(int64_t init) {
    ichor_rwlock_t* r = NULL;
    if (posix_memalign((void**)&r, 64, sizeof(ichor_rwlock_t)) != 0 || !r) return 0;
    pthread_rwlock_init(&r->rw, NULL);
    r->value = init;
    return (uint64_t)(uintptr_t)r;
}

ICHOR_RT_API void ichor_sync_rwlock_destroy(uint64_t h) {
    if (!h) return;
    ichor_rwlock_t* r = (ichor_rwlock_t*)(uintptr_t)h;
    pthread_rwlock_destroy(&r->rw);
    free(r);
}

ICHOR_RT_API void ichor_sync_rwlock_read_lock(uint64_t h) {
    if (!h) return;
    pthread_rwlock_rdlock(&((ichor_rwlock_t*)(uintptr_t)h)->rw);
}

ICHOR_RT_API bool ichor_sync_rwlock_try_read_lock(uint64_t h) {
    if (!h) return false;
    return pthread_rwlock_tryrdlock(&((ichor_rwlock_t*)(uintptr_t)h)->rw) == 0;
}

ICHOR_RT_API void ichor_sync_rwlock_write_lock(uint64_t h) {
    if (!h) return;
    pthread_rwlock_wrlock(&((ichor_rwlock_t*)(uintptr_t)h)->rw);
}

ICHOR_RT_API bool ichor_sync_rwlock_try_write_lock(uint64_t h) {
    if (!h) return false;
    return pthread_rwlock_trywrlock(&((ichor_rwlock_t*)(uintptr_t)h)->rw) == 0;
}

ICHOR_RT_API void ichor_sync_rwlock_unlock(uint64_t h) {
    if (!h) return;
    pthread_rwlock_unlock(&((ichor_rwlock_t*)(uintptr_t)h)->rw);
}

ICHOR_RT_API int64_t ichor_sync_rwlock_get(uint64_t h) {
    if (!h) return 0;
    return ((ichor_rwlock_t*)(uintptr_t)h)->value;
}

ICHOR_RT_API void ichor_sync_rwlock_set(uint64_t h, int64_t v) {
    if (!h) return;
    ((ichor_rwlock_t*)(uintptr_t)h)->value = v;
}

/* ======================== Unified Executor Scope Group & Detached Tasks ======================== */

static inline ichor_scope_group_t* ichor_scope_group_new(ichor_rt_t* rt, uint64_t parent_cancel_h, bool cancel_on_error) {
    ichor_scope_group_t* g = (ichor_scope_group_t*)calloc(1, sizeof(ichor_scope_group_t));
    if (!g) return NULL;
    g->rt = rt;
    g->cancel = (ichor_cancel_tok_t*)(uintptr_t)ichor_task_rt_cancel_token_create(parent_cancel_h);
    g->cancel_on_error = cancel_on_error;
    pthread_mutex_init(&g->mu, NULL);
    pthread_cond_init(&g->done_cv, NULL);
    atomic_init(&g->remaining, 0);
    atomic_init(&g->failed, 0);
    return g;
}

static inline void ichor_scope_group_track_locked(ichor_scope_group_t* g, ichor_task_t* t) {
    if (g->len >= g->cap) {
        size_t new_cap = g->cap ? g->cap * 2 : 16;
        ichor_task_t** next = (ichor_task_t**)realloc(g->tasks, new_cap * sizeof(ichor_task_t*));
        if (next) {
            g->tasks = next;
            g->cap = new_cap;
        }
    }
    if (g->len < g->cap) {
        g->tasks[g->len++] = t;
    } else {
        ichor_task_release(t);
    }
}

static inline void ichor_scope_group_wait_and_free(ichor_scope_group_t* g, int64_t* out_stats) {
    if (!g) return;
    ichor_worker_t* w = ichor_tls_worker;
    if (w && w->rt == g->rt) {
        while (atomic_load_explicit(&g->remaining, memory_order_acquire) > 0) {
            ichor_task_t* help = ichor_worker_find_task(w);
            if (help) {
                ichor_rt_exec_task(w->rt, help);
            } else {
                sched_yield();
            }
        }
        /* Ensure the last completing worker has finished cond_broadcast + unlock before destroying g->mu. */
        pthread_mutex_lock(&g->mu);
        pthread_mutex_unlock(&g->mu);
    } else {
        pthread_mutex_lock(&g->mu);
        while (atomic_load_explicit(&g->remaining, memory_order_acquire) > 0) {
            pthread_cond_wait(&g->done_cv, &g->mu);
        }
        pthread_mutex_unlock(&g->mu);
    }

    if (out_stats) {
        out_stats[0] = (atomic_load_explicit(&g->failed, memory_order_acquire) == 0) ? 1 : 0;
        out_stats[1] = g->first_err;
        out_stats[2] = g->completed;
        out_stats[3] = g->cancelled;
        out_stats[4] = g->sum;
    }

    for (size_t i = 0; i < g->len; ++i) {
        if (g->tasks[i]) {
            ichor_task_release(g->tasks[i]);
        }
    }
    free(g->tasks);
    if (g->cancel) {
        ichor_cancel_tok_release(g->cancel);
    }
    pthread_cond_destroy(&g->done_cv);
    pthread_mutex_destroy(&g->mu);
    free(g);
}

ICHOR_RT_API uint64_t ichor_task_rt_scope_create(uint64_t rt_h, uint64_t parent_cancel_h) {
    if (!rt_h) rt_h = ichor_task_rt_default();
    if (!rt_h) return 0;
    ichor_scope_group_t* g = ichor_scope_group_new((ichor_rt_t*)(uintptr_t)rt_h, parent_cancel_h, true);
    return (uint64_t)(uintptr_t)g;
}

ICHOR_RT_API void ichor_task_rt_scope_spawn(uint64_t scope_h, uint64_t fn_ptr, uint64_t arg) {
    if (!scope_h || !fn_ptr) return;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    ichor_task_t* t = ichor_alloc_task(
        g->rt, ICHOR_TASK_KIND_SYNC, fn_ptr, arg,
        (uint64_t)(uintptr_t)g->cancel, false, false, g, 2
    );
    if (!t) return;
    pthread_mutex_lock(&g->mu);
    atomic_fetch_add_explicit(&g->remaining, 1, memory_order_acq_rel);
    ichor_scope_group_track_locked(g, t);
    pthread_mutex_unlock(&g->mu);
    atomic_fetch_add_explicit(&g->rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(g->rt, t);
}

ICHOR_RT_API void ichor_task_rt_scope_spawn_poll(uint64_t scope_h, uint64_t poll_fn_ptr, uint64_t state_ptr) {
    if (!scope_h || !poll_fn_ptr) return;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    ichor_task_t* t = ichor_alloc_task(
        g->rt, ICHOR_TASK_KIND_POLL, poll_fn_ptr, state_ptr,
        (uint64_t)(uintptr_t)g->cancel, true, false, g, 2
    );
    if (!t) return;
    pthread_mutex_lock(&g->mu);
    atomic_fetch_add_explicit(&g->remaining, 1, memory_order_acq_rel);
    ichor_scope_group_track_locked(g, t);
    pthread_mutex_unlock(&g->mu);
    atomic_fetch_add_explicit(&g->rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(g->rt, t);
}

ICHOR_RT_API void ichor_task_rt_scope_spawn_blocking(uint64_t scope_h, uint64_t fn_ptr, uint64_t arg) {
    if (!scope_h || !fn_ptr) return;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    atomic_fetch_add_explicit(&g->remaining, 1, memory_order_acq_rel);
    uint64_t h = ichor_task_rt_spawn_blocking_internal(
        (uint64_t)(uintptr_t)g->rt, fn_ptr, arg, (uint64_t)(uintptr_t)g->cancel, g
    );
    if (!h) {
        pthread_mutex_lock(&g->mu);
        int64_t rem = atomic_fetch_sub_explicit(&g->remaining, 1, memory_order_acq_rel) - 1;
        if (rem == 0) pthread_cond_broadcast(&g->done_cv);
        pthread_mutex_unlock(&g->mu);
        return;
    }
    pthread_mutex_lock(&g->mu);
    ichor_scope_group_track_locked(g, (ichor_task_t*)(uintptr_t)h);
    pthread_mutex_unlock(&g->mu);
}

ICHOR_RT_API void ichor_task_rt_scope_cancel(uint64_t scope_h) {
    if (!scope_h) return;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    if (g->cancel) {
        atomic_store_explicit(&g->cancel->cancelled, 1, memory_order_release);
    }
    pthread_mutex_lock(&g->mu);
    for (size_t i = 0; i < g->len; ++i) {
        ichor_task_t* t = g->tasks[i];
        if (t) {
            atomic_store_explicit(&t->cancelled, 1, memory_order_release);
            if (t->kind == ICHOR_TASK_KIND_POLL) {
                ichor_task_rt_waker_wake((uint64_t)(uintptr_t)t);
            }
        }
    }
    pthread_mutex_unlock(&g->mu);
}

ICHOR_RT_API bool ichor_task_rt_scope_is_cancelled(uint64_t scope_h) {
    if (!scope_h) return false;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    return ichor_cancel_tok_check(g->cancel);
}

ICHOR_RT_API int64_t ichor_task_rt_scope_task_count(uint64_t scope_h) {
    if (!scope_h) return 0;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    pthread_mutex_lock(&g->mu);
    int64_t n = (int64_t)g->len;
    pthread_mutex_unlock(&g->mu);
    return n;
}

ICHOR_RT_API void ichor_task_rt_scope_join_all(uint64_t scope_h, uint64_t out_stats_ptr) {
    if (!scope_h) return;
    ichor_scope_group_wait_and_free(
        (ichor_scope_group_t*)(uintptr_t)scope_h,
        (int64_t*)(uintptr_t)out_stats_ptr
    );
}

ICHOR_RT_API uint64_t ichor_sync_scope_enter(void) {
    uint64_t rt_h = ichor_task_rt_default();
    if (!rt_h) return 0;
    ichor_scope_group_t* g = ichor_scope_group_new((ichor_rt_t*)(uintptr_t)rt_h, 0, false);
    return (uint64_t)(uintptr_t)g;
}

ICHOR_RT_API void ichor_sync_scope_spawn(uint64_t scope_h, void* (*fn)(void*), void* arg) {
    if (!scope_h) {
        fn(arg);
        return;
    }
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    ichor_task_t* t = ichor_alloc_task(
        g->rt, ICHOR_TASK_KIND_VOID_PTR, (uint64_t)(uintptr_t)fn, (uint64_t)(uintptr_t)arg,
        (uint64_t)(uintptr_t)g->cancel, false, false, g, 2
    );
    if (!t) {
        fn(arg);
        return;
    }
    pthread_mutex_lock(&g->mu);
    atomic_fetch_add_explicit(&g->remaining, 1, memory_order_acq_rel);
    ichor_scope_group_track_locked(g, t);
    pthread_mutex_unlock(&g->mu);
    atomic_fetch_add_explicit(&g->rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(g->rt, t);
}

ICHOR_RT_API void ichor_sync_scope_spawn_poll(uint64_t scope_h, uint64_t poll_fn_ptr, void* frame_ptr) {
    if (!poll_fn_ptr) {
        free(frame_ptr);
        return;
    }
    if (!scope_h) {
        ichor_poll_fn_t pfn = (ichor_poll_fn_t)(uintptr_t)poll_fn_ptr;
        while (pfn((uint64_t)(uintptr_t)frame_ptr, 0) == ICHOR_POLL_PENDING) {
            sched_yield();
        }
        free(frame_ptr);
        return;
    }
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    ichor_task_t* t = ichor_alloc_task(
        g->rt, ICHOR_TASK_KIND_POLL, poll_fn_ptr, (uint64_t)(uintptr_t)frame_ptr,
        (uint64_t)(uintptr_t)g->cancel, false, true, g, 2
    );
    if (!t) {
        ichor_poll_fn_t pfn = (ichor_poll_fn_t)(uintptr_t)poll_fn_ptr;
        while (pfn((uint64_t)(uintptr_t)frame_ptr, 0) == ICHOR_POLL_PENDING) {
            sched_yield();
        }
        free(frame_ptr);
        return;
    }
    pthread_mutex_lock(&g->mu);
    atomic_fetch_add_explicit(&g->remaining, 1, memory_order_acq_rel);
    ichor_scope_group_track_locked(g, t);
    pthread_mutex_unlock(&g->mu);
    atomic_fetch_add_explicit(&g->rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(g->rt, t);
}

ICHOR_RT_API void ichor_sync_scope_join(uint64_t scope_h) {
    if (!scope_h) return;
    ichor_scope_group_wait_and_free((ichor_scope_group_t*)(uintptr_t)scope_h, NULL);
}

ICHOR_RT_API void ichor_sync_thread_spawn_detached(void* (*fn)(void*), void* arg) {
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    pthread_t tid;
    if (pthread_create(&tid, &attr, fn, arg) != 0) {
        fn(arg);
    }
    pthread_attr_destroy(&attr);
}

ICHOR_RT_API void ichor_sync_detached_spawn_poll(uint64_t poll_fn_ptr, void* frame_ptr) {
    if (!poll_fn_ptr) {
        free(frame_ptr);
        return;
    }
    uint64_t rt_h = ichor_task_rt_default();
    if (!rt_h) {
        ichor_poll_fn_t pfn = (ichor_poll_fn_t)(uintptr_t)poll_fn_ptr;
        while (pfn((uint64_t)(uintptr_t)frame_ptr, 0) == ICHOR_POLL_PENDING) {
            sched_yield();
        }
        free(frame_ptr);
        return;
    }
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(
        rt, ICHOR_TASK_KIND_POLL, poll_fn_ptr, (uint64_t)(uintptr_t)frame_ptr,
        0, false, true, NULL, 1
    );
    if (!t) {
        free(frame_ptr);
        return;
    }
    atomic_fetch_add_explicit(&rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(rt, t);
}
"#;
