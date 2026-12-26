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
#if defined(__linux__)
#include <linux/futex.h>
#include <sys/syscall.h>
#endif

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
    struct ichor_cancel_tok_s* parent;
} ichor_cancel_tok_t;

ICHOR_RT_API uint64_t ichor_task_rt_cancel_token_create(uint64_t parent_h) {
    ichor_cancel_tok_t* t = NULL;
    if (posix_memalign((void**)&t, 64, sizeof(ichor_cancel_tok_t)) != 0 || !t) return 0;
    atomic_init(&t->cancelled, 0);
    t->parent = (ichor_cancel_tok_t*)(uintptr_t)parent_h;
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
    if (h) free((void*)(uintptr_t)h);
}

/* ======================== M:N Work-Stealing Executor + Blocking Pool ======================== */

#define ICHOR_DEQUE_CAP 4096
#define ICHOR_DEQUE_MASK (ICHOR_DEQUE_CAP - 1)
#define ICHOR_GLOBAL_RING_CAP 4096
#define ICHOR_GLOBAL_RING_MASK (ICHOR_GLOBAL_RING_CAP - 1)
#define ICHOR_COOP_BUDGET_INIT 128

#define ICHOR_TASK_RUNNING    0u
#define ICHOR_TASK_HAS_WAITER 1u
#define ICHOR_TASK_DONE       2u

#define ICHOR_WORKER_ACTIVE   0u
#define ICHOR_WORKER_PARKED   1u
#define ICHOR_WORKER_NOTIFIED 2u

#define ICHOR_TASK_SLAB_SIZE      256
#define ICHOR_TASK_POOL_MAX_SLABS 64
#define ICHOR_LOCAL_FREE_MAX      128
#define ICHOR_LOCAL_FREE_BATCH    32

#if defined(__linux__)
static inline void ichor_futex_wait(_Atomic uint32_t* addr, uint32_t expected) {
    (void)syscall(SYS_futex, (uint32_t*)addr, FUTEX_WAIT_PRIVATE, expected, NULL, NULL, 0);
}

static inline void ichor_futex_wake_one(_Atomic uint32_t* addr) {
    (void)syscall(SYS_futex, (uint32_t*)addr, FUTEX_WAKE_PRIVATE, 1, NULL, NULL, 0);
}

static inline void ichor_futex_wake_all(_Atomic uint32_t* addr) {
    (void)syscall(SYS_futex, (uint32_t*)addr, FUTEX_WAKE_PRIVATE, INT32_MAX, NULL, NULL, 0);
}
#else
#define ICHOR_TASK_WAIT_BUCKETS 64
typedef struct {
    _Alignas(64) pthread_mutex_t mu;
    pthread_cond_t cv;
} ichor_task_wait_bucket_t;

static ichor_task_wait_bucket_t ichor_g_task_wait_buckets[ICHOR_TASK_WAIT_BUCKETS] = {
    [0 ... ICHOR_TASK_WAIT_BUCKETS - 1] = { PTHREAD_MUTEX_INITIALIZER, PTHREAD_COND_INITIALIZER }
};

static inline ichor_task_wait_bucket_t* ichor_task_wait_bucket(const void* t) {
    return &ichor_g_task_wait_buckets[(((uintptr_t)t) >> 6) & (ICHOR_TASK_WAIT_BUCKETS - 1)];
}
#endif

typedef int64_t (*ichor_task_fn_t)(uint64_t);

typedef struct ichor_task_s {
    ichor_task_fn_t fn;
    uint64_t arg;
    ichor_cancel_tok_t* cancel_tok;
    int64_t result;
    struct ichor_task_s* next; /* for global overflow / blocking queue / slab freelist */
    _Atomic int64_t refcount; /* 1 for handle + 1 for runtime execution */
    _Atomic int64_t cancelled;
    _Atomic uint32_t wait_state; /* RUNNING / HAS_WAITER / DONE */
    uint8_t is_poll;
    uint8_t from_slab;
    uint8_t _pad[2];
} ichor_task_t;

typedef struct {
    _Alignas(64) _Atomic int64_t top;
    _Alignas(64) _Atomic int64_t bottom;
    _Alignas(64) _Atomic(ichor_task_t*) buffer[ICHOR_DEQUE_CAP];
} ichor_ws_deque_t;

typedef struct {
    _Atomic uint64_t seq;
    ichor_task_t* data;
} ichor_mpmc_cell_t;

typedef struct {
    _Alignas(64) _Atomic uint64_t enq_pos;
    _Alignas(64) _Atomic uint64_t deq_pos;
    _Alignas(64) ichor_mpmc_cell_t buffer[ICHOR_GLOBAL_RING_CAP];
} ichor_global_ring_t;

static inline void ichor_global_ring_init(ichor_global_ring_t* q) {
    atomic_init(&q->enq_pos, 0);
    atomic_init(&q->deq_pos, 0);
    for (uint64_t i = 0; i < ICHOR_GLOBAL_RING_CAP; ++i) {
        atomic_init(&q->buffer[i].seq, i);
        q->buffer[i].data = NULL;
    }
}

static inline bool ichor_global_ring_push(ichor_global_ring_t* q, ichor_task_t* data) {
    ichor_mpmc_cell_t* cell;
    uint64_t pos = atomic_load_explicit(&q->enq_pos, memory_order_relaxed);
    for (;;) {
        cell = &q->buffer[pos & ICHOR_GLOBAL_RING_MASK];
        uint64_t seq = atomic_load_explicit(&cell->seq, memory_order_acquire);
        intptr_t diff = (intptr_t)seq - (intptr_t)pos;
        if (diff == 0) {
            if (atomic_compare_exchange_weak_explicit(
                    &q->enq_pos, &pos, pos + 1, memory_order_relaxed, memory_order_relaxed)) {
                break;
            }
        } else if (diff < 0) {
            return false; /* full -> fall back to overflow linked list */
        } else {
            pos = atomic_load_explicit(&q->enq_pos, memory_order_relaxed);
        }
    }
    cell->data = data;
    atomic_store_explicit(&cell->seq, pos + 1, memory_order_release);
    return true;
}

static inline ichor_task_t* ichor_global_ring_pop(ichor_global_ring_t* q) {
    ichor_mpmc_cell_t* cell;
    uint64_t pos = atomic_load_explicit(&q->deq_pos, memory_order_relaxed);
    for (;;) {
        cell = &q->buffer[pos & ICHOR_GLOBAL_RING_MASK];
        uint64_t seq = atomic_load_explicit(&cell->seq, memory_order_acquire);
        intptr_t diff = (intptr_t)seq - (intptr_t)(pos + 1);
        if (diff == 0) {
            if (atomic_compare_exchange_weak_explicit(
                    &q->deq_pos, &pos, pos + 1, memory_order_relaxed, memory_order_relaxed)) {
                break;
            }
        } else if (diff < 0) {
            return NULL; /* empty */
        } else {
            pos = atomic_load_explicit(&q->deq_pos, memory_order_relaxed);
        }
    }
    ichor_task_t* data = cell->data;
    atomic_store_explicit(&cell->seq, pos + ICHOR_GLOBAL_RING_CAP, memory_order_release);
    return data;
}

struct ichor_rt_s;

typedef struct {
    _Alignas(64) struct ichor_rt_s* rt;
    int64_t worker_id;
    uint64_t rng_state;
    pthread_t thread;
    ichor_task_t* local_free;
    int64_t local_free_count;
    _Alignas(64) _Atomic uint32_t park_state;
#if !defined(__linux__)
    pthread_mutex_t park_mu;
    pthread_cond_t park_cv;
#endif
    ichor_ws_deque_t deque;
} ichor_worker_t;

typedef struct ichor_rt_s {
    int64_t num_workers;
    ichor_worker_t* workers;

    /* Lock-free MPMC global injection ring (FIFO fast path) */
    ichor_global_ring_t global_ring;

    /* Global overflow injection queue (unbounded fallback when ring is full) */
    _Alignas(64) pthread_mutex_t global_mu;
    ichor_task_t* global_head;
    ichor_task_t* global_tail;

    _Alignas(64) _Atomic int64_t global_len;
    _Alignas(64) _Atomic int64_t shutdown;
    _Alignas(64) _Atomic int64_t steal_count;
    _Alignas(64) _Atomic int64_t active_tasks;

    /* Lock-free worker parker state: bitmask of parked workers (bits 0..num_workers-1) */
    _Alignas(64) _Atomic uint64_t parked_workers;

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

/* Process-wide intrusive slab pool for ichor_task_t (safe even if handles are freed after rt_destroy) */
typedef struct {
    _Alignas(64) pthread_mutex_t mu;
    ichor_task_t* free_head;
    size_t slab_count;
    ichor_task_t* slabs[ICHOR_TASK_POOL_MAX_SLABS];
} ichor_task_pool_t;

static ichor_task_pool_t ichor_g_task_pool = {
    .mu = PTHREAD_MUTEX_INITIALIZER,
    .free_head = NULL,
    .slab_count = 0
};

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

static inline bool ichor_task_pool_grow_locked(void) {
    if (ichor_g_task_pool.slab_count >= ICHOR_TASK_POOL_MAX_SLABS) {
        return false;
    }
    ichor_task_t* slab = NULL;
    if (posix_memalign((void**)&slab, 64, (size_t)ICHOR_TASK_SLAB_SIZE * sizeof(ichor_task_t)) != 0 || !slab) {
        return false;
    }
    memset(slab, 0, (size_t)ICHOR_TASK_SLAB_SIZE * sizeof(ichor_task_t));
    for (int i = 0; i < ICHOR_TASK_SLAB_SIZE; ++i) {
        slab[i].from_slab = 1;
        slab[i].next = (i + 1 < ICHOR_TASK_SLAB_SIZE) ? &slab[i + 1] : ichor_g_task_pool.free_head;
    }
    ichor_g_task_pool.free_head = &slab[0];
    ichor_g_task_pool.slabs[ichor_g_task_pool.slab_count++] = slab;
    return true;
}

static inline void ichor_task_pool_flush_local(ichor_worker_t* w, int64_t count) {
    if (!w || count <= 0 || !w->local_free) return;
    ichor_task_t* head = w->local_free;
    ichor_task_t* tail = head;
    int64_t n = 1;
    while (n < count && tail->next) {
        tail = tail->next;
        n += 1;
    }
    w->local_free = tail->next;
    w->local_free_count -= n;
    pthread_mutex_lock(&ichor_g_task_pool.mu);
    tail->next = ichor_g_task_pool.free_head;
    ichor_g_task_pool.free_head = head;
    pthread_mutex_unlock(&ichor_g_task_pool.mu);
}

static inline void ichor_task_pool_return(ichor_task_t* t) {
    if (!t) return;
    if (!t->from_slab) {
        free(t);
        return;
    }
    ichor_worker_t* w = ichor_tls_worker;
    if (w) {
        t->next = w->local_free;
        w->local_free = t;
        w->local_free_count += 1;
        if (w->local_free_count >= ICHOR_LOCAL_FREE_MAX) {
            ichor_task_pool_flush_local(w, ICHOR_LOCAL_FREE_MAX / 2);
        }
    } else {
        pthread_mutex_lock(&ichor_g_task_pool.mu);
        t->next = ichor_g_task_pool.free_head;
        ichor_g_task_pool.free_head = t;
        pthread_mutex_unlock(&ichor_g_task_pool.mu);
    }
}

static inline void ichor_task_release(ichor_task_t* t) {
    if (!t) return;
    if (atomic_fetch_sub_explicit(&t->refcount, 1, memory_order_acq_rel) == 1) {
        ichor_task_pool_return(t);
    }
}

static inline void ichor_task_complete(ichor_task_t* t, int64_t res) {
    t->result = res;
    uint32_t prev = atomic_exchange_explicit(&t->wait_state, ICHOR_TASK_DONE, memory_order_acq_rel);
    if (prev == ICHOR_TASK_HAS_WAITER) {
#if defined(__linux__)
        ichor_futex_wake_all(&t->wait_state);
#else
        ichor_task_wait_bucket_t* b = ichor_task_wait_bucket(t);
        pthread_mutex_lock(&b->mu);
        pthread_cond_broadcast(&b->cv);
        pthread_mutex_unlock(&b->mu);
#endif
    }
}

/* Lock-free worker parker wake helpers */
static inline void ichor_worker_unpark(ichor_worker_t* w) {
#if defined(__linux__)
    atomic_store_explicit(&w->park_state, ICHOR_WORKER_NOTIFIED, memory_order_release);
    ichor_futex_wake_one(&w->park_state);
#else
    pthread_mutex_lock(&w->park_mu);
    atomic_store_explicit(&w->park_state, ICHOR_WORKER_NOTIFIED, memory_order_release);
    pthread_cond_signal(&w->park_cv);
    pthread_mutex_unlock(&w->park_mu);
#endif
}

static inline void ichor_rt_wake_one(ichor_rt_t* rt) {
    /* Dekker fence: task push is globally visible before checking parked_workers */
    atomic_thread_fence(memory_order_seq_cst);
    uint64_t mask = atomic_load_explicit(&rt->parked_workers, memory_order_acquire);
    while (mask != 0) {
        int idx = __builtin_ctzll(mask);
        uint64_t bit = 1ULL << idx;
        uint64_t prev = atomic_fetch_and_explicit(&rt->parked_workers, ~bit, memory_order_acq_rel);
        if (prev & bit) {
            ichor_worker_unpark(&rt->workers[idx]);
            return;
        }
        mask = prev & ~bit;
    }
}

static inline void ichor_rt_wake_all(ichor_rt_t* rt) {
    atomic_thread_fence(memory_order_seq_cst);
    uint64_t mask = atomic_exchange_explicit(&rt->parked_workers, 0, memory_order_acq_rel);
    while (mask != 0) {
        int idx = __builtin_ctzll(mask);
        mask &= (mask - 1);
        ichor_worker_unpark(&rt->workers[idx]);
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
    int64_t b0 = atomic_load_explicit(&d->bottom, memory_order_relaxed);
    int64_t t0 = atomic_load_explicit(&d->top, memory_order_relaxed);
    if (t0 >= b0) {
        return NULL; /* fast empty check without seq_cst store */
    }
    int64_t b = b0 - 1;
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
    int64_t t = atomic_load_explicit(&d->top, memory_order_acquire);
    int64_t b = atomic_load_explicit(&d->bottom, memory_order_acquire);
    if (t >= b) {
        return NULL; /* fast empty check without seq_cst fence */
    }
    atomic_thread_fence(memory_order_seq_cst);
    b = atomic_load_explicit(&d->bottom, memory_order_acquire);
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
    if (ichor_global_ring_push(&rt->global_ring, task)) {
        ichor_rt_wake_one(rt);
        return;
    }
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
    pthread_mutex_unlock(&rt->global_mu);
    ichor_rt_wake_one(rt);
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
            ichor_rt_wake_one(rt);
            return;
        }
    }
    ichor_rt_push_global(rt, task);
}

static inline void ichor_rt_finish_active(ichor_rt_t* rt) {
    if (atomic_fetch_sub_explicit(&rt->active_tasks, 1, memory_order_acq_rel) == 1) {
        atomic_thread_fence(memory_order_seq_cst);
        if (atomic_load_explicit(&rt->shutdown, memory_order_acquire) != 0) {
            ichor_rt_wake_all(rt);
        }
    }
}

static inline void ichor_rt_exec_task(ichor_rt_t* rt, ichor_task_t* task) {
    if (atomic_load_explicit(&task->cancelled, memory_order_acquire) != 0 ||
        ichor_cancel_tok_check(task->cancel_tok)) {
        ichor_task_complete(task, -125 /* ECANCELED */);
        ichor_rt_finish_active(rt);
        ichor_task_release(task);
        return;
    }

    ichor_task_t* prev_task = ichor_tls_current_task;
    ichor_tls_current_task = task;
    ichor_tls_coop_budget = ICHOR_COOP_BUDGET_INIT;

    if (task->is_poll) {
        int64_t pr = task->fn(task->arg);
        ichor_tls_current_task = prev_task;
        if (pr == 0) {
            /* Stackless Pending: re-enqueue to global tail for fair cooperative resumption */
            ichor_rt_push_global(rt, task);
            return;
        }
        ichor_task_complete(task, pr);
        ichor_rt_finish_active(rt);
        ichor_task_release(task);
    } else {
        int64_t res = task->fn(task->arg);
        ichor_tls_current_task = prev_task;
        ichor_task_complete(task, res);
        ichor_rt_finish_active(rt);
        ichor_task_release(task);
    }
}

static inline ichor_task_t* ichor_worker_find_task(ichor_worker_t* w) {
    ichor_rt_t* rt = w->rt;
    /* 1. Try local deque LIFO */
    ichor_task_t* t = ichor_deque_pop(&w->deque);
    if (t) return t;

    /* 2. Try lock-free global ring (FIFO fast path) */
    t = ichor_global_ring_pop(&rt->global_ring);
    if (t) return t;

    /* 3. Try global overflow queue (unbounded fallback) */
    if (atomic_load_explicit(&rt->global_len, memory_order_acquire) > 0) {
        pthread_mutex_lock(&rt->global_mu);
        t = ichor_rt_pop_global_locked(rt);
        pthread_mutex_unlock(&rt->global_mu);
        if (t) return t;
    }

    /* 4. Work-stealing from peer workers via xorshift64 */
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
        /* Brief spin before parking to catch bursty spawns/steals with low latency */
        bool found = false;
        for (int spin = 0; spin < 512; ++spin) {
            ichor_sync_cpu_relax();
            t = ichor_worker_find_task(w);
            if (t) {
                ichor_rt_exec_task(rt, t);
                found = true;
                break;
            }
        }
        if (found) continue;

        /* Dekker park protocol: mark self PARKED, set bit in parked_workers with seq_cst, then re-check all work & shutdown */
        uint64_t my_bit = 1ULL << w->worker_id;
        atomic_store_explicit(&w->park_state, ICHOR_WORKER_PARKED, memory_order_relaxed);
        atomic_fetch_or_explicit(&rt->parked_workers, my_bit, memory_order_seq_cst);

        t = ichor_worker_find_task(w);
        if (t) {
            atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
            atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
            ichor_rt_exec_task(rt, t);
            continue;
        }

        if (atomic_load_explicit(&rt->shutdown, memory_order_acquire) != 0 &&
            atomic_load_explicit(&rt->active_tasks, memory_order_acquire) <= 0) {
            atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
            atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
            break;
        }

#if defined(__linux__)
        while (atomic_load_explicit(&w->park_state, memory_order_acquire) == ICHOR_WORKER_PARKED) {
            ichor_futex_wait(&w->park_state, ICHOR_WORKER_PARKED);
        }
#else
        pthread_mutex_lock(&w->park_mu);
        while (atomic_load_explicit(&w->park_state, memory_order_acquire) == ICHOR_WORKER_PARKED) {
            pthread_cond_wait(&w->park_cv, &w->park_mu);
        }
        pthread_mutex_unlock(&w->park_mu);
#endif
        atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
        atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
    }

    if (w->local_free_count > 0) {
        ichor_task_pool_flush_local(w, w->local_free_count);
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
    ichor_global_ring_init(&rt->global_ring);
    pthread_mutex_init(&rt->global_mu, NULL);
    pthread_mutex_init(&rt->blk_mu, NULL);
    pthread_cond_init(&rt->blk_cv, NULL);
    atomic_init(&rt->global_len, 0);
    atomic_init(&rt->shutdown, 0);
    atomic_init(&rt->steal_count, 0);
    atomic_init(&rt->active_tasks, 0);
    atomic_init(&rt->parked_workers, 0);

    if (posix_memalign((void**)&rt->workers, 64, (size_t)num_workers * sizeof(ichor_worker_t)) != 0 || !rt->workers) {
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
        atomic_init(&rt->workers[i].park_state, ICHOR_WORKER_ACTIVE);
#if !defined(__linux__)
        pthread_mutex_init(&rt->workers[i].park_mu, NULL);
        pthread_cond_init(&rt->workers[i].park_cv, NULL);
#endif
        atomic_init(&rt->workers[i].deque.top, 0);
        atomic_init(&rt->workers[i].deque.bottom, 0);
    }
    for (int64_t i = 0; i < num_workers; ++i) {
        if (pthread_create(&rt->workers[i].thread, NULL, ichor_worker_main, &rt->workers[i]) != 0) {
            atomic_store_explicit(&rt->shutdown, 1, memory_order_seq_cst);
            ichor_rt_wake_all(rt);
            for (int64_t j = 0; j < i; ++j) {
                pthread_join(rt->workers[j].thread, NULL);
            }
#if !defined(__linux__)
            for (int64_t j = 0; j < num_workers; ++j) {
                pthread_cond_destroy(&rt->workers[j].park_cv);
                pthread_mutex_destroy(&rt->workers[j].park_mu);
            }
#endif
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
    atomic_store_explicit(&rt->shutdown, 1, memory_order_seq_cst);
    ichor_rt_wake_all(rt);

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

#if !defined(__linux__)
    for (int64_t i = 0; i < rt->num_workers; ++i) {
        pthread_cond_destroy(&rt->workers[i].park_cv);
        pthread_mutex_destroy(&rt->workers[i].park_mu);
    }
#endif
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

static inline ichor_task_t* ichor_alloc_task(uint64_t fn_ptr, uint64_t arg, bool is_poll, uint64_t cancel_tok_h) {
    ichor_task_t* t = NULL;
    ichor_worker_t* w = ichor_tls_worker;
    if (w) {
        if (w->local_free) {
            t = w->local_free;
            w->local_free = t->next;
            w->local_free_count -= 1;
        } else {
            pthread_mutex_lock(&ichor_g_task_pool.mu);
            if (!ichor_g_task_pool.free_head) {
                ichor_task_pool_grow_locked();
            }
            if (ichor_g_task_pool.free_head) {
                t = ichor_g_task_pool.free_head;
                ichor_task_t* cur = t->next;
                int64_t n = 0;
                ichor_task_t* batch_head = cur;
                ichor_task_t* batch_tail = NULL;
                while (cur && n < ICHOR_LOCAL_FREE_BATCH - 1) {
                    batch_tail = cur;
                    cur = cur->next;
                    n += 1;
                }
                ichor_g_task_pool.free_head = cur;
                if (batch_tail) {
                    batch_tail->next = w->local_free;
                    w->local_free = batch_head;
                    w->local_free_count += n;
                }
            }
            pthread_mutex_unlock(&ichor_g_task_pool.mu);
        }
    } else {
        pthread_mutex_lock(&ichor_g_task_pool.mu);
        if (!ichor_g_task_pool.free_head) {
            ichor_task_pool_grow_locked();
        }
        if (ichor_g_task_pool.free_head) {
            t = ichor_g_task_pool.free_head;
            ichor_g_task_pool.free_head = t->next;
        }
        pthread_mutex_unlock(&ichor_g_task_pool.mu);
    }

    if (!t) {
        t = (ichor_task_t*)calloc(1, sizeof(ichor_task_t));
        if (!t) return NULL;
        t->from_slab = 0;
    }

    t->fn = (ichor_task_fn_t)(uintptr_t)fn_ptr;
    t->arg = arg;
    t->cancel_tok = (ichor_cancel_tok_t*)(uintptr_t)cancel_tok_h;
    t->result = 0;
    t->next = NULL;
    t->is_poll = is_poll ? 1 : 0;
    atomic_store_explicit(&t->cancelled, 0, memory_order_relaxed);
    atomic_store_explicit(&t->wait_state, ICHOR_TASK_RUNNING, memory_order_relaxed);
    atomic_store_explicit(&t->refcount, 2, memory_order_relaxed);
    return t;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn(uint64_t rt_h, uint64_t fn_ptr, uint64_t arg) {
    if (!rt_h || !fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(fn_ptr, arg, false, 0);
    if (!t) return 0;
    atomic_fetch_add_explicit(&rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(rt, t);
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn_with_cancel(uint64_t rt_h, uint64_t fn_ptr, uint64_t arg, uint64_t cancel_tok_h) {
    if (!rt_h || !fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(fn_ptr, arg, false, cancel_tok_h);
    if (!t) return 0;
    atomic_fetch_add_explicit(&rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(rt, t);
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn_poll(uint64_t rt_h, uint64_t poll_fn_ptr, uint64_t state_ptr, uint64_t cancel_tok_h) {
    if (!rt_h || !poll_fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(poll_fn_ptr, state_ptr, true, cancel_tok_h);
    if (!t) return 0;
    atomic_fetch_add_explicit(&rt->active_tasks, 1, memory_order_acq_rel);
    ichor_rt_schedule_task(rt, t);
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn_blocking(uint64_t rt_h, uint64_t fn_ptr, uint64_t arg, uint64_t cancel_tok_h) {
    if (!rt_h || !fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(fn_ptr, arg, false, cancel_tok_h);
    if (!t) return 0;

    pthread_mutex_lock(&rt->blk_mu);
    if (atomic_load_explicit(&rt->shutdown, memory_order_acquire) != 0) {
        pthread_mutex_unlock(&rt->blk_mu);
        ichor_task_pool_return(t);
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
            ichor_task_pool_return(t);
            return 0;
        }
    }
    pthread_cond_signal(&rt->blk_cv);
    pthread_mutex_unlock(&rt->blk_mu);
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API int64_t ichor_task_rt_join(uint64_t handle_h) {
    if (!handle_h) return 0;
    ichor_task_t* t = (ichor_task_t*)(uintptr_t)handle_h;

    /* Fast path: already completed */
    if (atomic_load_explicit(&t->wait_state, memory_order_acquire) == ICHOR_TASK_DONE) {
        return t->result;
    }

    /* Worker-assisted join: if called on a worker thread, help run tasks while waiting so nested fork-join never deadlocks! */
    ichor_worker_t* w = ichor_tls_worker;
    if (w) {
        while (atomic_load_explicit(&t->wait_state, memory_order_acquire) != ICHOR_TASK_DONE) {
            ichor_task_t* help = ichor_worker_find_task(w);
            if (help) {
                ichor_rt_exec_task(w->rt, help);
            } else {
                ichor_sync_cpu_relax();
            }
        }
        return t->result;
    }

    /* Brief spin before blocking in kernel to avoid futex roundtrips on very short tasks */
    for (int spin = 0; spin < 32; ++spin) {
        ichor_sync_cpu_relax();
        if (atomic_load_explicit(&t->wait_state, memory_order_acquire) == ICHOR_TASK_DONE) {
            return t->result;
        }
    }

#if defined(__linux__)
    for (;;) {
        uint32_t st = atomic_load_explicit(&t->wait_state, memory_order_acquire);
        if (st == ICHOR_TASK_DONE) {
            return t->result;
        }
        if (st == ICHOR_TASK_RUNNING) {
            uint32_t exp = ICHOR_TASK_RUNNING;
            if (!atomic_compare_exchange_strong_explicit(
                    &t->wait_state, &exp, ICHOR_TASK_HAS_WAITER,
                    memory_order_acq_rel, memory_order_acquire)) {
                if (exp == ICHOR_TASK_DONE) {
                    return t->result;
                }
            }
        }
        ichor_futex_wait(&t->wait_state, ICHOR_TASK_HAS_WAITER);
    }
#else
    ichor_task_wait_bucket_t* b = ichor_task_wait_bucket(t);
    pthread_mutex_lock(&b->mu);
    for (;;) {
        uint32_t st = atomic_load_explicit(&t->wait_state, memory_order_acquire);
        if (st == ICHOR_TASK_DONE) {
            int64_t res = t->result;
            pthread_mutex_unlock(&b->mu);
            return res;
        }
        if (st == ICHOR_TASK_RUNNING) {
            uint32_t exp = ICHOR_TASK_RUNNING;
            if (!atomic_compare_exchange_strong_explicit(
                    &t->wait_state, &exp, ICHOR_TASK_HAS_WAITER,
                    memory_order_acq_rel, memory_order_acquire)) {
                if (exp == ICHOR_TASK_DONE) {
                    int64_t res = t->result;
                    pthread_mutex_unlock(&b->mu);
                    return res;
                }
            }
        }
        pthread_cond_wait(&b->cv, &b->mu);
    }
#endif
}

ICHOR_RT_API int64_t ichor_task_rt_try_join(uint64_t handle_h, uint64_t out_ptr) {
    if (!handle_h) return -1;
    ichor_task_t* t = (ichor_task_t*)(uintptr_t)handle_h;
    if (atomic_load_explicit(&t->wait_state, memory_order_acquire) != ICHOR_TASK_DONE) {
        return 1; /* pending */
    }
    if (out_ptr) *((int64_t*)(uintptr_t)out_ptr) = t->result;
    return 0; /* ready */
}

ICHOR_RT_API void ichor_task_rt_cancel(uint64_t handle_h) {
    if (!handle_h) return;
    ichor_task_t* t = (ichor_task_t*)(uintptr_t)handle_h;
    atomic_store_explicit(&t->cancelled, 1, memory_order_release);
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

/* ======================== Structured Scope & Detached Pthread Spawning ======================== */

typedef struct {
    pthread_mutex_t mu;
    pthread_t* threads;
    size_t len;
    size_t cap;
} ichor_sync_scope_t;

ICHOR_RT_API uint64_t ichor_sync_scope_enter(void) {
    ichor_sync_scope_t* sc = (ichor_sync_scope_t*)calloc(1, sizeof(ichor_sync_scope_t));
    if (!sc) return 0;
    pthread_mutex_init(&sc->mu, NULL);
    return (uint64_t)(uintptr_t)sc;
}

ICHOR_RT_API void ichor_sync_scope_spawn(uint64_t scope_h, void* (*fn)(void*), void* arg) {
    if (!scope_h) {
        fn(arg);
        return;
    }
    ichor_sync_scope_t* sc = (ichor_sync_scope_t*)(uintptr_t)scope_h;
    pthread_mutex_lock(&sc->mu);
    if (sc->len >= sc->cap) {
        size_t new_cap = sc->cap ? sc->cap * 2 : 8;
        pthread_t* next = (pthread_t*)realloc(sc->threads, new_cap * sizeof(pthread_t));
        if (!next) {
            pthread_mutex_unlock(&sc->mu);
            fn(arg);
            return;
        }
        sc->threads = next;
        sc->cap = new_cap;
    }
    pthread_t tid;
    if (pthread_create(&tid, NULL, fn, arg) == 0) {
        sc->threads[sc->len++] = tid;
        pthread_mutex_unlock(&sc->mu);
    } else {
        pthread_mutex_unlock(&sc->mu);
        fn(arg);
    }
}

ICHOR_RT_API void ichor_sync_scope_join(uint64_t scope_h) {
    if (!scope_h) return;
    ichor_sync_scope_t* sc = (ichor_sync_scope_t*)(uintptr_t)scope_h;
    size_t idx = 0;
    for (;;) {
        pthread_mutex_lock(&sc->mu);
        if (idx >= sc->len) {
            pthread_mutex_unlock(&sc->mu);
            break;
        }
        pthread_t tid = sc->threads[idx++];
        pthread_mutex_unlock(&sc->mu);
        pthread_join(tid, NULL);
    }
    pthread_mutex_destroy(&sc->mu);
    free(sc->threads);
    free(sc);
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
"#;
