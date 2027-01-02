#ifndef ICHOR_RT_API
#define ICHOR_RT_API static inline
#endif

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdalign.h>
#include <stdint.h>
#include <time.h>
#include <unistd.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <netdb.h>
#include <sys/stat.h>
#if defined(__linux__)
#include <linux/futex.h>
#include <linux/io_uring.h>
#include <linux/time_types.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#ifndef __NR_io_uring_setup
#define __NR_io_uring_setup 425
#endif
#ifndef __NR_io_uring_enter
#define __NR_io_uring_enter 426
#endif
#ifndef IORING_SETUP_COOP_TASKRUN
#define IORING_SETUP_COOP_TASKRUN (1U << 8)
#endif
#ifndef IORING_SETUP_TASKRUN_FLAG
#define IORING_SETUP_TASKRUN_FLAG (1U << 9)
#endif
#ifndef IORING_SETUP_SINGLE_ISSUER
#define IORING_SETUP_SINGLE_ISSUER (1U << 12)
#endif
#ifndef IORING_SETUP_DEFER_TASKRUN
#define IORING_SETUP_DEFER_TASKRUN (1U << 13)
#endif
#ifndef IORING_SQ_CQ_OVERFLOW
#define IORING_SQ_CQ_OVERFLOW (1U << 1)
#endif
#ifndef IORING_SQ_TASKRUN
#define IORING_SQ_TASKRUN (1U << 2)
#endif
#ifndef IORING_OP_OPENAT
#define IORING_OP_OPENAT 18
#endif
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
#include <sys/event.h>
#endif
#ifndef MSG_NOSIGNAL
#define MSG_NOSIGNAL 0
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

static inline int64_t ichor_i64_saturating_add(int64_t a, int64_t b) {
    if (b > 0 && a > INT64_MAX - b) return INT64_MAX;
    if (b < 0 && a < INT64_MIN - b) return INT64_MIN;
    return a + b;
}

#if defined(__linux__)
static inline void ichor_futex_wait(_Atomic uint32_t* addr, uint32_t expected) {
    (void)syscall(SYS_futex, (uint32_t*)addr, FUTEX_WAIT_PRIVATE, expected, NULL, NULL, 0);
}

static inline int ichor_futex_wait_abs_ns(_Atomic uint32_t* addr, uint32_t expected, int64_t abs_mono_ns) {
    struct timespec ts;
    ts.tv_sec = (time_t)(abs_mono_ns / 1000000000LL);
    ts.tv_nsec = (long)(abs_mono_ns % 1000000000LL);
    long rc = syscall(SYS_futex, (uint32_t*)addr, FUTEX_WAIT_BITSET_PRIVATE, expected, &ts, NULL, FUTEX_BITSET_MATCH_ANY);
    if (rc < 0) return -errno;
    return 0;
}

static inline void ichor_futex_wake_one(_Atomic uint32_t* addr) {
    (void)syscall(SYS_futex, (uint32_t*)addr, FUTEX_WAKE_PRIVATE, 1, NULL, NULL, 0);
}

static inline void ichor_futex_wake_all(_Atomic uint32_t* addr) {
    (void)syscall(SYS_futex, (uint32_t*)addr, FUTEX_WAKE_PRIVATE, INT32_MAX, NULL, NULL, 0);
}
#endif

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
    _Atomic int64_t* p = (_Atomic int64_t*)(uintptr_t)h;
    memory_order mo = ichor_to_mem_order(ord);
    if (mo == memory_order_release || mo == memory_order_acq_rel) mo = memory_order_acquire;
    return atomic_load_explicit(p, mo);
}

ICHOR_RT_API void ichor_sync_atomic_store(uint64_t h, int64_t v, int64_t ord) {
    if (!h) return;
    _Atomic int64_t* p = (_Atomic int64_t*)(uintptr_t)h;
    memory_order mo = ichor_to_mem_order(ord);
    if (mo == memory_order_acquire || mo == memory_order_acq_rel) mo = memory_order_release;
    atomic_store_explicit(p, v, mo);
}

ICHOR_RT_API int64_t ichor_sync_atomic_fetch_add(uint64_t h, int64_t d, int64_t ord) {
    if (!h) return 0;
    _Atomic int64_t* p = (_Atomic int64_t*)(uintptr_t)h;
    return atomic_fetch_add_explicit(p, d, ichor_to_mem_order(ord));
}

ICHOR_RT_API int64_t ichor_sync_atomic_fetch_sub(uint64_t h, int64_t d, int64_t ord) {
    if (!h) return 0;
    _Atomic int64_t* p = (_Atomic int64_t*)(uintptr_t)h;
    return atomic_fetch_sub_explicit(p, d, ichor_to_mem_order(ord));
}

ICHOR_RT_API int64_t ichor_sync_atomic_swap(uint64_t h, int64_t v, int64_t ord) {
    if (!h) return 0;
    _Atomic int64_t* p = (_Atomic int64_t*)(uintptr_t)h;
    return atomic_exchange_explicit(p, v, ichor_to_mem_order(ord));
}

static inline memory_order ichor_cas_fail_mem_order(memory_order smo, int64_t fail) {
    memory_order fmo = ichor_to_mem_order(fail);
    if (fmo == memory_order_release || fmo == memory_order_acq_rel) {
        fmo = memory_order_acquire;
    }
    if (smo == memory_order_relaxed || smo == memory_order_release) {
        return memory_order_relaxed;
    }
    if (smo == memory_order_acquire || smo == memory_order_acq_rel) {
        return (fmo == memory_order_relaxed) ? memory_order_relaxed : memory_order_acquire;
    }
    return fmo;
}

ICHOR_RT_API bool ichor_sync_atomic_cas(uint64_t h, int64_t expected, int64_t desired, int64_t succ, int64_t fail) {
    if (!h) return false;
    _Atomic int64_t* p = (_Atomic int64_t*)(uintptr_t)h;
    memory_order smo = ichor_to_mem_order(succ);
    memory_order fmo = ichor_cas_fail_mem_order(smo, fail);
    int64_t exp = expected;
    return atomic_compare_exchange_strong_explicit(p, &exp, desired, smo, fmo);
}

ICHOR_RT_API int64_t ichor_sync_atomic_fetch_and(uint64_t h, int64_t m, int64_t ord) {
    if (!h) return 0;
    _Atomic int64_t* p = (_Atomic int64_t*)(uintptr_t)h;
    return atomic_fetch_and_explicit(p, m, ichor_to_mem_order(ord));
}

ICHOR_RT_API int64_t ichor_sync_atomic_fetch_or(uint64_t h, int64_t m, int64_t ord) {
    if (!h) return 0;
    _Atomic int64_t* p = (_Atomic int64_t*)(uintptr_t)h;
    return atomic_fetch_or_explicit(p, m, ichor_to_mem_order(ord));
}

ICHOR_RT_API int64_t ichor_sync_atomic_fetch_xor(uint64_t h, int64_t m, int64_t ord) {
    if (!h) return 0;
    _Atomic int64_t* p = (_Atomic int64_t*)(uintptr_t)h;
    return atomic_fetch_xor_explicit(p, m, ichor_to_mem_order(ord));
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
    s->permits = ichor_i64_saturating_add(s->permits, count);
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

#if defined(__SANITIZE_THREAD__)
#define ICHOR_CHAN_SPIN_ITERS 16
#elif defined(__has_feature)
#if __has_feature(thread_sanitizer)
#define ICHOR_CHAN_SPIN_ITERS 16
#else
#define ICHOR_CHAN_SPIN_ITERS 256
#endif
#else
#define ICHOR_CHAN_SPIN_ITERS 256
#endif

typedef struct {
    _Atomic uint64_t seq;
    int64_t data;
} ichor_chan_cell_t;

typedef struct {
    /* Lock-free bounded Vyukov ring state (cache-line separated) */
    _Alignas(64) _Atomic uint64_t enq_pos;
    _Alignas(64) _Atomic uint64_t deq_pos;
    _Alignas(64) _Atomic uint32_t recv_waiters;
    _Atomic uint32_t recv_futex;
    _Atomic uint32_t send_waiters;
    _Atomic uint32_t send_futex;
    _Atomic uint32_t closed_atomic;
    _Atomic bool boxed_atomic;
    _Alignas(64) ichor_chan_cell_t* ring;
    uint64_t ring_cap;
    uint64_t ring_mask;
    int64_t cap;
    bool bounded;
    /* Guarded path for unbounded channels and non-Linux condvar fallback */
    _Alignas(64) pthread_mutex_t mu;
    pthread_cond_t not_empty;
    pthread_cond_t not_full;
    int64_t* buf;
    int64_t head;
    int64_t tail;
    int64_t len;
    bool closed;
    bool boxed;
} ichor_chan_t;

static inline void ichor_chan_wake_recv(ichor_chan_t* ch, bool wake_all) {
#if defined(__linux__)
    atomic_fetch_add_explicit(&ch->recv_futex, 1u, memory_order_acq_rel);
    if (wake_all) {
        ichor_futex_wake_all(&ch->recv_futex);
    } else {
        ichor_futex_wake_one(&ch->recv_futex);
    }
#else
    pthread_mutex_lock(&ch->mu);
    atomic_fetch_add_explicit(&ch->recv_futex, 1u, memory_order_acq_rel);
    if (wake_all) {
        pthread_cond_broadcast(&ch->not_empty);
    } else {
        pthread_cond_signal(&ch->not_empty);
    }
    pthread_mutex_unlock(&ch->mu);
#endif
}

static inline void ichor_chan_wake_send(ichor_chan_t* ch, bool wake_all) {
#if defined(__linux__)
    atomic_fetch_add_explicit(&ch->send_futex, 1u, memory_order_acq_rel);
    if (wake_all) {
        ichor_futex_wake_all(&ch->send_futex);
    } else {
        ichor_futex_wake_one(&ch->send_futex);
    }
#else
    pthread_mutex_lock(&ch->mu);
    atomic_fetch_add_explicit(&ch->send_futex, 1u, memory_order_acq_rel);
    if (wake_all) {
        pthread_cond_broadcast(&ch->not_full);
    } else {
        pthread_cond_signal(&ch->not_full);
    }
    pthread_mutex_unlock(&ch->mu);
#endif
}

static inline int64_t ichor_chan_try_push_bounded(ichor_chan_t* ch, int64_t val) {
    if (atomic_load_explicit(&ch->closed_atomic, memory_order_acquire) != 0u) {
        return -1;
    }
    ichor_chan_cell_t* cell;
    uint64_t pos = atomic_load_explicit(&ch->enq_pos, memory_order_relaxed);
    for (;;) {
        if (atomic_load_explicit(&ch->closed_atomic, memory_order_acquire) != 0u) {
            return -1;
        }
        if ((uint64_t)ch->cap < ch->ring_cap) {
            uint64_t deq = atomic_load_explicit(&ch->deq_pos, memory_order_acquire);
            if ((int64_t)(pos - deq) >= ch->cap) {
                return 1; /* full */
            }
        }
        cell = &ch->ring[pos & ch->ring_mask];
        uint64_t seq = atomic_load_explicit(&cell->seq, memory_order_acquire);
        intptr_t diff = (intptr_t)seq - (intptr_t)pos;
        if (diff == 0) {
            if (atomic_compare_exchange_weak_explicit(
                    &ch->enq_pos, &pos, pos + 1,
                    memory_order_relaxed, memory_order_relaxed)) {
                break;
            }
        } else if (diff < 0) {
            uint64_t deq = atomic_load_explicit(&ch->deq_pos, memory_order_acquire);
            if ((int64_t)(pos - deq) < (int64_t)ch->ring_cap) {
                ichor_sync_cpu_relax();
                pos = atomic_load_explicit(&ch->enq_pos, memory_order_relaxed);
                continue;
            }
            return 1; /* full */
        } else {
            pos = atomic_load_explicit(&ch->enq_pos, memory_order_relaxed);
        }
    }
    cell->data = val;
    atomic_store_explicit(&cell->seq, pos + 1, memory_order_release);
    atomic_thread_fence(memory_order_seq_cst);
    if (atomic_load_explicit(&ch->recv_waiters, memory_order_relaxed) > 0u) {
        ichor_chan_wake_recv(ch, false);
    }
    return 0;
}

static inline int64_t ichor_chan_try_pop_bounded(ichor_chan_t* ch, int64_t* out_val) {
    ichor_chan_cell_t* cell;
    uint64_t pos = atomic_load_explicit(&ch->deq_pos, memory_order_relaxed);
    for (;;) {
        cell = &ch->ring[pos & ch->ring_mask];
        uint64_t seq = atomic_load_explicit(&cell->seq, memory_order_acquire);
        intptr_t diff = (intptr_t)seq - (intptr_t)(pos + 1);
        if (diff == 0) {
            if (atomic_compare_exchange_weak_explicit(
                    &ch->deq_pos, &pos, pos + 1,
                    memory_order_relaxed, memory_order_relaxed)) {
                break;
            }
        } else if (diff < 0) {
            uint64_t enq = atomic_load_explicit(&ch->enq_pos, memory_order_acquire);
            if ((int64_t)(enq - pos) > 0) {
                ichor_sync_cpu_relax();
                pos = atomic_load_explicit(&ch->deq_pos, memory_order_relaxed);
                continue;
            }
            return (atomic_load_explicit(&ch->closed_atomic, memory_order_acquire) != 0u) ? -1 : 1;
        } else {
            pos = atomic_load_explicit(&ch->deq_pos, memory_order_relaxed);
        }
    }
    int64_t val = cell->data;
    atomic_store_explicit(&cell->seq, pos + ch->ring_cap, memory_order_release);
    if (out_val) *out_val = val;
    atomic_thread_fence(memory_order_seq_cst);
    if (atomic_load_explicit(&ch->send_waiters, memory_order_relaxed) > 0u) {
        ichor_chan_wake_send(ch, false);
    }
    return 0;
}

ICHOR_RT_API uint64_t ichor_sync_chan_bounded_create(int64_t cap) {
    if (cap <= 0) cap = 1;
    uint64_t ring_cap = 2;
    while (ring_cap < (uint64_t)cap) {
        if (ring_cap > (uint64_t)(SIZE_MAX / sizeof(ichor_chan_cell_t)) / 2) return 0;
        ring_cap <<= 1;
    }
    if (ring_cap > (uint64_t)(SIZE_MAX / sizeof(ichor_chan_cell_t))) return 0;
    ichor_chan_t* ch = NULL;
    if (posix_memalign((void**)&ch, 64, sizeof(ichor_chan_t)) != 0 || !ch) return 0;
    memset(ch, 0, sizeof(ichor_chan_t));
    if (posix_memalign((void**)&ch->ring, 64, (size_t)ring_cap * sizeof(ichor_chan_cell_t)) != 0 || !ch->ring) {
        free(ch);
        return 0;
    }
    for (uint64_t i = 0; i < ring_cap; ++i) {
        atomic_init(&ch->ring[i].seq, i);
        ch->ring[i].data = 0;
    }
    atomic_init(&ch->enq_pos, 0);
    atomic_init(&ch->deq_pos, 0);
    atomic_init(&ch->recv_waiters, 0u);
    atomic_init(&ch->recv_futex, 0u);
    atomic_init(&ch->send_waiters, 0u);
    atomic_init(&ch->send_futex, 0u);
    atomic_init(&ch->closed_atomic, 0u);
    atomic_init(&ch->boxed_atomic, false);
    ch->ring_cap = ring_cap;
    ch->ring_mask = ring_cap - 1;
    ch->cap = cap;
    ch->bounded = true;
    pthread_mutex_init(&ch->mu, NULL);
    pthread_cond_init(&ch->not_empty, NULL);
    pthread_cond_init(&ch->not_full, NULL);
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
    if (ch->bounded) {
        if (atomic_load_explicit(&ch->boxed_atomic, memory_order_acquire) && ch->ring) {
            int64_t v = 0;
            while (ichor_chan_try_pop_bounded(ch, &v) == 0) {
                void* ptr = (void*)(uintptr_t)v;
                if (ptr) free(ptr);
            }
        }
        free(ch->ring);
    } else if (ch->boxed && ch->buf && ch->cap > 0) {
        for (int64_t i = 0; i < ch->len; ++i) {
            void* ptr = (void*)(uintptr_t)ch->buf[(ch->head + i) % ch->cap];
            if (ptr) free(ptr);
        }
    }
    pthread_cond_destroy(&ch->not_empty);
    pthread_cond_destroy(&ch->not_full);
    pthread_mutex_destroy(&ch->mu);
    free(ch->buf);
    free(ch);
}

static inline bool ichor_chan_grow_locked(ichor_chan_t* ch) {
    if (ch->cap <= 0 || ch->cap > INT64_MAX / 2) return false;
    int64_t new_cap = ch->cap * 2;
    if ((uint64_t)new_cap > (uint64_t)(SIZE_MAX / sizeof(int64_t))) return false;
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

static inline int64_t ichor_sync_chan_send_impl(uint64_t h, int64_t val, bool boxed) {
    if (!h) return -1;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    if (ch->bounded) {
        if (boxed) {
            atomic_store_explicit(&ch->boxed_atomic, true, memory_order_release);
        }
        int64_t rc = ichor_chan_try_push_bounded(ch, val);
        if (rc <= 0) return rc;
        for (;;) {
            for (int spin = 0; spin < ICHOR_CHAN_SPIN_ITERS; ++spin) {
                ichor_sync_cpu_relax();
                rc = ichor_chan_try_push_bounded(ch, val);
                if (rc <= 0) return rc;
            }
            uint32_t fut_val = atomic_load_explicit(&ch->send_futex, memory_order_acquire);
            atomic_fetch_add_explicit(&ch->send_waiters, 1u, memory_order_seq_cst);
            rc = ichor_chan_try_push_bounded(ch, val);
            if (rc <= 0) {
                atomic_fetch_sub_explicit(&ch->send_waiters, 1u, memory_order_relaxed);
                return rc;
            }
#if defined(__linux__)
            ichor_futex_wait(&ch->send_futex, fut_val);
#else
            pthread_mutex_lock(&ch->mu);
            if (atomic_load_explicit(&ch->send_futex, memory_order_acquire) == fut_val &&
                atomic_load_explicit(&ch->closed_atomic, memory_order_acquire) == 0u) {
                pthread_cond_wait(&ch->not_full, &ch->mu);
            }
            pthread_mutex_unlock(&ch->mu);
#endif
            atomic_fetch_sub_explicit(&ch->send_waiters, 1u, memory_order_relaxed);
            rc = ichor_chan_try_push_bounded(ch, val);
            if (rc <= 0) return rc;
        }
    }
    pthread_mutex_lock(&ch->mu);
    if (boxed) ch->boxed = true;
    if (ch->closed) {
        pthread_mutex_unlock(&ch->mu);
        return -1;
    }
    if (ch->len >= ch->cap) {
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

ICHOR_RT_API int64_t ichor_sync_chan_send(uint64_t h, int64_t val) {
    return ichor_sync_chan_send_impl(h, val, false);
}

ICHOR_RT_API int64_t ichor_sync_chan_send_boxed(uint64_t h, int64_t val) {
    return ichor_sync_chan_send_impl(h, val, true);
}

ICHOR_RT_API int64_t ichor_sync_chan_try_send(uint64_t h, int64_t val) {
    if (!h) return -1;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    if (ch->bounded) {
        return ichor_chan_try_push_bounded(ch, val);
    }
    pthread_mutex_lock(&ch->mu);
    if (ch->closed) {
        pthread_mutex_unlock(&ch->mu);
        return -1;
    }
    if (ch->len >= ch->cap) {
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
    if (ch->bounded) {
        int64_t val = 0;
        int64_t rc = ichor_chan_try_pop_bounded(ch, &val);
        if (rc == 0) {
            if (out_ptr) *((int64_t*)(uintptr_t)out_ptr) = val;
            return 0;
        }
        if (rc < 0) return -1;
        for (;;) {
            for (int spin = 0; spin < ICHOR_CHAN_SPIN_ITERS; ++spin) {
                ichor_sync_cpu_relax();
                rc = ichor_chan_try_pop_bounded(ch, &val);
                if (rc == 0) {
                    if (out_ptr) *((int64_t*)(uintptr_t)out_ptr) = val;
                    return 0;
                }
                if (rc < 0) return -1;
            }
            uint32_t fut_val = atomic_load_explicit(&ch->recv_futex, memory_order_acquire);
            atomic_fetch_add_explicit(&ch->recv_waiters, 1u, memory_order_seq_cst);
            rc = ichor_chan_try_pop_bounded(ch, &val);
            if (rc <= 0) {
                atomic_fetch_sub_explicit(&ch->recv_waiters, 1u, memory_order_relaxed);
                if (rc == 0 && out_ptr) *((int64_t*)(uintptr_t)out_ptr) = val;
                return rc;
            }
#if defined(__linux__)
            ichor_futex_wait(&ch->recv_futex, fut_val);
#else
            pthread_mutex_lock(&ch->mu);
            if (atomic_load_explicit(&ch->recv_futex, memory_order_acquire) == fut_val &&
                atomic_load_explicit(&ch->closed_atomic, memory_order_acquire) == 0u) {
                pthread_cond_wait(&ch->not_empty, &ch->mu);
            }
            pthread_mutex_unlock(&ch->mu);
#endif
            atomic_fetch_sub_explicit(&ch->recv_waiters, 1u, memory_order_relaxed);
            rc = ichor_chan_try_pop_bounded(ch, &val);
            if (rc <= 0) {
                if (rc == 0 && out_ptr) *((int64_t*)(uintptr_t)out_ptr) = val;
                return rc;
            }
        }
    }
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
    pthread_mutex_unlock(&ch->mu);
    return 0;
}

ICHOR_RT_API int64_t ichor_sync_chan_try_recv(uint64_t h, uint64_t out_ptr) {
    if (!h) return -1;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    if (ch->bounded) {
        int64_t val = 0;
        int64_t rc = ichor_chan_try_pop_bounded(ch, &val);
        if (rc == 0 && out_ptr) *((int64_t*)(uintptr_t)out_ptr) = val;
        return rc;
    }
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
    pthread_mutex_unlock(&ch->mu);
    return 0;
}

ICHOR_RT_API void ichor_sync_chan_close(uint64_t h) {
    if (!h) return;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    if (ch->bounded) {
        atomic_store_explicit(&ch->closed_atomic, 1u, memory_order_release);
        atomic_thread_fence(memory_order_seq_cst);
        if (atomic_load_explicit(&ch->recv_waiters, memory_order_relaxed) > 0u) {
            ichor_chan_wake_recv(ch, true);
        }
        if (atomic_load_explicit(&ch->send_waiters, memory_order_relaxed) > 0u) {
            ichor_chan_wake_send(ch, true);
        }
        return;
    }
    pthread_mutex_lock(&ch->mu);
    ch->closed = true;
    pthread_cond_broadcast(&ch->not_empty);
    pthread_cond_broadcast(&ch->not_full);
    pthread_mutex_unlock(&ch->mu);
}

ICHOR_RT_API bool ichor_sync_chan_is_closed(uint64_t h) {
    if (!h) return true;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    if (ch->bounded) {
        return atomic_load_explicit(&ch->closed_atomic, memory_order_acquire) != 0u;
    }
    pthread_mutex_lock(&ch->mu);
    bool c = ch->closed;
    pthread_mutex_unlock(&ch->mu);
    return c;
}

ICHOR_RT_API int64_t ichor_sync_chan_len(uint64_t h) {
    if (!h) return 0;
    ichor_chan_t* ch = (ichor_chan_t*)(uintptr_t)h;
    if (ch->bounded) {
        uint64_t enq = atomic_load_explicit(&ch->enq_pos, memory_order_acquire);
        uint64_t deq = atomic_load_explicit(&ch->deq_pos, memory_order_acquire);
        int64_t diff = (int64_t)(enq - deq);
        if (diff < 0) return 0;
        if (diff > ch->cap) return ch->cap;
        return diff;
    }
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
#define ICHOR_GLOBAL_RING_CAP 4096
#define ICHOR_GLOBAL_RING_MASK (ICHOR_GLOBAL_RING_CAP - 1)
#define ICHOR_COOP_BUDGET_INIT 128

#define ICHOR_POLL_PENDING 0
#define ICHOR_POLL_READY 1
#define ICHOR_POLL_CANCELLED 2

#define ICHOR_TASK_POLL_IDLE 0
#define ICHOR_TASK_POLL_SCHEDULED 1
#define ICHOR_TASK_POLL_RUNNING 2
#define ICHOR_TASK_POLL_RUNNING_NOTIFIED 3
#define ICHOR_TASK_POLL_COMPLETE 4

#define ICHOR_TASK_RUNNING    0u
#define ICHOR_TASK_HAS_WAITER 1u
#define ICHOR_TASK_DONE       2u

#define ICHOR_WORKER_ACTIVE   0u
#define ICHOR_WORKER_PARKED   1u
#define ICHOR_WORKER_NOTIFIED 2u

#define ICHOR_TASK_SLAB_SIZE      256
#define ICHOR_TASK_POOL_MAX_SLABS 64
#define ICHOR_LOCAL_FREE_MAX      128
#define ICHOR_LOCAL_FREE_BATCH    128

#if !defined(__linux__)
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
typedef int64_t (*ichor_poll_fn_t)(uint64_t, uint64_t);
typedef void* (*ichor_void_fn_t)(void*);

typedef enum {
    ICHOR_TASK_KIND_SYNC = 0,
    ICHOR_TASK_KIND_POLL = 1,
    ICHOR_TASK_KIND_VOID_PTR = 2
} ichor_task_kind_t;

struct ichor_rt_s;
struct ichor_worker_s;
struct ichor_scope_group_s;
struct ichor_race_s;
struct ichor_io_op_s;

typedef struct ichor_task_waiter_node_s {
    struct ichor_worker_s* worker;
    struct ichor_task_waiter_node_s* next;
} ichor_task_waiter_node_t;

typedef struct ichor_task_s {
    _Alignas(64) ichor_task_kind_t kind;
    ichor_task_fn_t fn;
    ichor_poll_fn_t poll_fn;
    ichor_void_fn_t void_fn;
    uint64_t arg;
    void* void_arg;
    struct ichor_rt_s* rt;
    struct ichor_scope_group_s* group;
    struct ichor_race_s* race;
    int64_t race_slot;
    ichor_cancel_tok_t* cancel_tok;
    int64_t result;
    struct ichor_task_s* next; /* for global overflow / blocking queue / slab freelist */
    struct ichor_task_s* scope_next; /* lock-free intrusive scope task list */
    _Atomic int64_t poll_state;
    _Atomic int64_t refcount; /* 1 for handle + 1 for runtime execution (or 1 for detached) */
    _Atomic int64_t cancelled;
    _Atomic uint32_t wait_state; /* RUNNING / HAS_WAITER / DONE */
    _Atomic uint64_t waiter_workers_mask; /* lock-free bitmask for worker_id 0..63 */
    _Atomic(ichor_task_waiter_node_t*) waiter_overflow; /* fallback list for worker_id >= 64 */
    uint8_t read_result_i64;
    uint8_t free_arg_on_done;
    uint8_t from_slab;
    uint8_t _pad;
} ichor_task_t;

_Static_assert(_Alignof(ichor_task_t) >= 64 && (sizeof(ichor_task_t) % 64) == 0,
               "ichor_task_t must be 64-byte cache-line aligned");

typedef struct ichor_race_s {
    _Atomic uint32_t state; /* 0 = pending, 1 = has_waiter, 2 = done */
    _Atomic int64_t winner_idx; /* -1 until won */
    int64_t win_val;
    ichor_cancel_tok_t* tok;
    ichor_task_t* tasks[2];
    _Atomic(struct ichor_worker_s*) waiter_worker;
    pthread_mutex_t mu;
    pthread_cond_t cv;
} ichor_race_t;

typedef struct ichor_scope_group_s {
    struct ichor_rt_s* rt;
    ichor_cancel_tok_t* cancel;
    bool cancel_on_error;
    pthread_mutex_t mu;
    pthread_cond_t done_cv;
    _Alignas(64) _Atomic(ichor_task_t*) task_head;
    _Atomic int64_t task_count;
    _Alignas(64) _Atomic int64_t remaining;
    _Atomic uint32_t done;
    _Atomic int64_t failed;
    _Atomic(struct ichor_worker_s*) waiter_worker;
    int64_t first_err;
    _Alignas(64) _Atomic int64_t completed;
    _Atomic int64_t cancelled;
    _Atomic int64_t sum;
} ichor_scope_group_t;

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

#define ICHOR_REACTOR_NONE   0
#define ICHOR_REACTOR_URING  1
#define ICHOR_REACTOR_EPOLL  2
#define ICHOR_REACTOR_KQUEUE 3

#define ICHOR_REACTOR_WAKE_TAG         1ULL
#define ICHOR_REACTOR_TIMER_TAG        2ULL
#define ICHOR_REACTOR_CANCEL_TAG       3ULL
#define ICHOR_REACTOR_TIMER_REMOVE_TAG 4ULL

#define ICHOR_IO_OP_TIMER       1
#define ICHOR_IO_OP_TCP_ACCEPT  2
#define ICHOR_IO_OP_TCP_CONNECT 3
#define ICHOR_IO_OP_TCP_READ    4
#define ICHOR_IO_OP_TCP_WRITE   5
#define ICHOR_IO_OP_FILE_READ   6
#define ICHOR_IO_OP_FILE_WRITE  7
#define ICHOR_IO_OP_FILE_OPEN   8
#define ICHOR_IO_OP_FILE_SIZE   9

#define ICHOR_IO_STATE_INIT      0
#define ICHOR_IO_STATE_PENDING   1
#define ICHOR_IO_STATE_READY     2
#define ICHOR_IO_STATE_CANCELLED 3

#define ICHOR_IO_OP_LOCAL_FREE_MAX   128
#define ICHOR_REACTOR_BATCH_DEFAULT  32U

typedef struct ichor_io_op_s {
    int op_kind;
    int fd;
    int open_flags;
    int open_mode;
    _Atomic int32_t state;
    _Atomic int32_t refcount;
    _Atomic int32_t owned_fd;
    _Atomic uintptr_t owned_buf;
    _Atomic int32_t result_taken;
    int64_t result;
    uint64_t buf_ptr;
    int64_t len;
    int64_t offset;
    int64_t deadline_ns;
    _Atomic uint64_t waker_h;
    _Atomic(struct ichor_worker_s*) owner_worker;
    struct ichor_io_op_s* next;
#if defined(__linux__)
    struct ichor_io_op_s* uring_prev;
    struct ichor_io_op_s* uring_next;
    struct ichor_io_op_s* cancel_next;
    bool in_uring_list;
#endif
} ichor_io_op_t;

#if defined(__linux__)
typedef struct {
    ichor_io_op_t* read_head;
    ichor_io_op_t* write_head;
    uint32_t registered_mask;
    bool nonblock_set;
    int active_idx_plus1;
} ichor_epoll_fd_slot_t;
#endif

typedef struct {
    bool initialized;
    int backend;
    int wake_fd;
    int wake_write_fd;
    _Atomic uint32_t wake_pending;
    _Atomic int64_t active_ops;
    _Atomic uint32_t remote_submit_pending;
    uint32_t batch_threshold;
    ichor_io_op_t* local_submit_head;
    ichor_io_op_t* local_submit_tail;
    uint32_t local_submit_count;
#if defined(__linux__)
    int ring_fd;
    uint32_t setup_flags;
    bool defer_taskrun;
    void* sq_ptr;
    size_t sq_map_size;
    void* cq_ptr;
    size_t cq_map_size;
    struct io_uring_sqe* sqes;
    size_t sqes_map_size;
    bool single_mmap;
    uint32_t sq_entries;
    uint32_t sq_mask;
    uint32_t cq_mask;
    _Atomic uint32_t* sq_head;
    _Atomic uint32_t* sq_tail;
    _Atomic uint32_t* sq_flags;
    uint32_t* sq_array;
    _Atomic uint32_t* cq_head;
    _Atomic uint32_t* cq_tail;
    struct io_uring_cqe* cqes;
    uint32_t unsubmitted_sqes;
    bool wake_armed;
    struct __kernel_timespec timeout_ts;
    ichor_io_op_t* uring_inflight_head;
    ichor_io_op_t* cancel_head;
    ichor_io_op_t* cancel_tail;
    _Atomic uint32_t cancel_pending;
    int epfd;
    ichor_epoll_fd_slot_t* epoll_fds;
    int epoll_fds_cap;
    int* epoll_active_fds;
    int epoll_active_count;
    int epoll_active_cap;
    _Atomic uint32_t epoll_cancel_pending;
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
    int kqfd;
#endif
    pthread_mutex_t mu;
    ichor_io_op_t* submit_head;
    ichor_io_op_t* submit_tail;
    ichor_io_op_t** timer_heap;
    size_t timer_heap_len;
    size_t timer_heap_cap;
    ichor_io_op_t* poll_head;
} ichor_reactor_t;

typedef struct ichor_worker_s {
    _Alignas(64) struct ichor_rt_s* rt;
    int64_t worker_id;
    uint64_t rng_state;
    pthread_t thread;
    ichor_task_t* local_free;
    int64_t local_free_count;
    ichor_io_op_t* local_io_op_free;
    int64_t local_io_op_free_count;
    _Alignas(64) _Atomic uint32_t park_state;
    _Alignas(64) _Atomic int64_t active_delta;
#if !defined(__linux__)
    pthread_mutex_t park_mu;
    pthread_cond_t park_cv;
#endif
    _Alignas(64) ichor_reactor_t reactor;
    ichor_ws_deque_t deque;
} ichor_worker_t;

typedef struct ichor_rt_s {
    int64_t num_workers;
    ichor_worker_t* workers;
    pthread_mutex_t init_mu;
    pthread_cond_t init_cv;
    int64_t workers_ready;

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

typedef struct {
    ichor_task_t* head;
    int64_t count;
} ichor_tls_task_cache_t;

static _Thread_local ichor_worker_t* ichor_tls_worker = NULL;
static _Thread_local ichor_task_t* ichor_tls_current_task = NULL;
static _Thread_local int64_t ichor_tls_coop_budget = ICHOR_COOP_BUDGET_INIT;
static _Thread_local ichor_tls_task_cache_t ichor_tls_nonworker_cache = { NULL, 0 };
static _Thread_local bool ichor_tls_nonworker_key_set = false;
static pthread_once_t ichor_tls_cache_key_once = PTHREAD_ONCE_INIT;
static pthread_key_t ichor_tls_cache_key;

static void ichor_tls_nonworker_cache_dtor(void* arg) {
    ichor_tls_task_cache_t* c = (ichor_tls_task_cache_t*)arg;
    if (!c || !c->head || c->count <= 0) return;
    ichor_task_t* head = c->head;
    ichor_task_t* tail = head;
    while (tail->next) {
        tail = tail->next;
    }
    c->head = NULL;
    c->count = 0;
    pthread_mutex_lock(&ichor_g_task_pool.mu);
    tail->next = ichor_g_task_pool.free_head;
    ichor_g_task_pool.free_head = head;
    pthread_mutex_unlock(&ichor_g_task_pool.mu);
}

static void ichor_tls_cache_key_init(void) {
    pthread_key_create(&ichor_tls_cache_key, ichor_tls_nonworker_cache_dtor);
}

static inline void ichor_tls_nonworker_ensure_key(void) {
    if (!ichor_tls_nonworker_key_set) {
        pthread_once(&ichor_tls_cache_key_once, ichor_tls_cache_key_init);
        pthread_setspecific(ichor_tls_cache_key, &ichor_tls_nonworker_cache);
        ichor_tls_nonworker_key_set = true;
    }
}

static inline void ichor_task_pool_flush_nonworker(int64_t count) {
    if (count <= 0 || !ichor_tls_nonworker_cache.head) return;
    ichor_task_t* head = ichor_tls_nonworker_cache.head;
    ichor_task_t* tail = head;
    int64_t n = 1;
    while (n < count && tail->next) {
        tail = tail->next;
        n += 1;
    }
    ichor_tls_nonworker_cache.head = tail->next;
    ichor_tls_nonworker_cache.count -= n;
    pthread_mutex_lock(&ichor_g_task_pool.mu);
    tail->next = ichor_g_task_pool.free_head;
    ichor_g_task_pool.free_head = head;
    pthread_mutex_unlock(&ichor_g_task_pool.mu);
}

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

static inline void ichor_reactor_poll(ichor_reactor_t* r, int64_t max_wait_ns);

ICHOR_RT_API void ichor_task_rt_yield_now(void) {
    ichor_tls_coop_budget = ICHOR_COOP_BUDGET_INIT;
    ichor_worker_t* w = ichor_tls_worker;
    if (w && w->reactor.backend != ICHOR_REACTOR_NONE) {
        ichor_reactor_poll(&w->reactor, 0);
    }
    sched_yield();
}

static inline void ichor_rt_schedule_task(ichor_rt_t* rt, ichor_task_t* task);
ICHOR_RT_API void ichor_task_rt_waker_wake(uint64_t waker_h);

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
        ichor_tls_nonworker_ensure_key();
        t->next = ichor_tls_nonworker_cache.head;
        ichor_tls_nonworker_cache.head = t;
        ichor_tls_nonworker_cache.count += 1;
        if (ichor_tls_nonworker_cache.count >= ICHOR_LOCAL_FREE_MAX) {
            ichor_task_pool_flush_nonworker(ICHOR_LOCAL_FREE_MAX / 2);
        }
    }
}

static inline void ichor_task_retain(ichor_task_t* t) {
    if (!t) return;
    atomic_fetch_add_explicit(&t->refcount, 1, memory_order_relaxed);
}

static inline void ichor_task_release(ichor_task_t* t) {
    if (!t) return;
    if (atomic_fetch_sub_explicit(&t->refcount, 1, memory_order_acq_rel) == 1) {
        ichor_task_waiter_node_t* ov = atomic_exchange_explicit(&t->waiter_overflow, NULL, memory_order_acq_rel);
        while (ov) {
            ichor_task_waiter_node_t* next = ov->next;
            free(ov);
            ov = next;
        }
        if (t->cancel_tok) {
            ichor_cancel_tok_release(t->cancel_tok);
            t->cancel_tok = NULL;
        }
        ichor_task_pool_return(t);
    }
}

static inline void ichor_worker_unpark(ichor_worker_t* w);

static inline bool ichor_task_add_overflow_waiter(ichor_task_t* t, ichor_worker_t* w) {
    ichor_task_waiter_node_t* node = (ichor_task_waiter_node_t*)malloc(sizeof(ichor_task_waiter_node_t));
    if (!node) return false;
    node->worker = w;
    ichor_task_waiter_node_t* head = atomic_load_explicit(&t->waiter_overflow, memory_order_acquire);
    for (;;) {
        node->next = head;
        if (atomic_compare_exchange_weak_explicit(
                &t->waiter_overflow, &head, node,
                memory_order_seq_cst, memory_order_acquire)) {
            return true;
        }
    }
}

static inline void ichor_task_wake_all_worker_waiters(ichor_task_t* t) {
    uint64_t wmask = atomic_exchange_explicit(&t->waiter_workers_mask, 0, memory_order_seq_cst);
    if (wmask != 0 && t->rt) {
        while (wmask != 0) {
            int idx = __builtin_ctzll(wmask);
            wmask &= (wmask - 1);
            if (idx < t->rt->num_workers) {
                ichor_worker_unpark(&t->rt->workers[idx]);
            }
        }
    }
    ichor_task_waiter_node_t* ov = atomic_exchange_explicit(&t->waiter_overflow, NULL, memory_order_seq_cst);
    while (ov) {
        ichor_task_waiter_node_t* next = ov->next;
        if (ov->worker) {
            ichor_worker_unpark(ov->worker);
        }
        free(ov);
        ov = next;
    }
}

static inline void ichor_task_complete(ichor_task_t* t, int64_t res) {
    if (t->free_arg_on_done && t->arg != 0) {
        free((void*)(uintptr_t)t->arg);
        t->arg = 0;
    }
    t->result = res;
    atomic_store_explicit(&t->poll_state, ICHOR_TASK_POLL_COMPLETE, memory_order_release);

    ichor_race_t* rc = t->race;
    if (rc) {
        int64_t exp = -1;
        if (atomic_compare_exchange_strong_explicit(
                &rc->winner_idx, &exp, t->race_slot,
                memory_order_acq_rel, memory_order_acquire)) {
            rc->win_val = res;
            if (rc->tok) {
                atomic_store_explicit(&rc->tok->cancelled, 1, memory_order_release);
            }
            ichor_task_t* other = rc->tasks[1 - t->race_slot];
            if (other) {
                atomic_store_explicit(&other->cancelled, 1, memory_order_release);
                if (other->kind == ICHOR_TASK_KIND_POLL) {
                    ichor_task_rt_waker_wake((uint64_t)(uintptr_t)other);
                }
            }
            uint32_t rprev = atomic_exchange_explicit(&rc->state, 2u, memory_order_acq_rel);
            if (rprev == 1u) {
                ichor_worker_t* rw = atomic_exchange_explicit(&rc->waiter_worker, NULL, memory_order_acq_rel);
                if (rw) {
                    ichor_worker_unpark(rw);
                }
#if defined(__linux__)
                ichor_futex_wake_all(&rc->state);
#else
                pthread_mutex_lock(&rc->mu);
                pthread_cond_broadcast(&rc->cv);
                pthread_mutex_unlock(&rc->mu);
#endif
            }
        }
    }

    uint32_t prev = atomic_exchange_explicit(&t->wait_state, ICHOR_TASK_DONE, memory_order_seq_cst);
    if (prev == ICHOR_TASK_HAS_WAITER) {
        ichor_task_wake_all_worker_waiters(t);
#if defined(__linux__)
        ichor_futex_wake_all(&t->wait_state);
#else
        ichor_task_wait_bucket_t* b = ichor_task_wait_bucket(t);
        pthread_mutex_lock(&b->mu);
        pthread_cond_broadcast(&b->cv);
        pthread_mutex_unlock(&b->mu);
#endif
    }

    ichor_scope_group_t* g = t->group;
    if (g) {
        if (g->cancel_on_error) {
            if (res < 0) {
                if (res == -125) {
                    atomic_fetch_add_explicit(&g->cancelled, 1, memory_order_relaxed);
                }
                if (atomic_exchange_explicit(&g->failed, 1, memory_order_acq_rel) == 0) {
                    pthread_mutex_lock(&g->mu);
                    g->first_err = res;
                    if (g->cancel) {
                        atomic_store_explicit(&g->cancel->cancelled, 1, memory_order_release);
                    }
                    ichor_task_t* sib = atomic_load_explicit(&g->task_head, memory_order_acquire);
                    while (sib) {
                        if (sib != t) {
                            atomic_store_explicit(&sib->cancelled, 1, memory_order_release);
                            if (sib->kind == ICHOR_TASK_KIND_POLL) {
                                ichor_task_rt_waker_wake((uint64_t)(uintptr_t)sib);
                            }
                        }
                        sib = sib->scope_next;
                    }
                    pthread_mutex_unlock(&g->mu);
                }
            } else {
                atomic_fetch_add_explicit(&g->completed, 1, memory_order_relaxed);
                atomic_fetch_add_explicit(&g->sum, res, memory_order_relaxed);
            }
        } else {
            atomic_fetch_add_explicit(&g->completed, 1, memory_order_relaxed);
        }
        int64_t rem = atomic_fetch_sub_explicit(&g->remaining, 1, memory_order_acq_rel) - 1;
        if (rem == 0) {
            pthread_mutex_lock(&g->mu);
            atomic_store_explicit(&g->done, 1u, memory_order_seq_cst);
            ichor_worker_t* gw = atomic_exchange_explicit(&g->waiter_worker, NULL, memory_order_seq_cst);
            if (gw) {
                ichor_worker_unpark(gw);
            }
            pthread_cond_broadcast(&g->done_cv);
            pthread_mutex_unlock(&g->mu);
        }
    }
}

/* ======================== Per-Worker I/O & Timer Reactor ======================== */

/* Synchronizes external io_op cancellation (rdlock) with reactor teardown (wrlock)
 * so ichor_reactor_destroy cannot tear down or free a worker while a concurrent
 * ichor_task_rt_io_op_destroy_owned accesses op->owner_worker. */
static pthread_rwlock_t ichor_g_reactor_lifecycle_lock = PTHREAD_RWLOCK_INITIALIZER;

static inline bool ichor_reactor_uring_disabled(void) {
#if defined(__SANITIZE_THREAD__)
    return true;
#elif defined(__has_feature)
#if __has_feature(thread_sanitizer)
    return true;
#endif
#endif
    const char* v = getenv("ICHOR_DISABLE_IO_URING");
    return (v != NULL && v[0] == '1' && v[1] == '\0');
}

static inline uint32_t ichor_reactor_batch_threshold_env(void) {
    const char* v = getenv("ICHOR_REACTOR_BATCH_SIZE");
    if (v && v[0] != '\0') {
        long n = strtol(v, NULL, 10);
        if (n >= 1 && n <= 128) {
            return (uint32_t)n;
        }
    }
    return ICHOR_REACTOR_BATCH_DEFAULT;
}

static inline void ichor_io_op_retain(ichor_io_op_t* op) {
    if (!op) return;
    atomic_fetch_add_explicit(&op->refcount, 1, memory_order_relaxed);
}

static inline void ichor_io_op_release(ichor_io_op_t* op) {
    if (!op) return;
    if (atomic_fetch_sub_explicit(&op->refcount, 1, memory_order_acq_rel) == 1) {
        int32_t ofd = atomic_exchange_explicit(&op->owned_fd, -1, memory_order_acq_rel);
        if (ofd >= 0) {
            close((int)ofd);
        }
        uintptr_t obuf = atomic_exchange_explicit(&op->owned_buf, (uintptr_t)0, memory_order_acq_rel);
        if (obuf != 0) {
            free((void*)obuf);
        }
        uint64_t wh = atomic_exchange_explicit(&op->waker_h, 0, memory_order_acq_rel);
        if (wh) {
            ichor_task_release((ichor_task_t*)(uintptr_t)wh);
        }
        ichor_worker_t* w = ichor_tls_worker;
        if (w && w->local_io_op_free_count < ICHOR_IO_OP_LOCAL_FREE_MAX) {
            op->next = w->local_io_op_free;
            w->local_io_op_free = op;
            w->local_io_op_free_count += 1;
        } else {
            free(op);
        }
    }
}

static inline void ichor_io_op_complete(ichor_io_op_t* op, int64_t res) {
    if (!op) return;
    op->result = res;
    int32_t exp = ICHOR_IO_STATE_PENDING;
    if (atomic_compare_exchange_strong_explicit(
            &op->state, &exp, ICHOR_IO_STATE_READY,
            memory_order_seq_cst, memory_order_acquire)) {
        uint64_t wh = atomic_load_explicit(&op->waker_h, memory_order_seq_cst);
        if (wh) {
            ichor_task_rt_waker_wake(wh);
        }
    } else if (exp == ICHOR_IO_STATE_INIT) {
        atomic_store_explicit(&op->state, ICHOR_IO_STATE_READY, memory_order_release);
    } else if (exp == ICHOR_IO_STATE_CANCELLED) {
        if ((op->op_kind == ICHOR_IO_OP_TCP_ACCEPT ||
             op->op_kind == ICHOR_IO_OP_TCP_CONNECT ||
             op->op_kind == ICHOR_IO_OP_FILE_OPEN) && res >= 0) {
            if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT && op->fd == (int)res) {
                op->fd = -1;
            }
            close((int)res);
        }
    }
}

static inline void ichor_reactor_signal_wake(ichor_reactor_t* r) {
    if (!r || r->wake_write_fd < 0) return;
    if (atomic_exchange_explicit(&r->wake_pending, 1u, memory_order_seq_cst) == 0u) {
#if defined(__linux__)
        uint64_t one = 1;
        ssize_t n;
        do {
            n = write(r->wake_write_fd, &one, sizeof(one));
        } while (n < 0 && errno == EINTR);
        (void)n;
#else
        uint8_t b = 1;
        ssize_t n;
        do {
            n = write(r->wake_write_fd, &b, sizeof(b));
        } while (n < 0 && errno == EINTR);
        (void)n;
#endif
    }
}

static inline void ichor_reactor_drain_wake(ichor_reactor_t* r) {
    if (!r || r->wake_fd < 0) return;
#if defined(__linux__)
    uint64_t val = 0;
    for (;;) {
        ssize_t n = read(r->wake_fd, &val, sizeof(val));
        if (n > 0) continue;
        if (n < 0 && errno == EINTR) continue;
        break;
    }
#else
    uint8_t buf[64];
    for (;;) {
        ssize_t n = read(r->wake_fd, buf, sizeof(buf));
        if (n > 0) continue;
        if (n < 0 && errno == EINTR) continue;
        break;
    }
#endif
    atomic_store_explicit(&r->wake_pending, 0u, memory_order_seq_cst);
}

static inline int ichor_fd_set_nonblock(int fd) {
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags < 0) return -errno;
    if ((flags & O_NONBLOCK) == 0) {
        if (fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0) return -errno;
    }
    return 0;
}

#if defined(__linux__)
static inline struct io_uring_sqe* ichor_reactor_uring_get_sqe(ichor_reactor_t* r) {
    uint32_t head = atomic_load_explicit(r->sq_head, memory_order_acquire);
    uint32_t tail = atomic_load_explicit(r->sq_tail, memory_order_relaxed);
    if (tail - head >= r->sq_entries) {
        return NULL;
    }
    uint32_t idx = tail & r->sq_mask;
    struct io_uring_sqe* sqe = &r->sqes[idx];
    memset(sqe, 0, sizeof(*sqe));
    r->sq_array[idx] = idx;
    atomic_store_explicit(r->sq_tail, tail + 1, memory_order_release);
    r->unsubmitted_sqes += 1;
    return sqe;
}

static inline long ichor_reactor_uring_enter(ichor_reactor_t* r, uint32_t min_complete, uint32_t flags) {
    uint32_t to_submit = r->unsubmitted_sqes;
    long ret;
    do {
        ret = syscall(__NR_io_uring_enter, r->ring_fd, to_submit, min_complete, flags, NULL, 0);
    } while (ret < 0 && errno == EINTR);
    if (ret > 0) {
        uint32_t submitted = (uint32_t)ret;
        if (submitted >= r->unsubmitted_sqes) {
            r->unsubmitted_sqes = 0;
        } else {
            r->unsubmitted_sqes -= submitted;
        }
    }
    return ret;
}

static inline void ichor_reactor_uring_arm_wake(ichor_reactor_t* r) {
    if (r->wake_armed || r->wake_fd < 0) return;
    struct io_uring_sqe* sqe = ichor_reactor_uring_get_sqe(r);
    if (!sqe) {
        /* Ring full: flush unsubmitted SQEs and retry once */
        if (r->unsubmitted_sqes > 0) {
            uint32_t enter_flags = ((atomic_load_explicit(r->sq_flags, memory_order_acquire) & IORING_SQ_CQ_OVERFLOW) != 0U)
                ? IORING_ENTER_GETEVENTS : 0U;
            (void)ichor_reactor_uring_enter(r, 0U, enter_flags);
        }
        sqe = ichor_reactor_uring_get_sqe(r);
    }
    if (!sqe) return;
    sqe->opcode = IORING_OP_POLL_ADD;
    sqe->fd = r->wake_fd;
    sqe->poll32_events = POLLIN;
    sqe->user_data = ICHOR_REACTOR_WAKE_TAG;
    r->wake_armed = true;
}

static inline bool ichor_reactor_uring_init(ichor_reactor_t* r) {
    if (ichor_reactor_uring_disabled()) return false;
    struct io_uring_params p;
    long fd = -1;
    uint32_t candidates[4] = {
        IORING_SETUP_SINGLE_ISSUER | IORING_SETUP_COOP_TASKRUN | IORING_SETUP_TASKRUN_FLAG | IORING_SETUP_DEFER_TASKRUN,
        IORING_SETUP_SINGLE_ISSUER | IORING_SETUP_COOP_TASKRUN | IORING_SETUP_TASKRUN_FLAG,
        IORING_SETUP_COOP_TASKRUN | IORING_SETUP_TASKRUN_FLAG,
        0U
    };
    for (int ci = 0; ci < 4; ++ci) {
        memset(&p, 0, sizeof(p));
        p.flags = candidates[ci];
        fd = syscall(__NR_io_uring_setup, 256U, &p);
        if (fd >= 0) break;
        if (errno != EINVAL) break;
    }
    if (fd < 0) return false;

    size_t sq_sz = (size_t)p.sq_off.array + (size_t)p.sq_entries * sizeof(uint32_t);
    size_t cq_sz = (size_t)p.cq_off.cqes + (size_t)p.cq_entries * sizeof(struct io_uring_cqe);
    bool single_mmap = (p.features & IORING_FEAT_SINGLE_MMAP) != 0;
    if (single_mmap && cq_sz > sq_sz) sq_sz = cq_sz;

    void* sq_ptr = mmap(NULL, sq_sz, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_POPULATE, (int)fd, IORING_OFF_SQ_RING);
    if (sq_ptr == MAP_FAILED) {
        close((int)fd);
        return false;
    }
    void* cq_ptr = sq_ptr;
    if (!single_mmap) {
        cq_ptr = mmap(NULL, cq_sz, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_POPULATE, (int)fd, IORING_OFF_CQ_RING);
        if (cq_ptr == MAP_FAILED) {
            munmap(sq_ptr, sq_sz);
            close((int)fd);
            return false;
        }
    }
    size_t sqes_sz = (size_t)p.sq_entries * sizeof(struct io_uring_sqe);
    struct io_uring_sqe* sqes = (struct io_uring_sqe*)mmap(NULL, sqes_sz, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_POPULATE, (int)fd, IORING_OFF_SQES);
    if (sqes == MAP_FAILED) {
        if (!single_mmap) munmap(cq_ptr, cq_sz);
        munmap(sq_ptr, sq_sz);
        close((int)fd);
        return false;
    }

    r->ring_fd = (int)fd;
    r->setup_flags = p.flags;
    r->defer_taskrun = (p.flags & IORING_SETUP_DEFER_TASKRUN) != 0;
    r->sq_ptr = sq_ptr;
    r->sq_map_size = sq_sz;
    r->cq_ptr = cq_ptr;
    r->cq_map_size = cq_sz;
    r->sqes = sqes;
    r->sqes_map_size = sqes_sz;
    r->single_mmap = single_mmap;
    r->sq_entries = p.sq_entries;
    r->sq_mask = *(uint32_t*)((char*)sq_ptr + p.sq_off.ring_mask);
    r->cq_mask = *(uint32_t*)((char*)cq_ptr + p.cq_off.ring_mask);
    r->sq_head = (_Atomic uint32_t*)((char*)sq_ptr + p.sq_off.head);
    r->sq_tail = (_Atomic uint32_t*)((char*)sq_ptr + p.sq_off.tail);
    r->sq_flags = (_Atomic uint32_t*)((char*)sq_ptr + p.sq_off.flags);
    r->sq_array = (uint32_t*)((char*)sq_ptr + p.sq_off.array);
    r->cq_head = (_Atomic uint32_t*)((char*)cq_ptr + p.cq_off.head);
    r->cq_tail = (_Atomic uint32_t*)((char*)cq_ptr + p.cq_off.tail);
    r->cqes = (struct io_uring_cqe*)((char*)cq_ptr + p.cq_off.cqes);
    r->unsubmitted_sqes = 0;
    r->wake_armed = false;
    r->backend = ICHOR_REACTOR_URING;
    return true;
}

static inline ichor_epoll_fd_slot_t* ichor_reactor_epoll_ensure_fd(ichor_reactor_t* r, int fd) {
    if (fd < 0) return NULL;
    if (fd >= r->epoll_fds_cap) {
        int new_cap = (r->epoll_fds_cap > 0) ? r->epoll_fds_cap : 64;
        while (new_cap <= fd) {
            if (new_cap > INT32_MAX / 2) return NULL;
            new_cap *= 2;
        }
        ichor_epoll_fd_slot_t* next = (ichor_epoll_fd_slot_t*)realloc(
            r->epoll_fds, (size_t)new_cap * sizeof(ichor_epoll_fd_slot_t));
        if (!next) return NULL;
        memset(next + r->epoll_fds_cap, 0,
               (size_t)(new_cap - r->epoll_fds_cap) * sizeof(ichor_epoll_fd_slot_t));
        r->epoll_fds = next;
        r->epoll_fds_cap = new_cap;
    }
    return &r->epoll_fds[fd];
}

static inline void ichor_reactor_epoll_track_active(ichor_reactor_t* r, int fd, ichor_epoll_fd_slot_t* slot) {
    if (slot->active_idx_plus1 != 0) return;
    if (r->epoll_active_count >= r->epoll_active_cap) {
        int new_cap = (r->epoll_active_cap > 0) ? (r->epoll_active_cap * 2) : 64;
        int* next = (int*)realloc(r->epoll_active_fds, (size_t)new_cap * sizeof(int));
        if (!next) return;
        r->epoll_active_fds = next;
        r->epoll_active_cap = new_cap;
    }
    r->epoll_active_fds[r->epoll_active_count] = fd;
    r->epoll_active_count += 1;
    slot->active_idx_plus1 = r->epoll_active_count;
}

static inline void ichor_reactor_epoll_untrack_active(ichor_reactor_t* r, ichor_epoll_fd_slot_t* slot) {
    if (slot->active_idx_plus1 == 0) return;
    int idx = slot->active_idx_plus1 - 1;
    int last_idx = r->epoll_active_count - 1;
    if (idx != last_idx) {
        int moved_fd = r->epoll_active_fds[last_idx];
        r->epoll_active_fds[idx] = moved_fd;
        r->epoll_fds[moved_fd].active_idx_plus1 = idx + 1;
    }
    r->epoll_active_count -= 1;
    slot->active_idx_plus1 = 0;
}

static inline void ichor_reactor_epoll_sync_fd(ichor_reactor_t* r, int fd) {
    if (fd < 0 || fd >= r->epoll_fds_cap) return;
    ichor_epoll_fd_slot_t* slot = &r->epoll_fds[fd];
    uint32_t want = 0;
    if (slot->read_head) want |= EPOLLIN;
    if (slot->write_head) want |= EPOLLOUT;
    if (want == slot->registered_mask) {
        if (want == 0 && !slot->read_head && !slot->write_head) {
            slot->nonblock_set = false;
            ichor_reactor_epoll_untrack_active(r, slot);
        }
        return;
    }
    if (want == 0) {
        if (slot->registered_mask != 0) {
            (void)epoll_ctl(r->epfd, EPOLL_CTL_DEL, fd, NULL);
            slot->registered_mask = 0;
        }
        slot->nonblock_set = false;
        ichor_reactor_epoll_untrack_active(r, slot);
        return;
    }
    struct epoll_event ev;
    memset(&ev, 0, sizeof(ev));
    ev.events = want;
    ev.data.fd = fd;
    if (slot->registered_mask != 0) {
        if (epoll_ctl(r->epfd, EPOLL_CTL_MOD, fd, &ev) < 0) {
            if (errno == ENOENT) {
                slot->nonblock_set = false;
                if (epoll_ctl(r->epfd, EPOLL_CTL_ADD, fd, &ev) == 0) {
                    slot->registered_mask = want;
                } else {
                    slot->registered_mask = 0;
                }
            }
        } else {
            slot->registered_mask = want;
        }
    } else {
        slot->nonblock_set = false;
        if (epoll_ctl(r->epfd, EPOLL_CTL_ADD, fd, &ev) < 0) {
            if (errno == EEXIST && epoll_ctl(r->epfd, EPOLL_CTL_MOD, fd, &ev) == 0) {
                slot->registered_mask = want;
            } else {
                slot->registered_mask = 0;
            }
        } else {
            slot->registered_mask = want;
        }
    }
    ichor_reactor_epoll_track_active(r, fd, slot);
}

static inline void ichor_reactor_uring_track_add(ichor_reactor_t* r, ichor_io_op_t* op) {
    if (!r || !op || op->in_uring_list) return;
    op->uring_prev = NULL;
    op->uring_next = r->uring_inflight_head;
    if (r->uring_inflight_head) {
        r->uring_inflight_head->uring_prev = op;
    }
    r->uring_inflight_head = op;
    op->in_uring_list = true;
}

static inline void ichor_reactor_uring_track_remove(ichor_reactor_t* r, ichor_io_op_t* op) {
    if (!r || !op || !op->in_uring_list) return;
    if (op->uring_prev) {
        op->uring_prev->uring_next = op->uring_next;
    } else if (r->uring_inflight_head == op) {
        r->uring_inflight_head = op->uring_next;
    }
    if (op->uring_next) {
        op->uring_next->uring_prev = op->uring_prev;
    }
    op->uring_prev = NULL;
    op->uring_next = NULL;
    op->in_uring_list = false;
}

static inline void ichor_reactor_drain_cancels(ichor_reactor_t* r) {
    if (!r || r->backend != ICHOR_REACTOR_URING) return;
    if (atomic_load_explicit(&r->cancel_pending, memory_order_acquire) == 0u) return;
    pthread_mutex_lock(&r->mu);
    ichor_io_op_t* head = r->cancel_head;
    r->cancel_head = NULL;
    r->cancel_tail = NULL;
    atomic_store_explicit(&r->cancel_pending, 0u, memory_order_release);
    pthread_mutex_unlock(&r->mu);

    while (head) {
        ichor_io_op_t* op = head;
        head = op->cancel_next;
        op->cancel_next = NULL;
        if (op->in_uring_list) {
            struct io_uring_sqe* sqe = ichor_reactor_uring_get_sqe(r);
            if (!sqe) {
                if (r->unsubmitted_sqes > 0) {
                    uint32_t enter_flags = ((atomic_load_explicit(r->sq_flags, memory_order_acquire) & IORING_SQ_CQ_OVERFLOW) != 0U)
                        ? IORING_ENTER_GETEVENTS : 0U;
                    (void)ichor_reactor_uring_enter(r, 0U, enter_flags);
                }
                sqe = ichor_reactor_uring_get_sqe(r);
            }
            if (sqe) {
                sqe->opcode = IORING_OP_ASYNC_CANCEL;
                sqe->fd = -1;
                sqe->addr = (uint64_t)(uintptr_t)op;
                sqe->cancel_flags = 0;
                sqe->user_data = ICHOR_REACTOR_CANCEL_TAG;
            }
        }
        ichor_io_op_release(op);
    }
}

static inline void ichor_reactor_epoll_sweep_list(ichor_reactor_t* r, ichor_io_op_t** head_ptr) {
    ichor_io_op_t** pp = head_ptr;
    while (*pp) {
        ichor_io_op_t* cur = *pp;
        if (atomic_load_explicit(&cur->state, memory_order_acquire) == ICHOR_IO_STATE_CANCELLED) {
            *pp = cur->next;
            cur->next = NULL;
            atomic_store_explicit(&cur->owner_worker, NULL, memory_order_release);
            if (cur->op_kind == ICHOR_IO_OP_TCP_CONNECT && cur->fd >= 0) {
                close(cur->fd);
                cur->fd = -1;
            }
            atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
            ichor_io_op_release(cur);
        } else {
            pp = &cur->next;
        }
    }
}

static inline void ichor_reactor_sweep_cancelled_poll_ops(ichor_reactor_t* r) {
    if (!r || r->backend != ICHOR_REACTOR_EPOLL) return;
    if (atomic_exchange_explicit(&r->epoll_cancel_pending, 0u, memory_order_acq_rel) == 0u) return;
    int i = 0;
    while (i < r->epoll_active_count) {
        int fd = r->epoll_active_fds[i];
        ichor_epoll_fd_slot_t* slot = &r->epoll_fds[fd];
        ichor_reactor_epoll_sweep_list(r, &slot->read_head);
        ichor_reactor_epoll_sweep_list(r, &slot->write_head);
        int prev_count = r->epoll_active_count;
        ichor_reactor_epoll_sync_fd(r, fd);
        if (r->epoll_active_count == prev_count) {
            i += 1;
        }
    }
}
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
static inline void ichor_reactor_sweep_cancelled_poll_ops(ichor_reactor_t* r) {
    if (!r || r->backend != ICHOR_REACTOR_KQUEUE) return;
    ichor_io_op_t** pp = &r->poll_head;
    while (*pp) {
        ichor_io_op_t* cur = *pp;
        if (atomic_load_explicit(&cur->state, memory_order_acquire) == ICHOR_IO_STATE_CANCELLED) {
            *pp = cur->next;
            cur->next = NULL;
            atomic_store_explicit(&cur->owner_worker, NULL, memory_order_release);
            if (cur->fd >= 0) {
                int16_t filt = (cur->op_kind == ICHOR_IO_OP_TCP_ACCEPT || cur->op_kind == ICHOR_IO_OP_TCP_READ)
                    ? EVFILT_READ : EVFILT_WRITE;
                struct kevent kev;
                EV_SET(&kev, (uintptr_t)cur->fd, filt, EV_DELETE, 0, 0, NULL);
                (void)kevent(r->kqfd, &kev, 1, NULL, 0, NULL);
            }
            if (cur->op_kind == ICHOR_IO_OP_TCP_CONNECT && cur->fd >= 0) {
                close(cur->fd);
                cur->fd = -1;
            }
            atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
            ichor_io_op_release(cur);
        } else {
            pp = &cur->next;
        }
    }
}
#endif

static inline void ichor_reactor_init(ichor_reactor_t* r) {
    memset(r, 0, sizeof(*r));
    r->initialized = true;
    r->backend = ICHOR_REACTOR_NONE;
    r->wake_fd = -1;
    r->wake_write_fd = -1;
    r->batch_threshold = ichor_reactor_batch_threshold_env();
    atomic_init(&r->wake_pending, 0u);
    atomic_init(&r->active_ops, 0);
    atomic_init(&r->remote_submit_pending, 0u);
    pthread_mutex_init(&r->mu, NULL);
#if defined(__linux__)
    r->ring_fd = -1;
    r->epfd = -1;
    atomic_init(&r->cancel_pending, 0u);
    atomic_init(&r->epoll_cancel_pending, 0u);
    int efd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
    if (efd >= 0) {
        r->wake_fd = efd;
        r->wake_write_fd = efd;
        if (!ichor_reactor_uring_init(r)) {
            int epfd = epoll_create1(EPOLL_CLOEXEC);
            if (epfd >= 0) {
                struct epoll_event ev;
                memset(&ev, 0, sizeof(ev));
                ev.events = EPOLLIN;
                ev.data.fd = r->wake_fd;
                if (epoll_ctl(epfd, EPOLL_CTL_ADD, r->wake_fd, &ev) == 0) {
                    r->epfd = epfd;
                    r->backend = ICHOR_REACTOR_EPOLL;
                } else {
                    close(epfd);
                }
            }
        }
    }
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
    r->kqfd = -1;
    int fds[2] = { -1, -1 };
    if (pipe(fds) == 0) {
        (void)ichor_fd_set_nonblock(fds[0]);
        (void)ichor_fd_set_nonblock(fds[1]);
        r->wake_fd = fds[0];
        r->wake_write_fd = fds[1];
        int kq = kqueue();
        if (kq >= 0) {
            struct kevent kev;
            EV_SET(&kev, (uintptr_t)r->wake_fd, EVFILT_READ, EV_ADD, 0, 0, NULL);
            if (kevent(kq, &kev, 1, NULL, 0, NULL) == 0) {
                r->kqfd = kq;
                r->backend = ICHOR_REACTOR_KQUEUE;
            } else {
                close(kq);
            }
        }
    }
#endif
}

static inline void ichor_reactor_cancel_list(ichor_io_op_t* cur) {
    while (cur) {
        ichor_io_op_t* nxt = cur->next;
        cur->next = NULL;
        atomic_store_explicit(&cur->owner_worker, NULL, memory_order_release);
        int32_t exp = ICHOR_IO_STATE_PENDING;
        (void)atomic_compare_exchange_strong_explicit(
            &cur->state, &exp, ICHOR_IO_STATE_CANCELLED,
            memory_order_acq_rel, memory_order_acquire);
        if (cur->op_kind == ICHOR_IO_OP_TCP_CONNECT && cur->fd >= 0) {
            close(cur->fd);
            cur->fd = -1;
        }
        ichor_io_op_release(cur);
        cur = nxt;
    }
}

static inline void ichor_reactor_destroy(ichor_reactor_t* r) {
    if (!r) return;
    pthread_rwlock_wrlock(&ichor_g_reactor_lifecycle_lock);
    if (!r->initialized) {
        pthread_rwlock_unlock(&ichor_g_reactor_lifecycle_lock);
        return;
    }
#if defined(__linux__)
    if (r->backend == ICHOR_REACTOR_URING) {
        if (r->sqes && r->sqes != MAP_FAILED) {
            munmap(r->sqes, r->sqes_map_size);
            r->sqes = NULL;
        }
        if (!r->single_mmap && r->cq_ptr && r->cq_ptr != MAP_FAILED) {
            munmap(r->cq_ptr, r->cq_map_size);
            r->cq_ptr = NULL;
        }
        if (r->sq_ptr && r->sq_ptr != MAP_FAILED) {
            munmap(r->sq_ptr, r->sq_map_size);
            r->sq_ptr = NULL;
        }
        if (r->ring_fd >= 0) {
            close(r->ring_fd);
            r->ring_fd = -1;
        }
    }
    if (r->epfd >= 0) {
        close(r->epfd);
        r->epfd = -1;
    }
    if (r->wake_fd >= 0) {
        close(r->wake_fd);
        r->wake_fd = -1;
        r->wake_write_fd = -1;
    }
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
    if (r->kqfd >= 0) {
        close(r->kqfd);
        r->kqfd = -1;
    }
    if (r->wake_fd >= 0) close(r->wake_fd);
    if (r->wake_write_fd >= 0 && r->wake_write_fd != r->wake_fd) close(r->wake_write_fd);
    r->wake_fd = -1;
    r->wake_write_fd = -1;
#endif
    pthread_mutex_lock(&r->mu);
    ichor_io_op_t* lists[3] = { r->local_submit_head, r->submit_head, r->poll_head };
    r->local_submit_head = r->local_submit_tail = NULL;
    r->local_submit_count = 0;
    r->submit_head = r->submit_tail = r->poll_head = NULL;
#if defined(__linux__)
    ichor_io_op_t* uring_head = r->uring_inflight_head;
    r->uring_inflight_head = NULL;
    ichor_io_op_t* cancel_head = r->cancel_head;
    r->cancel_head = r->cancel_tail = NULL;
#endif
    pthread_mutex_unlock(&r->mu);
    for (int i = 0; i < 3; ++i) {
        ichor_reactor_cancel_list(lists[i]);
    }
    for (size_t i = 0; i < r->timer_heap_len; ++i) {
        ichor_io_op_t* cur = r->timer_heap[i];
        if (!cur) continue;
        cur->next = NULL;
        atomic_store_explicit(&cur->owner_worker, NULL, memory_order_release);
        int32_t exp = ICHOR_IO_STATE_PENDING;
        (void)atomic_compare_exchange_strong_explicit(
            &cur->state, &exp, ICHOR_IO_STATE_CANCELLED,
            memory_order_acq_rel, memory_order_acquire);
        ichor_io_op_release(cur);
    }
    free(r->timer_heap);
    r->timer_heap = NULL;
    r->timer_heap_len = 0;
    r->timer_heap_cap = 0;
#if defined(__linux__)
    for (int i = 0; i < r->epoll_active_count; ++i) {
        int fd = r->epoll_active_fds[i];
        ichor_epoll_fd_slot_t* slot = &r->epoll_fds[fd];
        ichor_reactor_cancel_list(slot->read_head);
        ichor_reactor_cancel_list(slot->write_head);
        slot->read_head = NULL;
        slot->write_head = NULL;
        slot->registered_mask = 0;
        slot->nonblock_set = false;
        slot->active_idx_plus1 = 0;
    }
    free(r->epoll_fds);
    r->epoll_fds = NULL;
    r->epoll_fds_cap = 0;
    free(r->epoll_active_fds);
    r->epoll_active_fds = NULL;
    r->epoll_active_count = 0;
    r->epoll_active_cap = 0;
    while (uring_head) {
        ichor_io_op_t* nxt = uring_head->uring_next;
        uring_head->uring_prev = NULL;
        uring_head->uring_next = NULL;
        uring_head->in_uring_list = false;
        atomic_store_explicit(&uring_head->owner_worker, NULL, memory_order_release);
        int32_t exp = ICHOR_IO_STATE_PENDING;
        (void)atomic_compare_exchange_strong_explicit(
            &uring_head->state, &exp, ICHOR_IO_STATE_CANCELLED,
            memory_order_acq_rel, memory_order_acquire);
        if (uring_head->op_kind == ICHOR_IO_OP_TCP_CONNECT && uring_head->fd >= 0) {
            close(uring_head->fd);
            uring_head->fd = -1;
        }
        ichor_io_op_release(uring_head);
        uring_head = nxt;
    }
    while (cancel_head) {
        ichor_io_op_t* nxt = cancel_head->cancel_next;
        cancel_head->cancel_next = NULL;
        ichor_io_op_release(cancel_head);
        cancel_head = nxt;
    }
#endif
    r->backend = ICHOR_REACTOR_NONE;
    r->initialized = false;
    pthread_mutex_destroy(&r->mu);
    pthread_rwlock_unlock(&ichor_g_reactor_lifecycle_lock);
}

static inline int64_t ichor_reactor_try_ready_op(ichor_io_op_t* op, bool* again_out) {
    *again_out = false;
    if (op->op_kind == ICHOR_IO_OP_TCP_ACCEPT) {
#if defined(__linux__)
        int cfd = accept4(op->fd, NULL, NULL, SOCK_NONBLOCK | SOCK_CLOEXEC);
#else
        int cfd = accept(op->fd, NULL, NULL);
        if (cfd >= 0) (void)ichor_fd_set_nonblock(cfd);
#endif
        if (cfd < 0) {
            if (errno == EAGAIN || errno == EWOULDBLOCK) {
                *again_out = true;
                return 0;
            }
            return -(int64_t)errno;
        }
        return (int64_t)cfd;
    } else if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT) {
        int cfd = op->fd;
        op->fd = -1;
        if (cfd < 0) {
            return -EBADF;
        }
        int so_err = 0;
        socklen_t slen = sizeof(so_err);
        if (getsockopt(cfd, SOL_SOCKET, SO_ERROR, &so_err, &slen) < 0) {
            int e = errno;
            close(cfd);
            return -(int64_t)e;
        }
        if (so_err != 0) {
            close(cfd);
            return -(int64_t)so_err;
        }
        return (int64_t)cfd;
    } else if (op->op_kind == ICHOR_IO_OP_TCP_READ) {
        ssize_t n = recv(op->fd, (void*)(uintptr_t)op->buf_ptr, (size_t)op->len, MSG_DONTWAIT);
        if (n < 0) {
            if (errno == EAGAIN || errno == EWOULDBLOCK) {
                *again_out = true;
                return 0;
            }
            return -(int64_t)errno;
        }
        return (int64_t)n;
    } else if (op->op_kind == ICHOR_IO_OP_TCP_WRITE) {
        ssize_t n = send(op->fd, (const void*)(uintptr_t)op->buf_ptr, (size_t)op->len, MSG_DONTWAIT | MSG_NOSIGNAL);
        if (n < 0) {
            if (errno == EAGAIN || errno == EWOULDBLOCK) {
                *again_out = true;
                return 0;
            }
            return -(int64_t)errno;
        }
        return (int64_t)n;
    }
    return -ENOSYS;
}

static inline bool ichor_timer_heap_push(ichor_reactor_t* r, ichor_io_op_t* op) {
    if (r->timer_heap_len >= r->timer_heap_cap) {
        size_t new_cap = (r->timer_heap_cap > 0) ? (r->timer_heap_cap * 2) : 16;
        ichor_io_op_t** next = (ichor_io_op_t**)realloc(
            r->timer_heap, new_cap * sizeof(ichor_io_op_t*));
        if (!next) return false;
        r->timer_heap = next;
        r->timer_heap_cap = new_cap;
    }
    size_t idx = r->timer_heap_len++;
    r->timer_heap[idx] = op;
    while (idx > 0) {
        size_t parent = (idx - 1) >> 1;
        if (r->timer_heap[parent]->deadline_ns <= op->deadline_ns) break;
        r->timer_heap[idx] = r->timer_heap[parent];
        idx = parent;
    }
    r->timer_heap[idx] = op;
    return true;
}

static inline ichor_io_op_t* ichor_timer_heap_pop(ichor_reactor_t* r) {
    if (r->timer_heap_len == 0) return NULL;
    ichor_io_op_t* top = r->timer_heap[0];
    r->timer_heap_len -= 1;
    if (r->timer_heap_len > 0) {
        ichor_io_op_t* last = r->timer_heap[r->timer_heap_len];
        size_t idx = 0;
        size_t n = r->timer_heap_len;
        for (;;) {
            size_t left = (idx << 1) + 1;
            if (left >= n) break;
            size_t right = left + 1;
            size_t smallest = (right < n && r->timer_heap[right]->deadline_ns < r->timer_heap[left]->deadline_ns)
                ? right : left;
            if (last->deadline_ns <= r->timer_heap[smallest]->deadline_ns) break;
            r->timer_heap[idx] = r->timer_heap[smallest];
            idx = smallest;
        }
        r->timer_heap[idx] = last;
    }
    return top;
}

static inline void ichor_reactor_fire_timers(ichor_reactor_t* r, int64_t* next_wait_ns_out) {
    while (r->timer_heap_len > 0 &&
           atomic_load_explicit(&r->timer_heap[0]->state, memory_order_acquire) == ICHOR_IO_STATE_CANCELLED) {
        ichor_io_op_t* dead = ichor_timer_heap_pop(r);
        atomic_store_explicit(&dead->owner_worker, NULL, memory_order_release);
        atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
        ichor_io_op_release(dead);
    }
    if (r->timer_heap_len == 0) {
        if (next_wait_ns_out) *next_wait_ns_out = -1;
        return;
    }
    int64_t now = ichor_task_rt_monotonic_ns();
    if (r->timer_heap[0]->deadline_ns > now) {
        if (next_wait_ns_out) *next_wait_ns_out = r->timer_heap[0]->deadline_ns - now;
        return;
    }
    while (r->timer_heap_len > 0) {
        ichor_io_op_t* cur = r->timer_heap[0];
        int32_t st = atomic_load_explicit(&cur->state, memory_order_acquire);
        if (st != ICHOR_IO_STATE_CANCELLED && cur->deadline_ns > now) {
            break;
        }
        (void)ichor_timer_heap_pop(r);
        atomic_store_explicit(&cur->owner_worker, NULL, memory_order_release);
        atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
        if (st != ICHOR_IO_STATE_CANCELLED) {
            ichor_io_op_complete(cur, 0);
        }
        ichor_io_op_release(cur);
    }
    if (next_wait_ns_out) {
        if (r->timer_heap_len > 0) {
            int64_t rem = r->timer_heap[0]->deadline_ns - now;
            *next_wait_ns_out = (rem > 0) ? rem : 0;
        } else {
            *next_wait_ns_out = -1;
        }
    }
}

static inline void ichor_reactor_drain_submissions(ichor_reactor_t* r) {
    ichor_io_op_t* head = r->local_submit_head;
    ichor_io_op_t* tail = r->local_submit_tail;
    r->local_submit_head = NULL;
    r->local_submit_tail = NULL;
    r->local_submit_count = 0;

    if (atomic_load_explicit(&r->remote_submit_pending, memory_order_acquire) != 0u) {
        pthread_mutex_lock(&r->mu);
        ichor_io_op_t* rhead = r->submit_head;
        r->submit_head = NULL;
        r->submit_tail = NULL;
        atomic_store_explicit(&r->remote_submit_pending, 0u, memory_order_release);
        pthread_mutex_unlock(&r->mu);
        if (rhead) {
            if (tail) {
                tail->next = rhead;
            } else {
                head = rhead;
            }
        }
    }

#if defined(__linux__)
    /* Sweep cancelled epoll ops BEFORE draining new submissions so a closed and
     * immediately reused FD clears stale registered_mask and nonblock_set first. */
    if (r->backend == ICHOR_REACTOR_EPOLL) {
        ichor_reactor_sweep_cancelled_poll_ops(r);
    }
#endif

    while (head) {
        ichor_io_op_t* op = head;
        head = op->next;
        op->next = NULL;

        if (atomic_load_explicit(&op->state, memory_order_acquire) == ICHOR_IO_STATE_CANCELLED) {
            atomic_store_explicit(&op->owner_worker, NULL, memory_order_release);
            if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT && op->fd >= 0) {
                close(op->fd);
                op->fd = -1;
            }
            atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
            ichor_io_op_release(op);
            continue;
        }

        if (op->op_kind == ICHOR_IO_OP_TIMER) {
            if (!ichor_timer_heap_push(r, op)) {
                atomic_store_explicit(&op->owner_worker, NULL, memory_order_release);
                atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                ichor_io_op_complete(op, -ENOMEM);
                ichor_io_op_release(op);
            }
            continue;
        }

#if defined(__linux__)
        if (r->backend == ICHOR_REACTOR_URING) {
            struct io_uring_sqe* sqe = ichor_reactor_uring_get_sqe(r);
            if (!sqe) {
                /* Ring full: flush and retry once */
                if (r->unsubmitted_sqes > 0) {
                    uint32_t enter_flags = ((atomic_load_explicit(r->sq_flags, memory_order_acquire) & IORING_SQ_CQ_OVERFLOW) != 0U)
                        ? IORING_ENTER_GETEVENTS : 0U;
                    (void)ichor_reactor_uring_enter(r, 0U, enter_flags);
                }
                sqe = ichor_reactor_uring_get_sqe(r);
            }
            if (!sqe) {
                atomic_store_explicit(&op->owner_worker, NULL, memory_order_release);
                if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT && op->fd >= 0) {
                    close(op->fd);
                    op->fd = -1;
                }
                atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                ichor_io_op_complete(op, -EAGAIN);
                ichor_io_op_release(op);
                continue;
            }
            sqe->user_data = (uint64_t)(uintptr_t)op;
            if (op->op_kind == ICHOR_IO_OP_TCP_ACCEPT) {
                sqe->opcode = IORING_OP_ACCEPT;
                sqe->fd = op->fd;
                sqe->addr = 0;
                sqe->addr2 = 0;
                sqe->accept_flags = SOCK_NONBLOCK | SOCK_CLOEXEC;
            } else if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT) {
                sqe->opcode = IORING_OP_POLL_ADD;
                sqe->fd = op->fd;
                sqe->poll32_events = POLLOUT;
            } else if (op->op_kind == ICHOR_IO_OP_TCP_READ) {
                sqe->opcode = IORING_OP_RECV;
                sqe->fd = op->fd;
                sqe->addr = op->buf_ptr;
                sqe->len = (uint32_t)op->len;
                sqe->msg_flags = 0;
            } else if (op->op_kind == ICHOR_IO_OP_TCP_WRITE) {
                sqe->opcode = IORING_OP_SEND;
                sqe->fd = op->fd;
                sqe->addr = op->buf_ptr;
                sqe->len = (uint32_t)op->len;
                sqe->msg_flags = MSG_NOSIGNAL;
            } else if (op->op_kind == ICHOR_IO_OP_FILE_READ) {
                sqe->opcode = IORING_OP_READ;
                sqe->fd = op->fd;
                sqe->addr = op->buf_ptr;
                sqe->len = (uint32_t)op->len;
                sqe->off = (uint64_t)op->offset;
            } else if (op->op_kind == ICHOR_IO_OP_FILE_WRITE) {
                sqe->opcode = IORING_OP_WRITE;
                sqe->fd = op->fd;
                sqe->addr = op->buf_ptr;
                sqe->len = (uint32_t)op->len;
                sqe->off = (uint64_t)op->offset;
            } else if (op->op_kind == ICHOR_IO_OP_FILE_OPEN) {
                sqe->opcode = IORING_OP_OPENAT;
                sqe->fd = AT_FDCWD;
                sqe->addr = op->buf_ptr;
                sqe->len = (uint32_t)op->open_mode;
                sqe->open_flags = (uint32_t)op->open_flags;
            }
            ichor_reactor_uring_track_add(r, op);
            continue;
        }
        if (r->backend == ICHOR_REACTOR_EPOLL) {
            if (atomic_load_explicit(&r->epoll_cancel_pending, memory_order_acquire) != 0u) {
                ichor_reactor_sweep_cancelled_poll_ops(r);
            }
            ichor_epoll_fd_slot_t* slot = ichor_reactor_epoll_ensure_fd(r, op->fd);
            if (!slot) {
                atomic_store_explicit(&op->owner_worker, NULL, memory_order_release);
                if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT && op->fd >= 0) {
                    close(op->fd);
                    op->fd = -1;
                }
                atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                ichor_io_op_complete(op, -ENOMEM);
                ichor_io_op_release(op);
                continue;
            }
            if (op->op_kind == ICHOR_IO_OP_TCP_ACCEPT && !slot->nonblock_set) {
                (void)ichor_fd_set_nonblock(op->fd);
                slot->nonblock_set = true;
            }
            bool again = false;
            if (op->op_kind != ICHOR_IO_OP_TCP_CONNECT) {
                int64_t immediate = ichor_reactor_try_ready_op(op, &again);
                if (!again) {
                    if (slot->registered_mask == 0 && !slot->read_head && !slot->write_head) {
                        slot->nonblock_set = false;
                    }
                    atomic_store_explicit(&op->owner_worker, NULL, memory_order_release);
                    atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                    ichor_io_op_complete(op, immediate);
                    ichor_io_op_release(op);
                    continue;
                }
            }
            if (op->op_kind == ICHOR_IO_OP_TCP_ACCEPT || op->op_kind == ICHOR_IO_OP_TCP_READ) {
                op->next = slot->read_head;
                slot->read_head = op;
            } else {
                op->next = slot->write_head;
                slot->write_head = op;
            }
            ichor_reactor_epoll_sync_fd(r, op->fd);
            continue;
        }
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
        if (r->backend == ICHOR_REACTOR_KQUEUE) {
            if (op->op_kind == ICHOR_IO_OP_TCP_ACCEPT) {
                (void)ichor_fd_set_nonblock(op->fd);
            }
            bool again = false;
            if (op->op_kind != ICHOR_IO_OP_TCP_CONNECT) {
                int64_t immediate = ichor_reactor_try_ready_op(op, &again);
                if (!again) {
                    atomic_store_explicit(&op->owner_worker, NULL, memory_order_release);
                    atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                    ichor_io_op_complete(op, immediate);
                    ichor_io_op_release(op);
                    continue;
                }
            }
            int16_t filt = (op->op_kind == ICHOR_IO_OP_TCP_ACCEPT || op->op_kind == ICHOR_IO_OP_TCP_READ)
                ? EVFILT_READ : EVFILT_WRITE;
            struct kevent kev;
            EV_SET(&kev, (uintptr_t)op->fd, filt, EV_ADD | EV_ONESHOT, 0, 0, op);
            if (kevent(r->kqfd, &kev, 1, NULL, 0, NULL) < 0) {
                int e = errno;
                atomic_store_explicit(&op->owner_worker, NULL, memory_order_release);
                if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT && op->fd >= 0) {
                    close(op->fd);
                    op->fd = -1;
                }
                atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                ichor_io_op_complete(op, -(int64_t)e);
                ichor_io_op_release(op);
            } else {
                op->next = r->poll_head;
                r->poll_head = op;
            }
            continue;
        }
#endif
        atomic_store_explicit(&op->owner_worker, NULL, memory_order_release);
        if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT && op->fd >= 0) {
            close(op->fd);
            op->fd = -1;
        }
        atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
        ichor_io_op_complete(op, -ENOSYS);
        ichor_io_op_release(op);
    }
#if defined(__linux__)
    if (r->backend == ICHOR_REACTOR_URING) {
        ichor_reactor_drain_cancels(r);
    } else if (r->backend == ICHOR_REACTOR_EPOLL) {
        ichor_reactor_sweep_cancelled_poll_ops(r);
    }
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
    if (r->backend == ICHOR_REACTOR_KQUEUE) {
        ichor_reactor_sweep_cancelled_poll_ops(r);
    }
#endif
}

/* timeout_ns: 0 = non-blocking poll, < 0 = wait indefinitely (or until next timer), > 0 = max wait ns */
static inline void ichor_reactor_poll(ichor_reactor_t* r, int64_t max_wait_ns) {
    if (!r || r->backend == ICHOR_REACTOR_NONE) return;
    ichor_reactor_drain_submissions(r);

    int64_t timer_wait_ns = -1;
    ichor_reactor_fire_timers(r, &timer_wait_ns);

    int64_t wait_ns = max_wait_ns;
    if (timer_wait_ns >= 0 && (wait_ns < 0 || timer_wait_ns < wait_ns)) {
        wait_ns = timer_wait_ns;
    }

#if defined(__linux__)
    if (r->backend == ICHOR_REACTOR_URING) {
        if (wait_ns != 0) {
            ichor_reactor_uring_arm_wake(r);
        }
        bool can_wait = (wait_ns != 0) && r->wake_armed;
        bool added_timeout = false;
        if (can_wait && wait_ns > 0) {
            struct io_uring_sqe* tsqe = ichor_reactor_uring_get_sqe(r);
            if (tsqe) {
                r->timeout_ts.tv_sec = wait_ns / 1000000000LL;
                r->timeout_ts.tv_nsec = wait_ns % 1000000000LL;
                tsqe->opcode = IORING_OP_TIMEOUT;
                tsqe->fd = -1;
                tsqe->addr = (uint64_t)(uintptr_t)&r->timeout_ts;
                tsqe->len = 1;
                tsqe->off = 0;
                tsqe->user_data = ICHOR_REACTOR_TIMER_TAG;
                added_timeout = true;
            }
        }
        uint32_t sq_flags = atomic_load_explicit(r->sq_flags, memory_order_acquire);
        uint32_t to_submit = r->unsubmitted_sqes;
        uint32_t min_complete = can_wait ? 1U : 0U;
        bool need_cq_overflow = (sq_flags & IORING_SQ_CQ_OVERFLOW) != 0U;
        bool need_taskrun = r->defer_taskrun && ((sq_flags & IORING_SQ_TASKRUN) != 0U);
        bool need_getevents = (min_complete > 0U) || need_cq_overflow ||
            (r->defer_taskrun && (to_submit > 0U || need_taskrun));
        uint32_t flags = need_getevents ? IORING_ENTER_GETEVENTS : 0U;
        if (to_submit > 0U || min_complete > 0U || need_taskrun || need_cq_overflow) {
            (void)ichor_reactor_uring_enter(r, min_complete, flags);
        }

        uint32_t head = atomic_load_explicit(r->cq_head, memory_order_relaxed);
        uint32_t tail = atomic_load_explicit(r->cq_tail, memory_order_acquire);
        bool saw_timer_cqe = false;
        while (head != tail) {
            struct io_uring_cqe* cqe = &r->cqes[head & r->cq_mask];
            uint64_t ud = cqe->user_data;
            int32_t res = cqe->res;
            head += 1;
            if (ud == ICHOR_REACTOR_WAKE_TAG) {
                r->wake_armed = false;
                ichor_reactor_drain_wake(r);
            } else if (ud == ICHOR_REACTOR_TIMER_TAG) {
                saw_timer_cqe = true;
            } else if (ud == ICHOR_REACTOR_CANCEL_TAG || ud == ICHOR_REACTOR_TIMER_REMOVE_TAG) {
                /* Async cancel / timeout-remove completion; target op has its own CQE. */
            } else if (ud != 0) {
                ichor_io_op_t* op = (ichor_io_op_t*)(uintptr_t)ud;
                ichor_reactor_uring_track_remove(r, op);
                atomic_store_explicit(&op->owner_worker, NULL, memory_order_release);
                atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                int64_t final_res = (int64_t)res;
                if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT) {
                    int cfd = op->fd;
                    op->fd = -1;
                    if (cfd < 0) {
                        final_res = (res < 0) ? (int64_t)res : -EBADF;
                    } else if (res < 0) {
                        close(cfd);
                        final_res = (int64_t)res;
                    } else {
                        int so_err = 0;
                        socklen_t slen = sizeof(so_err);
                        if (getsockopt(cfd, SOL_SOCKET, SO_ERROR, &so_err, &slen) < 0) {
                            int e = errno;
                            close(cfd);
                            final_res = -(int64_t)e;
                        } else if (so_err != 0) {
                            close(cfd);
                            final_res = -(int64_t)so_err;
                        } else {
                            final_res = (int64_t)cfd;
                        }
                    }
                }
                ichor_io_op_complete(op, final_res);
                ichor_io_op_release(op);
            }
        }
        atomic_store_explicit(r->cq_head, head, memory_order_release);
        if (added_timeout && !saw_timer_cqe) {
            /* Cancel the unused timeout SQE so it does not linger across waits */
            struct io_uring_sqe* csqe = ichor_reactor_uring_get_sqe(r);
            if (csqe) {
                csqe->opcode = IORING_OP_TIMEOUT_REMOVE;
                csqe->addr = ICHOR_REACTOR_TIMER_TAG;
                csqe->user_data = ICHOR_REACTOR_TIMER_REMOVE_TAG;
            }
        }
        ichor_reactor_fire_timers(r, NULL);
        return;
    }

    if (r->backend == ICHOR_REACTOR_EPOLL) {
        int timeout_ms = 0;
        if (wait_ns < 0) {
            timeout_ms = -1;
        } else if (wait_ns > 0) {
            int64_t ms = (wait_ns >= 60000000000LL) ? 60000LL : ((wait_ns + 999999LL) / 1000000LL);
            timeout_ms = (int)ms;
        }
        struct epoll_event evs[64];
        int n = epoll_wait(r->epfd, evs, 64, timeout_ms);
        for (int i = 0; i < n; ++i) {
            int fd = evs[i].data.fd;
            uint32_t rev = evs[i].events;
            if (fd == r->wake_fd) {
                ichor_reactor_drain_wake(r);
                ichor_reactor_sweep_cancelled_poll_ops(r);
                continue;
            }
            if (fd < 0 || fd >= r->epoll_fds_cap) continue;
            ichor_epoll_fd_slot_t* slot = &r->epoll_fds[fd];
            ichor_io_op_t* cancelled_list = NULL;
            ichor_io_op_t* completed_head = NULL;
            ichor_io_op_t* completed_tail = NULL;

            if ((rev & (EPOLLIN | EPOLLERR | EPOLLHUP)) && slot->read_head) {
                ichor_io_op_t* ready_list = slot->read_head;
                slot->read_head = NULL;
                ichor_io_op_t* rearm_list = NULL;
                while (ready_list) {
                    ichor_io_op_t* cur = ready_list;
                    ready_list = cur->next;
                    cur->next = NULL;
                    if (atomic_load_explicit(&cur->state, memory_order_acquire) == ICHOR_IO_STATE_CANCELLED) {
                        cur->next = cancelled_list;
                        cancelled_list = cur;
                        continue;
                    }
                    bool again = false;
                    int64_t res = ichor_reactor_try_ready_op(cur, &again);
                    if (again) {
                        cur->next = rearm_list;
                        rearm_list = cur;
                    } else {
                        cur->result = res;
                        if (completed_tail) {
                            completed_tail->next = cur;
                            completed_tail = cur;
                        } else {
                            completed_head = cur;
                            completed_tail = cur;
                        }
                    }
                }
                slot->read_head = rearm_list;
            }

            if ((rev & (EPOLLOUT | EPOLLERR | EPOLLHUP)) && slot->write_head) {
                ichor_io_op_t* ready_list = slot->write_head;
                slot->write_head = NULL;
                ichor_io_op_t* rearm_list = NULL;
                while (ready_list) {
                    ichor_io_op_t* cur = ready_list;
                    ready_list = cur->next;
                    cur->next = NULL;
                    if (atomic_load_explicit(&cur->state, memory_order_acquire) == ICHOR_IO_STATE_CANCELLED) {
                        cur->next = cancelled_list;
                        cancelled_list = cur;
                        continue;
                    }
                    bool again = false;
                    int64_t res = ichor_reactor_try_ready_op(cur, &again);
                    if (again) {
                        cur->next = rearm_list;
                        rearm_list = cur;
                    } else {
                        cur->result = res;
                        if (completed_tail) {
                            completed_tail->next = cur;
                            completed_tail = cur;
                        } else {
                            completed_head = cur;
                            completed_tail = cur;
                        }
                    }
                }
                slot->write_head = rearm_list;
            }

            /* Sync epoll registration BEFORE publishing completion so callers cannot
             * close or reuse fd concurrently with epoll_ctl(EPOLL_CTL_DEL). */
            ichor_reactor_epoll_sync_fd(r, fd);

            while (completed_head) {
                ichor_io_op_t* cur = completed_head;
                completed_head = cur->next;
                cur->next = NULL;
                atomic_store_explicit(&cur->owner_worker, NULL, memory_order_release);
                atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                ichor_io_op_complete(cur, cur->result);
                ichor_io_op_release(cur);
            }
            while (cancelled_list) {
                ichor_io_op_t* cur = cancelled_list;
                cancelled_list = cur->next;
                cur->next = NULL;
                atomic_store_explicit(&cur->owner_worker, NULL, memory_order_release);
                if (cur->op_kind == ICHOR_IO_OP_TCP_CONNECT && cur->fd >= 0) {
                    close(cur->fd);
                    cur->fd = -1;
                }
                atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                ichor_io_op_release(cur);
            }
        }
        ichor_reactor_fire_timers(r, NULL);
        return;
    }
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
    if (r->backend == ICHOR_REACTOR_KQUEUE) {
        struct timespec ts;
        struct timespec* tsp = NULL;
        if (wait_ns == 0) {
            ts.tv_sec = 0;
            ts.tv_nsec = 0;
            tsp = &ts;
        } else if (wait_ns > 0) {
            ts.tv_sec = (time_t)(wait_ns / 1000000000LL);
            ts.tv_nsec = (long)(wait_ns % 1000000000LL);
            tsp = &ts;
        }
        struct kevent evs[64];
        int n = kevent(r->kqfd, NULL, 0, evs, 64, tsp);
        for (int i = 0; i < n; ++i) {
            if ((int)evs[i].ident == r->wake_fd) {
                ichor_reactor_drain_wake(r);
                ichor_reactor_sweep_cancelled_poll_ops(r);
                continue;
            }
            ichor_io_op_t* op = (ichor_io_op_t*)evs[i].udata;
            if (!op) continue;
            ichor_io_op_t** pp = &r->poll_head;
            while (*pp) {
                if (*pp == op) {
                    *pp = op->next;
                    op->next = NULL;
                    break;
                }
                pp = &(*pp)->next;
            }
            if (atomic_load_explicit(&op->state, memory_order_acquire) == ICHOR_IO_STATE_CANCELLED) {
                if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT && op->fd >= 0) {
                    close(op->fd);
                    op->fd = -1;
                }
                atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                ichor_io_op_release(op);
                continue;
            }
            bool again = false;
            int64_t res = ichor_reactor_try_ready_op(op, &again);
            if (again) {
                int16_t filt = (op->op_kind == ICHOR_IO_OP_TCP_ACCEPT || op->op_kind == ICHOR_IO_OP_TCP_READ)
                    ? EVFILT_READ : EVFILT_WRITE;
                struct kevent kev;
                EV_SET(&kev, (uintptr_t)op->fd, filt, EV_ADD | EV_ONESHOT, 0, 0, op);
                if (kevent(r->kqfd, &kev, 1, NULL, 0, NULL) == 0) {
                    op->next = r->poll_head;
                    r->poll_head = op;
                } else {
                    int e = errno;
                    if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT && op->fd >= 0) {
                        close(op->fd);
                        op->fd = -1;
                    }
                    atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                    ichor_io_op_complete(op, -(int64_t)e);
                    ichor_io_op_release(op);
                }
            } else {
                atomic_store_explicit(&op->owner_worker, NULL, memory_order_release);
                atomic_fetch_sub_explicit(&r->active_ops, 1, memory_order_acq_rel);
                ichor_io_op_complete(op, res);
                ichor_io_op_release(op);
            }
        }
        ichor_reactor_fire_timers(r, NULL);
        return;
    }
#endif
}

/* Lock-free worker parker wake helpers */
static inline void ichor_worker_unpark(ichor_worker_t* w) {
    atomic_store_explicit(&w->park_state, ICHOR_WORKER_NOTIFIED, memory_order_release);
    if (w->reactor.backend != ICHOR_REACTOR_NONE) {
        ichor_reactor_signal_wake(&w->reactor);
        return;
    }
#if defined(__linux__)
    ichor_futex_wake_one(&w->park_state);
#else
    pthread_mutex_lock(&w->park_mu);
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

ICHOR_RT_API uint64_t ichor_task_rt_waker_clone(uint64_t waker_h) {
    if (!waker_h) return 0;
    ichor_task_retain((ichor_task_t*)(uintptr_t)waker_h);
    return waker_h;
}

ICHOR_RT_API void ichor_task_rt_waker_drop(uint64_t waker_h) {
    if (!waker_h) return;
    ichor_task_release((ichor_task_t*)(uintptr_t)waker_h);
}

ICHOR_RT_API void ichor_task_rt_waker_wake(uint64_t waker_h) {
    if (!waker_h) return;
    ichor_task_t* task = (ichor_task_t*)(uintptr_t)waker_h;
    ichor_task_retain(task);
    atomic_thread_fence(memory_order_seq_cst);
    int64_t st = atomic_load_explicit(&task->poll_state, memory_order_seq_cst);
    for (;;) {
        if (st == ICHOR_TASK_POLL_COMPLETE ||
            st == ICHOR_TASK_POLL_SCHEDULED ||
            st == ICHOR_TASK_POLL_RUNNING_NOTIFIED) {
            ichor_task_release(task);
            return;
        }
        if (st == ICHOR_TASK_POLL_RUNNING) {
            if (atomic_compare_exchange_weak_explicit(
                    &task->poll_state, &st, ICHOR_TASK_POLL_RUNNING_NOTIFIED,
                    memory_order_acq_rel, memory_order_acquire)) {
                ichor_task_release(task);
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
                ichor_task_release(task);
                return;
            }
            continue;
        }
        ichor_task_release(task);
        return;
    }
}

static inline int64_t ichor_rt_total_active(ichor_rt_t* rt) {
    int64_t total = atomic_load_explicit(&rt->active_tasks, memory_order_acquire);
    for (int64_t i = 0; i < rt->num_workers; ++i) {
        total += atomic_load_explicit(&rt->workers[i].active_delta, memory_order_acquire);
    }
    return total;
}

static inline void ichor_rt_begin_active(ichor_rt_t* rt) {
    ichor_worker_t* w = ichor_tls_worker;
    if (w && w->rt == rt) {
        int64_t cur = atomic_load_explicit(&w->active_delta, memory_order_relaxed);
        atomic_store_explicit(&w->active_delta, cur + 1, memory_order_release);
    } else {
        atomic_fetch_add_explicit(&rt->active_tasks, 1, memory_order_relaxed);
    }
}

static inline void ichor_rt_finish_active(ichor_rt_t* rt) {
    ichor_worker_t* w = ichor_tls_worker;
    if (w && w->rt == rt) {
        int64_t cur = atomic_load_explicit(&w->active_delta, memory_order_relaxed);
        atomic_store_explicit(&w->active_delta, cur - 1, memory_order_release);
        if (__builtin_expect(atomic_load_explicit(&rt->shutdown, memory_order_acquire) != 0, 0)) {
            atomic_thread_fence(memory_order_seq_cst);
            if (ichor_rt_total_active(rt) <= 0) {
                ichor_rt_wake_all(rt);
            }
        }
    } else {
        atomic_fetch_sub_explicit(&rt->active_tasks, 1, memory_order_acq_rel);
        if (__builtin_expect(atomic_load_explicit(&rt->shutdown, memory_order_acquire) != 0, 0)) {
            atomic_thread_fence(memory_order_seq_cst);
            if (ichor_rt_total_active(rt) <= 0) {
                ichor_rt_wake_all(rt);
            }
        }
    }
}

static inline void ichor_rt_exec_task(ichor_rt_t* rt, ichor_task_t* task) {
    bool is_cancelled = (atomic_load_explicit(&task->cancelled, memory_order_acquire) != 0 ||
                         ichor_cancel_tok_check(task->cancel_tok));
    if (is_cancelled && task->kind != ICHOR_TASK_KIND_POLL) {
        ichor_task_complete(task, -125 /* ECANCELED */);
        ichor_rt_finish_active(rt);
        ichor_task_release(task);
        return;
    }

    ichor_task_t* prev_task = ichor_tls_current_task;
    ichor_tls_current_task = task;
    ichor_tls_coop_budget = ICHOR_COOP_BUDGET_INIT;

    if (task->kind == ICHOR_TASK_KIND_POLL) {
        ichor_task_retain(task);
        atomic_store_explicit(&task->poll_state, ICHOR_TASK_POLL_RUNNING, memory_order_seq_cst);
        int64_t status = task->poll_fn(task->arg, (uint64_t)(uintptr_t)task);
        ichor_tls_current_task = prev_task;
        if (status == ICHOR_POLL_PENDING) {
            if (is_cancelled) {
                ichor_task_complete(task, -125 /* ECANCELED */);
                ichor_rt_finish_active(rt);
                ichor_task_release(task);
                ichor_task_release(task);
                return;
            }
            int64_t st = atomic_load_explicit(&task->poll_state, memory_order_acquire);
            for (;;) {
                if (st == ICHOR_TASK_POLL_RUNNING_NOTIFIED) {
                    if (atomic_compare_exchange_weak_explicit(
                            &task->poll_state, &st, ICHOR_TASK_POLL_SCHEDULED,
                            memory_order_acq_rel, memory_order_acquire)) {
                        ichor_rt_schedule_task(rt, task);
                        ichor_task_release(task);
                        return;
                    }
                    continue;
                }
                if (st == ICHOR_TASK_POLL_RUNNING) {
                    if (atomic_compare_exchange_weak_explicit(
                            &task->poll_state, &st, ICHOR_TASK_POLL_IDLE,
                            memory_order_acq_rel, memory_order_acquire)) {
                        ichor_task_release(task);
                        return;
                    }
                    continue;
                }
                ichor_task_release(task);
                return;
            }
        } else if (status == ICHOR_POLL_CANCELLED) {
            ichor_task_complete(task, -125 /* ECANCELED */);
            ichor_rt_finish_active(rt);
            ichor_task_release(task);
            ichor_task_release(task);
        } else {
            int64_t out_val = 0;
            if (task->read_result_i64 && task->arg != 0) {
                out_val = ((int64_t*)(uintptr_t)task->arg)[1];
            }
            ichor_task_complete(task, out_val);
            ichor_rt_finish_active(rt);
            ichor_task_release(task);
            ichor_task_release(task);
        }
    } else if (task->kind == ICHOR_TASK_KIND_VOID_PTR) {
        task->void_fn(task->void_arg);
        ichor_tls_current_task = prev_task;
        ichor_task_complete(task, 0);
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

#if defined(__linux__) && (defined(__GNUC__) || defined(__clang__))
extern void ichor_tls_thread_stop(void) __attribute__((weak));
#endif

static void* ichor_worker_main(void* arg) {
    ichor_worker_t* w = (ichor_worker_t*)arg;
    ichor_rt_t* rt = w->rt;
    ichor_tls_worker = w;

    /* Initialize per-worker reactor on the owning worker thread so IORING_SETUP_SINGLE_ISSUER
     * binds to this thread rather than the creator thread. */
    ichor_reactor_init(&w->reactor);
    pthread_mutex_lock(&rt->init_mu);
    rt->workers_ready += 1;
    pthread_cond_broadcast(&rt->init_cv);
    pthread_mutex_unlock(&rt->init_mu);

    uint32_t tasks_since_poll = 0;
    for (;;) {
        ichor_task_t* t = ichor_worker_find_task(w);
        if (t) {
            ichor_rt_exec_task(rt, t);
            tasks_since_poll += 1;
            uint32_t limit = w->reactor.batch_threshold;
            if (tasks_since_poll >= limit || w->reactor.local_submit_count >= limit) {
                tasks_since_poll = 0;
                if (w->reactor.local_submit_count > 0 ||
                    atomic_load_explicit(&w->reactor.active_ops, memory_order_acquire) > 0) {
                    ichor_reactor_poll(&w->reactor, 0);
                }
            }
            continue;
        }
        if (w->reactor.local_submit_count > 0 ||
            atomic_load_explicit(&w->reactor.active_ops, memory_order_acquire) > 0) {
            tasks_since_poll = 0;
            ichor_reactor_poll(&w->reactor, 0);
            t = ichor_worker_find_task(w);
            if (t) {
                ichor_rt_exec_task(rt, t);
                tasks_since_poll += 1;
                continue;
            }
        }
        /* Brief spin before parking to catch bursty spawns/steals with low latency */
        bool found = false;
        for (int spin = 0; spin < 64; ++spin) {
            ichor_sync_cpu_relax();
            t = ichor_worker_find_task(w);
            if (t) {
                ichor_rt_exec_task(rt, t);
                tasks_since_poll += 1;
                found = true;
                break;
            }
        }
        if (found) continue;

        /* Dekker park protocol: mark self PARKED, set bit in parked_workers with seq_cst, then re-check all work & shutdown */
        uint64_t my_bit = 1ULL << w->worker_id;
        atomic_store_explicit(&w->park_state, ICHOR_WORKER_PARKED, memory_order_relaxed);
        atomic_fetch_or_explicit(&rt->parked_workers, my_bit, memory_order_seq_cst);

        if (w->reactor.local_submit_count > 0 ||
            atomic_load_explicit(&w->reactor.active_ops, memory_order_acquire) > 0) {
            tasks_since_poll = 0;
            ichor_reactor_poll(&w->reactor, 0);
        }

        t = ichor_worker_find_task(w);
        if (t) {
            atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
            atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
            ichor_rt_exec_task(rt, t);
            tasks_since_poll += 1;
            continue;
        }

        if (atomic_load_explicit(&rt->shutdown, memory_order_acquire) != 0 &&
            ichor_rt_total_active(rt) <= 0) {
            atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
            atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
            break;
        }

        if (w->reactor.backend != ICHOR_REACTOR_NONE) {
            if (atomic_load_explicit(&w->park_state, memory_order_acquire) == ICHOR_WORKER_PARKED) {
                tasks_since_poll = 0;
                ichor_reactor_poll(&w->reactor, -1);
            }
        } else {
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
        }
        atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
        atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
    }

    if (w->local_free_count > 0) {
        ichor_task_pool_flush_local(w, w->local_free_count);
    }
    while (w->local_io_op_free) {
        ichor_io_op_t* op = w->local_io_op_free;
        w->local_io_op_free = op->next;
        free(op);
    }
    w->local_io_op_free_count = 0;
    ichor_tls_worker = NULL;
#if defined(__linux__) && (defined(__GNUC__) || defined(__clang__))
    if (ichor_tls_thread_stop) {
        ichor_tls_thread_stop();
    }
#endif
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
#if defined(__linux__) && (defined(__GNUC__) || defined(__clang__))
    if (ichor_tls_thread_stop) {
        ichor_tls_thread_stop();
    }
#endif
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
    pthread_mutex_init(&rt->init_mu, NULL);
    pthread_cond_init(&rt->init_cv, NULL);
    rt->workers_ready = 0;
    pthread_mutex_init(&rt->global_mu, NULL);
    pthread_mutex_init(&rt->blk_mu, NULL);
    pthread_cond_init(&rt->blk_cv, NULL);
    atomic_init(&rt->global_len, 0);
    atomic_init(&rt->shutdown, 0);
    atomic_init(&rt->steal_count, 0);
    atomic_init(&rt->active_tasks, 0);
    atomic_init(&rt->parked_workers, 0);

    if (posix_memalign((void**)&rt->workers, 64, (size_t)num_workers * sizeof(ichor_worker_t)) != 0 || !rt->workers) {
        pthread_cond_destroy(&rt->init_cv);
        pthread_mutex_destroy(&rt->init_mu);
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
        atomic_init(&rt->workers[i].active_delta, 0);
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
            pthread_mutex_lock(&rt->init_mu);
            while (rt->workers_ready < i) {
                pthread_cond_wait(&rt->init_cv, &rt->init_mu);
            }
            pthread_mutex_unlock(&rt->init_mu);
            ichor_rt_wake_all(rt);
            for (int64_t j = 0; j < i; ++j) {
                pthread_join(rt->workers[j].thread, NULL);
            }
            for (int64_t j = 0; j < num_workers; ++j) {
                ichor_reactor_destroy(&rt->workers[j].reactor);
#if !defined(__linux__)
                pthread_cond_destroy(&rt->workers[j].park_cv);
                pthread_mutex_destroy(&rt->workers[j].park_mu);
#endif
            }
            pthread_cond_destroy(&rt->init_cv);
            pthread_mutex_destroy(&rt->init_mu);
            pthread_mutex_destroy(&rt->global_mu);
            pthread_cond_destroy(&rt->blk_cv);
            pthread_mutex_destroy(&rt->blk_mu);
            free(rt->workers);
            free(rt);
            return 0;
        }
    }
    pthread_mutex_lock(&rt->init_mu);
    while (rt->workers_ready < num_workers) {
        pthread_cond_wait(&rt->init_cv, &rt->init_mu);
    }
    pthread_mutex_unlock(&rt->init_mu);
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

    for (int64_t i = 0; i < rt->num_workers; ++i) {
        ichor_reactor_destroy(&rt->workers[i].reactor);
#if !defined(__linux__)
        pthread_cond_destroy(&rt->workers[i].park_cv);
        pthread_mutex_destroy(&rt->workers[i].park_mu);
#endif
    }
    pthread_cond_destroy(&rt->init_cv);
    pthread_mutex_destroy(&rt->init_mu);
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
        if (ichor_tls_nonworker_cache.head) {
            t = ichor_tls_nonworker_cache.head;
            ichor_tls_nonworker_cache.head = t->next;
            ichor_tls_nonworker_cache.count -= 1;
        } else {
            ichor_tls_nonworker_ensure_key();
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
                    batch_tail->next = ichor_tls_nonworker_cache.head;
                    ichor_tls_nonworker_cache.head = batch_head;
                    ichor_tls_nonworker_cache.count += n;
                }
            }
            pthread_mutex_unlock(&ichor_g_task_pool.mu);
        }
    }

    if (!t) {
        if (posix_memalign((void**)&t, 64, sizeof(ichor_task_t)) != 0 || !t) return NULL;
        memset(t, 0, sizeof(ichor_task_t));
        t->from_slab = 0;
    }

    t->kind = kind;
    t->fn = NULL;
    t->poll_fn = NULL;
    t->void_fn = NULL;
    t->void_arg = NULL;
    if (kind == ICHOR_TASK_KIND_POLL) {
        t->poll_fn = (ichor_poll_fn_t)(uintptr_t)fn_ptr;
    } else if (kind == ICHOR_TASK_KIND_VOID_PTR) {
        t->void_fn = (ichor_void_fn_t)(uintptr_t)fn_ptr;
        t->void_arg = (void*)(uintptr_t)arg;
    } else {
        t->fn = (ichor_task_fn_t)(uintptr_t)fn_ptr;
    }
    t->arg = arg;
    t->read_result_i64 = read_result_i64 ? 1 : 0;
    t->free_arg_on_done = free_arg_on_done ? 1 : 0;
    t->rt = rt;
    t->group = group;
    t->race = NULL;
    t->race_slot = 0;
    t->cancel_tok = (ichor_cancel_tok_t*)(uintptr_t)cancel_tok_h;
    ichor_cancel_tok_retain(t->cancel_tok);
    t->result = 0;
    t->next = NULL;
    t->scope_next = NULL;
    atomic_store_explicit(&t->poll_state, ICHOR_TASK_POLL_SCHEDULED, memory_order_relaxed);
    atomic_store_explicit(&t->cancelled, 0, memory_order_relaxed);
    atomic_store_explicit(&t->wait_state, ICHOR_TASK_RUNNING, memory_order_relaxed);
    atomic_store_explicit(&t->waiter_workers_mask, 0, memory_order_relaxed);
    atomic_store_explicit(&t->waiter_overflow, NULL, memory_order_relaxed);
    atomic_store_explicit(&t->refcount, init_refcount, memory_order_relaxed);
    return t;
}

static pthread_once_t ichor_default_rt_once = PTHREAD_ONCE_INIT;
static _Atomic uint64_t ichor_default_rt_handle = 0;

static void ichor_default_rt_atexit(void) {
    uint64_t h = atomic_exchange_explicit(&ichor_default_rt_handle, 0, memory_order_acq_rel);
    if (h != 0) {
        ichor_task_rt_destroy(h);
    }
}

void ichor_task_rt_shutdown_default(void);
void ichor_task_rt_shutdown_default(void) {
    ichor_default_rt_atexit();
}

static void ichor_default_rt_init(void) {
    uint64_t h = ichor_task_rt_create(0);
    atomic_store_explicit(&ichor_default_rt_handle, h, memory_order_release);
    if (h != 0) {
        atexit(ichor_default_rt_atexit);
    }
}

ICHOR_RT_API uint64_t ichor_task_rt_default(void) {
    pthread_once(&ichor_default_rt_once, ichor_default_rt_init);
    return atomic_load_explicit(&ichor_default_rt_handle, memory_order_acquire);
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn(uint64_t rt_h, uint64_t fn_ptr, uint64_t arg) {
    if (!rt_h || !fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(rt, ICHOR_TASK_KIND_SYNC, fn_ptr, arg, 0, false, false, NULL, 2);
    if (!t) return 0;
    ichor_rt_begin_active(rt);
    ichor_rt_schedule_task(rt, t);
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn_with_cancel(uint64_t rt_h, uint64_t fn_ptr, uint64_t arg, uint64_t cancel_tok_h) {
    if (!rt_h || !fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(rt, ICHOR_TASK_KIND_SYNC, fn_ptr, arg, cancel_tok_h, false, false, NULL, 2);
    if (!t) return 0;
    ichor_rt_begin_active(rt);
    ichor_rt_schedule_task(rt, t);
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn_poll(uint64_t rt_h, uint64_t poll_fn_ptr, uint64_t state_ptr, uint64_t cancel_tok_h) {
    if (!rt_h || !poll_fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(rt, ICHOR_TASK_KIND_POLL, poll_fn_ptr, state_ptr, cancel_tok_h, false, false, NULL, 2);
    if (!t) return 0;
    ichor_rt_begin_active(rt);
    ichor_rt_schedule_task(rt, t);
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn_poll_result(uint64_t rt_h, uint64_t poll_fn_ptr, uint64_t state_ptr, uint64_t cancel_tok_h) {
    if (!rt_h || !poll_fn_ptr) return 0;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_task_t* t = ichor_alloc_task(rt, ICHOR_TASK_KIND_POLL, poll_fn_ptr, state_ptr, cancel_tok_h, true, false, NULL, 2);
    if (!t) return 0;
    ichor_rt_begin_active(rt);
    ichor_rt_schedule_task(rt, t);
    return (uint64_t)(uintptr_t)t;
}

static inline bool ichor_rt_enqueue_blocking_task(ichor_rt_t* rt, ichor_task_t* t) {
    pthread_mutex_lock(&rt->blk_mu);
    if (atomic_load_explicit(&rt->shutdown, memory_order_acquire) != 0) {
        pthread_mutex_unlock(&rt->blk_mu);
        return false;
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
            return false;
        }
    }
    pthread_cond_signal(&rt->blk_cv);
    pthread_mutex_unlock(&rt->blk_mu);
    return true;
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
    if (!ichor_rt_enqueue_blocking_task(rt, t)) {
        if (t->cancel_tok) {
            ichor_cancel_tok_release(t->cancel_tok);
            t->cancel_tok = NULL;
        }
        ichor_task_pool_return(t);
        return 0;
    }
    return (uint64_t)(uintptr_t)t;
}

ICHOR_RT_API uint64_t ichor_task_rt_spawn_blocking(uint64_t rt_h, uint64_t fn_ptr, uint64_t arg, uint64_t cancel_tok_h) {
    return ichor_task_rt_spawn_blocking_internal(rt_h, fn_ptr, arg, cancel_tok_h, NULL);
}

ICHOR_RT_API int64_t ichor_task_rt_join(uint64_t handle_h) {
    if (!handle_h) return 0;
    ichor_task_t* t = (ichor_task_t*)(uintptr_t)handle_h;

    /* Fast path: already completed */
    if (atomic_load_explicit(&t->wait_state, memory_order_acquire) == ICHOR_TASK_DONE) {
        return t->result;
    }

    /* Worker-assisted join: help run tasks and park in local reactor instead of spinning! */
    ichor_worker_t* w = ichor_tls_worker;
    if (w && w->rt == t->rt) {
        bool use_mask = (w->worker_id >= 0 && w->worker_id < 64);
        uint64_t my_bit = use_mask ? (1ULL << w->worker_id) : 0ULL;
        bool overflow_registered = false;
        while (atomic_load_explicit(&t->wait_state, memory_order_acquire) != ICHOR_TASK_DONE) {
            ichor_task_t* help = ichor_worker_find_task(w);
            if (help) {
                ichor_rt_exec_task(w->rt, help);
                continue;
            }
            if (atomic_load_explicit(&w->reactor.active_ops, memory_order_acquire) > 0) {
                ichor_reactor_poll(&w->reactor, 0);
                if (atomic_load_explicit(&t->wait_state, memory_order_acquire) == ICHOR_TASK_DONE) break;
                help = ichor_worker_find_task(w);
                if (help) {
                    ichor_rt_exec_task(w->rt, help);
                    continue;
                }
            }
            atomic_store_explicit(&w->park_state, ICHOR_WORKER_PARKED, memory_order_relaxed);
            bool waiter_registered = true;
            if (use_mask) {
                atomic_fetch_or_explicit(&t->waiter_workers_mask, my_bit, memory_order_seq_cst);
            } else if (!overflow_registered) {
                overflow_registered = ichor_task_add_overflow_waiter(t, w);
                waiter_registered = overflow_registered;
            }
            uint32_t exp = ICHOR_TASK_RUNNING;
            (void)atomic_compare_exchange_strong_explicit(
                &t->wait_state, &exp, ICHOR_TASK_HAS_WAITER,
                memory_order_seq_cst, memory_order_acquire);
            if (use_mask) {
                atomic_fetch_or_explicit(&w->rt->parked_workers, my_bit, memory_order_seq_cst);
            }
            if (atomic_load_explicit(&t->wait_state, memory_order_seq_cst) == ICHOR_TASK_DONE) {
                if (use_mask) {
                    atomic_fetch_and_explicit(&w->rt->parked_workers, ~my_bit, memory_order_relaxed);
                    atomic_fetch_and_explicit(&t->waiter_workers_mask, ~my_bit, memory_order_relaxed);
                }
                atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
                break;
            }
            help = ichor_worker_find_task(w);
            if (help) {
                if (use_mask) {
                    atomic_fetch_and_explicit(&w->rt->parked_workers, ~my_bit, memory_order_relaxed);
                    atomic_fetch_and_explicit(&t->waiter_workers_mask, ~my_bit, memory_order_relaxed);
                }
                atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
                ichor_rt_exec_task(w->rt, help);
                continue;
            }
            if (waiter_registered && w->reactor.backend != ICHOR_REACTOR_NONE) {
                if (atomic_load_explicit(&w->park_state, memory_order_acquire) == ICHOR_WORKER_PARKED) {
                    ichor_reactor_poll(&w->reactor, -1);
                }
            } else {
                ichor_sync_cpu_relax();
            }
            if (use_mask) {
                atomic_fetch_and_explicit(&w->rt->parked_workers, ~my_bit, memory_order_relaxed);
                atomic_fetch_and_explicit(&t->waiter_workers_mask, ~my_bit, memory_order_relaxed);
            }
            atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
        }
        if (use_mask) {
            atomic_fetch_and_explicit(&t->waiter_workers_mask, ~my_bit, memory_order_relaxed);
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
    ichor_scope_group_t* g = NULL;
    if (posix_memalign((void**)&g, 64, sizeof(ichor_scope_group_t)) != 0 || !g) return NULL;
    memset(g, 0, sizeof(ichor_scope_group_t));
    g->rt = rt;
    g->cancel = (ichor_cancel_tok_t*)(uintptr_t)ichor_task_rt_cancel_token_create(parent_cancel_h);
    g->cancel_on_error = cancel_on_error;
    pthread_mutex_init(&g->mu, NULL);
    pthread_cond_init(&g->done_cv, NULL);
    atomic_init(&g->task_head, NULL);
    atomic_init(&g->task_count, 0);
    /* Start remaining at 1 (owner guard) so it cannot drop to 0 while spawns are in flight. */
    atomic_init(&g->remaining, 1);
    atomic_init(&g->done, 0u);
    atomic_init(&g->failed, 0);
    atomic_init(&g->waiter_worker, NULL);
    atomic_init(&g->completed, 0);
    atomic_init(&g->cancelled, 0);
    atomic_init(&g->sum, 0);
    return g;
}

static inline void ichor_scope_group_track(ichor_scope_group_t* g, ichor_task_t* t) {
    ichor_task_t* head = atomic_load_explicit(&g->task_head, memory_order_relaxed);
    for (;;) {
        t->scope_next = head;
        if (atomic_compare_exchange_weak_explicit(
                &g->task_head, &head, t,
                memory_order_release, memory_order_relaxed)) {
            break;
        }
    }
    atomic_fetch_add_explicit(&g->task_count, 1, memory_order_relaxed);
}

static inline void ichor_scope_group_wait_and_free(ichor_scope_group_t* g, int64_t* out_stats) {
    if (!g) return;
    /* Release owner guard. If rem == 0, all tasks already completed before this point. */
    int64_t rem = atomic_fetch_sub_explicit(&g->remaining, 1, memory_order_acq_rel) - 1;
    if (rem > 0) {
        ichor_worker_t* w = ichor_tls_worker;
        if (w && w->rt == g->rt) {
            uint64_t my_bit = 1ULL << w->worker_id;
            while (atomic_load_explicit(&g->done, memory_order_acquire) == 0u) {
                ichor_task_t* help = ichor_worker_find_task(w);
                if (help) {
                    ichor_rt_exec_task(w->rt, help);
                    continue;
                }
                if (atomic_load_explicit(&w->reactor.active_ops, memory_order_acquire) > 0) {
                    ichor_reactor_poll(&w->reactor, 0);
                    if (atomic_load_explicit(&g->done, memory_order_acquire) != 0u) break;
                    help = ichor_worker_find_task(w);
                    if (help) {
                        ichor_rt_exec_task(w->rt, help);
                        continue;
                    }
                }
                atomic_store_explicit(&w->park_state, ICHOR_WORKER_PARKED, memory_order_relaxed);
                atomic_store_explicit(&g->waiter_worker, w, memory_order_seq_cst);
                atomic_fetch_or_explicit(&w->rt->parked_workers, my_bit, memory_order_seq_cst);
                if (atomic_load_explicit(&g->done, memory_order_seq_cst) != 0u) {
                    atomic_fetch_and_explicit(&w->rt->parked_workers, ~my_bit, memory_order_relaxed);
                    atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
                    break;
                }
                help = ichor_worker_find_task(w);
                if (help) {
                    atomic_fetch_and_explicit(&w->rt->parked_workers, ~my_bit, memory_order_relaxed);
                    atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
                    ichor_rt_exec_task(w->rt, help);
                    continue;
                }
                if (w->reactor.backend != ICHOR_REACTOR_NONE) {
                    if (atomic_load_explicit(&w->park_state, memory_order_acquire) == ICHOR_WORKER_PARKED) {
                        ichor_reactor_poll(&w->reactor, -1);
                    }
                } else {
                    ichor_sync_cpu_relax();
                }
                atomic_fetch_and_explicit(&w->rt->parked_workers, ~my_bit, memory_order_relaxed);
                atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
            }
            atomic_store_explicit(&g->waiter_worker, NULL, memory_order_release);
            /* Ensure the last completing worker has finished cond_broadcast + unlock before destroying g->mu. */
            pthread_mutex_lock(&g->mu);
            pthread_mutex_unlock(&g->mu);
        } else {
            for (int spin = 0; spin < 64; ++spin) {
                if (atomic_load_explicit(&g->done, memory_order_acquire) != 0u) break;
                ichor_sync_cpu_relax();
            }
            pthread_mutex_lock(&g->mu);
            while (atomic_load_explicit(&g->done, memory_order_acquire) == 0u) {
                pthread_cond_wait(&g->done_cv, &g->mu);
            }
            pthread_mutex_unlock(&g->mu);
        }
    }

    if (out_stats) {
        out_stats[0] = (atomic_load_explicit(&g->failed, memory_order_acquire) == 0) ? 1 : 0;
        out_stats[1] = g->first_err;
        out_stats[2] = atomic_load_explicit(&g->completed, memory_order_acquire);
        out_stats[3] = atomic_load_explicit(&g->cancelled, memory_order_acquire);
        out_stats[4] = atomic_load_explicit(&g->sum, memory_order_acquire);
    }

    ichor_task_t* cur = atomic_load_explicit(&g->task_head, memory_order_acquire);
    while (cur) {
        ichor_task_t* next = cur->scope_next;
        ichor_task_release(cur);
        cur = next;
    }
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
    atomic_fetch_add_explicit(&g->remaining, 1, memory_order_relaxed);
    ichor_scope_group_track(g, t);
    ichor_rt_begin_active(g->rt);
    ichor_rt_schedule_task(g->rt, t);
}

ICHOR_RT_API void ichor_task_rt_scope_spawn_poll(uint64_t scope_h, uint64_t poll_fn_ptr, uint64_t state_ptr) {
    if (!scope_h || !poll_fn_ptr) return;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    ichor_task_t* t = ichor_alloc_task(
        g->rt, ICHOR_TASK_KIND_POLL, poll_fn_ptr, state_ptr,
        (uint64_t)(uintptr_t)g->cancel, false, false, g, 2
    );
    if (!t) return;
    atomic_fetch_add_explicit(&g->remaining, 1, memory_order_relaxed);
    ichor_scope_group_track(g, t);
    ichor_rt_begin_active(g->rt);
    ichor_rt_schedule_task(g->rt, t);
}

ICHOR_RT_API void ichor_task_rt_scope_spawn_poll_result(uint64_t scope_h, uint64_t poll_fn_ptr, uint64_t state_ptr) {
    if (!scope_h || !poll_fn_ptr) return;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    ichor_task_t* t = ichor_alloc_task(
        g->rt, ICHOR_TASK_KIND_POLL, poll_fn_ptr, state_ptr,
        (uint64_t)(uintptr_t)g->cancel, true, false, g, 2
    );
    if (!t) return;
    atomic_fetch_add_explicit(&g->remaining, 1, memory_order_relaxed);
    ichor_scope_group_track(g, t);
    ichor_rt_begin_active(g->rt);
    ichor_rt_schedule_task(g->rt, t);
}

ICHOR_RT_API void ichor_task_rt_scope_spawn_blocking(uint64_t scope_h, uint64_t fn_ptr, uint64_t arg) {
    if (!scope_h || !fn_ptr) return;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    ichor_task_t* t = ichor_alloc_task(
        g->rt, ICHOR_TASK_KIND_SYNC, fn_ptr, arg,
        (uint64_t)(uintptr_t)g->cancel, false, false, g, 2
    );
    if (!t) return;
    atomic_fetch_add_explicit(&g->remaining, 1, memory_order_acq_rel);
    ichor_scope_group_track(g, t);
    if (!ichor_rt_enqueue_blocking_task(g->rt, t)) {
        atomic_fetch_sub_explicit(&g->task_count, 1, memory_order_relaxed);
        /* Owner guard keeps remaining >= 1 during spawn; release execution ref only (list holds the other ref). */
        atomic_fetch_sub_explicit(&g->remaining, 1, memory_order_acq_rel);
        ichor_task_release(t);
    }
}

ICHOR_RT_API void ichor_task_rt_scope_cancel(uint64_t scope_h) {
    if (!scope_h) return;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    if (g->cancel) {
        atomic_store_explicit(&g->cancel->cancelled, 1, memory_order_release);
    }
    ichor_task_t* t = atomic_load_explicit(&g->task_head, memory_order_acquire);
    while (t) {
        atomic_store_explicit(&t->cancelled, 1, memory_order_release);
        if (t->kind == ICHOR_TASK_KIND_POLL) {
            ichor_task_rt_waker_wake((uint64_t)(uintptr_t)t);
        }
        t = t->scope_next;
    }
}

ICHOR_RT_API bool ichor_task_rt_scope_is_cancelled(uint64_t scope_h) {
    if (!scope_h) return false;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    return ichor_cancel_tok_check(g->cancel);
}

ICHOR_RT_API int64_t ichor_task_rt_scope_task_count(uint64_t scope_h) {
    if (!scope_h) return 0;
    ichor_scope_group_t* g = (ichor_scope_group_t*)(uintptr_t)scope_h;
    return atomic_load_explicit(&g->task_count, memory_order_acquire);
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
    atomic_fetch_add_explicit(&g->remaining, 1, memory_order_relaxed);
    ichor_scope_group_track(g, t);
    ichor_rt_begin_active(g->rt);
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
    atomic_fetch_add_explicit(&g->remaining, 1, memory_order_relaxed);
    ichor_scope_group_track(g, t);
    ichor_rt_begin_active(g->rt);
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
    ichor_rt_begin_active(rt);
    ichor_rt_schedule_task(rt, t);
}

/* ======================== Event-Driven Race & Timeout ======================== */

ICHOR_RT_API void ichor_task_rt_race_two(uint64_t rt_h, uint64_t fn_a, uint64_t arg_a, uint64_t fn_b, uint64_t arg_b, uint64_t out_ptr) {
    int64_t* out = (int64_t*)(uintptr_t)out_ptr;
    if (!rt_h) rt_h = ichor_task_rt_default();
    if (!rt_h || !fn_a || !fn_b) {
        if (out) { out[0] = -1; out[1] = 0; out[2] = 0; }
        return;
    }
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    ichor_race_t* rc = (ichor_race_t*)calloc(1, sizeof(ichor_race_t));
    if (!rc) {
        if (out) { out[0] = -1; out[1] = 0; out[2] = 0; }
        return;
    }
    atomic_init(&rc->state, 0u);
    atomic_init(&rc->winner_idx, -1);
    atomic_init(&rc->waiter_worker, NULL);
    pthread_mutex_init(&rc->mu, NULL);
    pthread_cond_init(&rc->cv, NULL);
    rc->tok = (ichor_cancel_tok_t*)(uintptr_t)ichor_task_rt_cancel_token_create(0);

    ichor_task_t* ta = ichor_alloc_task(rt, ICHOR_TASK_KIND_SYNC, fn_a, arg_a, (uint64_t)(uintptr_t)rc->tok, false, false, NULL, 2);
    ichor_task_t* tb = ichor_alloc_task(rt, ICHOR_TASK_KIND_SYNC, fn_b, arg_b, (uint64_t)(uintptr_t)rc->tok, false, false, NULL, 2);
    if (!ta || !tb) {
        if (ta) ichor_task_release(ta);
        if (tb) ichor_task_release(tb);
        if (rc->tok) ichor_cancel_tok_release(rc->tok);
        pthread_cond_destroy(&rc->cv);
        pthread_mutex_destroy(&rc->mu);
        free(rc);
        if (out) { out[0] = -1; out[1] = 0; out[2] = 0; }
        return;
    }

    rc->tasks[0] = ta;
    rc->tasks[1] = tb;
    ta->race = rc;
    ta->race_slot = 0;
    tb->race = rc;
    tb->race_slot = 1;

    atomic_fetch_add_explicit(&rt->active_tasks, 2, memory_order_acq_rel);
    ichor_rt_schedule_task(rt, ta);
    ichor_rt_schedule_task(rt, tb);

    ichor_worker_t* w = ichor_tls_worker;
    if (w && w->rt == rt) {
        uint64_t my_bit = 1ULL << w->worker_id;
        while (atomic_load_explicit(&rc->state, memory_order_acquire) != 2u) {
            ichor_task_t* help = ichor_worker_find_task(w);
            if (help) {
                ichor_rt_exec_task(rt, help);
                continue;
            }
            atomic_store_explicit(&w->park_state, ICHOR_WORKER_PARKED, memory_order_relaxed);
            atomic_store_explicit(&rc->waiter_worker, w, memory_order_release);
            uint32_t exp = 0u;
            (void)atomic_compare_exchange_strong_explicit(
                &rc->state, &exp, 1u, memory_order_acq_rel, memory_order_acquire);
            atomic_fetch_or_explicit(&rt->parked_workers, my_bit, memory_order_seq_cst);
            if (atomic_load_explicit(&rc->state, memory_order_acquire) == 2u) {
                atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
                atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
                break;
            }
            help = ichor_worker_find_task(w);
            if (help) {
                atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
                atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
                ichor_rt_exec_task(rt, help);
                continue;
            }
            if (w->reactor.backend != ICHOR_REACTOR_NONE) {
                if (atomic_load_explicit(&w->park_state, memory_order_acquire) == ICHOR_WORKER_PARKED) {
                    ichor_reactor_poll(&w->reactor, -1);
                } else if (w->reactor.local_submit_count > 0) {
                    ichor_reactor_poll(&w->reactor, 0);
                }
            } else {
                ichor_sync_cpu_relax();
            }
            atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
            atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
        }
        atomic_store_explicit(&rc->waiter_worker, NULL, memory_order_release);
    } else {
#if defined(__linux__)
        for (;;) {
            uint32_t st = atomic_load_explicit(&rc->state, memory_order_acquire);
            if (st == 2u) break;
            if (st == 0u) {
                uint32_t exp = 0u;
                if (!atomic_compare_exchange_strong_explicit(
                        &rc->state, &exp, 1u, memory_order_acq_rel, memory_order_acquire)) {
                    if (exp == 2u) break;
                }
            }
            ichor_futex_wait(&rc->state, 1u);
        }
#else
        pthread_mutex_lock(&rc->mu);
        for (;;) {
            uint32_t st = atomic_load_explicit(&rc->state, memory_order_acquire);
            if (st == 2u) break;
            if (st == 0u) {
                uint32_t exp = 0u;
                if (!atomic_compare_exchange_strong_explicit(
                        &rc->state, &exp, 1u, memory_order_acq_rel, memory_order_acquire)) {
                    if (exp == 2u) break;
                }
            }
            pthread_cond_wait(&rc->cv, &rc->mu);
        }
        pthread_mutex_unlock(&rc->mu);
#endif
    }

    int64_t winner_idx = atomic_load_explicit(&rc->winner_idx, memory_order_acquire);
    int64_t win_val = rc->win_val;
    ichor_task_t* loser = (winner_idx == 0) ? tb : ta;
    int64_t lres = ichor_task_rt_join((uint64_t)(uintptr_t)loser);
    int64_t loser_cancelled = (lres == -125 || ichor_task_rt_is_cancelled((uint64_t)(uintptr_t)loser)) ? 1 : 0;

    /* Also ensure winner task has fully finished ichor_task_complete before freeing rc */
    ichor_task_t* winner = (winner_idx == 0) ? ta : tb;
    (void)ichor_task_rt_join((uint64_t)(uintptr_t)winner);

    if (out) {
        out[0] = winner_idx;
        out[1] = win_val;
        out[2] = loser_cancelled;
    }

    ichor_task_release(ta);
    ichor_task_release(tb);
    if (rc->tok) ichor_cancel_tok_release(rc->tok);
    pthread_cond_destroy(&rc->cv);
    pthread_mutex_destroy(&rc->mu);
    free(rc);
}

ICHOR_RT_API void ichor_task_rt_with_timeout(uint64_t rt_h, uint64_t task_fn, uint64_t arg, int64_t timeout_ns, uint64_t out_ptr) {
    int64_t* out = (int64_t*)(uintptr_t)out_ptr;
    if (!rt_h) rt_h = ichor_task_rt_default();
    if (!rt_h || !task_fn) {
        if (out) { out[0] = 1; out[1] = 0; }
        return;
    }
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    uint64_t tok_h = ichor_task_rt_cancel_token_create(0);
    uint64_t h = ichor_task_rt_spawn_with_cancel(rt_h, task_fn, arg, tok_h);
    if (!h) {
        ichor_task_rt_cancel_token_destroy(tok_h);
        if (out) { out[0] = 1; out[1] = 0; }
        return;
    }
    ichor_task_t* t = (ichor_task_t*)(uintptr_t)h;
    int64_t deadline = ichor_i64_saturating_add(
        ichor_task_rt_monotonic_ns(), timeout_ns > 0 ? timeout_ns : 0);
    bool timed_out = false;
    int64_t val = 0;

    ichor_worker_t* w = ichor_tls_worker;
    if (w && w->rt == rt) {
        bool use_mask = (w->worker_id >= 0 && w->worker_id < 64);
        uint64_t my_bit = use_mask ? (1ULL << w->worker_id) : 0ULL;
        bool overflow_registered = false;
        for (;;) {
            if (atomic_load_explicit(&t->wait_state, memory_order_acquire) == ICHOR_TASK_DONE) {
                val = t->result;
                break;
            }
            int64_t now = ichor_task_rt_monotonic_ns();
            if (now >= deadline) {
                timed_out = true;
                break;
            }
            ichor_task_t* help = ichor_worker_find_task(w);
            if (help) {
                ichor_rt_exec_task(rt, help);
                continue;
            }
            atomic_store_explicit(&w->park_state, ICHOR_WORKER_PARKED, memory_order_relaxed);
            bool waiter_registered = true;
            if (use_mask) {
                atomic_fetch_or_explicit(&t->waiter_workers_mask, my_bit, memory_order_seq_cst);
            } else if (!overflow_registered) {
                overflow_registered = ichor_task_add_overflow_waiter(t, w);
                waiter_registered = overflow_registered;
            }
            uint32_t exp = ICHOR_TASK_RUNNING;
            (void)atomic_compare_exchange_strong_explicit(
                &t->wait_state, &exp, ICHOR_TASK_HAS_WAITER,
                memory_order_seq_cst, memory_order_acquire);
            if (use_mask) {
                atomic_fetch_or_explicit(&rt->parked_workers, my_bit, memory_order_seq_cst);
            }
            if (atomic_load_explicit(&t->wait_state, memory_order_seq_cst) == ICHOR_TASK_DONE) {
                if (use_mask) {
                    atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
                    atomic_fetch_and_explicit(&t->waiter_workers_mask, ~my_bit, memory_order_relaxed);
                }
                atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
                val = t->result;
                break;
            }
            int64_t rem = deadline - ichor_task_rt_monotonic_ns();
            if (rem <= 0) {
                if (use_mask) {
                    atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
                    atomic_fetch_and_explicit(&t->waiter_workers_mask, ~my_bit, memory_order_relaxed);
                }
                atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
                timed_out = true;
                break;
            }
            if (waiter_registered && w->reactor.backend != ICHOR_REACTOR_NONE) {
                if (atomic_load_explicit(&w->park_state, memory_order_acquire) == ICHOR_WORKER_PARKED) {
                    ichor_reactor_poll(&w->reactor, rem);
                } else if (w->reactor.local_submit_count > 0) {
                    ichor_reactor_poll(&w->reactor, 0);
                }
            } else {
                ichor_sync_sleep_ns(rem < 1000000LL ? rem : 1000000LL);
            }
            if (use_mask) {
                atomic_fetch_and_explicit(&rt->parked_workers, ~my_bit, memory_order_relaxed);
                atomic_fetch_and_explicit(&t->waiter_workers_mask, ~my_bit, memory_order_relaxed);
            }
            atomic_store_explicit(&w->park_state, ICHOR_WORKER_ACTIVE, memory_order_relaxed);
        }
        if (use_mask) {
            atomic_fetch_and_explicit(&t->waiter_workers_mask, ~my_bit, memory_order_relaxed);
        }
    } else {
#if defined(__linux__)
        for (;;) {
            uint32_t st = atomic_load_explicit(&t->wait_state, memory_order_acquire);
            if (st == ICHOR_TASK_DONE) {
                val = t->result;
                break;
            }
            if (ichor_task_rt_monotonic_ns() >= deadline) {
                timed_out = true;
                break;
            }
            if (st == ICHOR_TASK_RUNNING) {
                uint32_t exp = ICHOR_TASK_RUNNING;
                if (!atomic_compare_exchange_strong_explicit(
                        &t->wait_state, &exp, ICHOR_TASK_HAS_WAITER,
                        memory_order_acq_rel, memory_order_acquire)) {
                    if (exp == ICHOR_TASK_DONE) {
                        val = t->result;
                        break;
                    }
                }
            }
            int frc = ichor_futex_wait_abs_ns(&t->wait_state, ICHOR_TASK_HAS_WAITER, deadline);
            if (frc == -ETIMEDOUT) {
                if (atomic_load_explicit(&t->wait_state, memory_order_acquire) == ICHOR_TASK_DONE) {
                    val = t->result;
                } else {
                    timed_out = true;
                }
                break;
            }
        }
#else
        ichor_task_wait_bucket_t* b = ichor_task_wait_bucket(t);
        pthread_mutex_lock(&b->mu);
        for (;;) {
            uint32_t st = atomic_load_explicit(&t->wait_state, memory_order_acquire);
            if (st == ICHOR_TASK_DONE) {
                val = t->result;
                break;
            }
            int64_t now = ichor_task_rt_monotonic_ns();
            if (now >= deadline) {
                timed_out = true;
                break;
            }
            if (st == ICHOR_TASK_RUNNING) {
                uint32_t exp = ICHOR_TASK_RUNNING;
                if (!atomic_compare_exchange_strong_explicit(
                        &t->wait_state, &exp, ICHOR_TASK_HAS_WAITER,
                        memory_order_acq_rel, memory_order_acquire)) {
                    if (exp == ICHOR_TASK_DONE) {
                        val = t->result;
                        break;
                    }
                }
            }
            struct timespec rt_now;
            clock_gettime(CLOCK_REALTIME, &rt_now);
            int64_t rem = deadline - now;
            int64_t total_ns = (int64_t)rt_now.tv_nsec + (rem % 1000000000LL);
            struct timespec abs_ts;
            abs_ts.tv_sec = rt_now.tv_sec + (time_t)(rem / 1000000000LL) + (time_t)(total_ns / 1000000000LL);
            abs_ts.tv_nsec = (long)(total_ns % 1000000000LL);
            int crc = pthread_cond_timedwait(&b->cv, &b->mu, &abs_ts);
            if (crc == ETIMEDOUT) {
                if (atomic_load_explicit(&t->wait_state, memory_order_acquire) == ICHOR_TASK_DONE) {
                    val = t->result;
                } else {
                    timed_out = true;
                }
                break;
            }
        }
        pthread_mutex_unlock(&b->mu);
#endif
    }

    if (timed_out) {
        ichor_task_rt_cancel_token_cancel(tok_h);
        ichor_task_rt_cancel(h);
        (void)ichor_task_rt_join(h);
    }

    if (out) {
        out[0] = timed_out ? 1 : 0;
        out[1] = val;
    }

    ichor_task_rt_handle_destroy(h);
    ichor_task_rt_cancel_token_destroy(tok_h);
}

/* ======================== Async I/O & Timer Operation API ======================== */

ICHOR_RT_API int64_t ichor_task_rt_reactor_backend(uint64_t rt_h) {
    if (!rt_h) rt_h = ichor_task_rt_default();
    if (!rt_h) return ICHOR_REACTOR_NONE;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    if (rt->num_workers <= 0 || !rt->workers) return ICHOR_REACTOR_NONE;
    return (int64_t)rt->workers[0].reactor.backend;
}

static inline ichor_worker_t* ichor_reactor_pick_worker(void) {
    if (ichor_tls_worker) return ichor_tls_worker;
    uint64_t rt_h = ichor_task_rt_default();
    if (!rt_h) return NULL;
    ichor_rt_t* rt = (ichor_rt_t*)(uintptr_t)rt_h;
    if (rt->num_workers <= 0 || !rt->workers) return NULL;
    return &rt->workers[0];
}

static inline ichor_io_op_t* ichor_io_op_alloc(int op_kind, uint64_t waker_h) {
    ichor_io_op_t* op = NULL;
    ichor_worker_t* w = ichor_tls_worker;
    if (w && w->local_io_op_free) {
        op = w->local_io_op_free;
        w->local_io_op_free = op->next;
        w->local_io_op_free_count -= 1;
        memset(op, 0, sizeof(ichor_io_op_t));
    } else {
        op = (ichor_io_op_t*)calloc(1, sizeof(ichor_io_op_t));
    }
    if (!op) return NULL;
    op->op_kind = op_kind;
    op->fd = -1;
    atomic_init(&op->state, ICHOR_IO_STATE_INIT);
    atomic_init(&op->refcount, 1);
    atomic_init(&op->owned_fd, -1);
    atomic_init(&op->owned_buf, (uintptr_t)0);
    atomic_init(&op->result_taken, 0);
    atomic_init(&op->waker_h, waker_h);
    atomic_init(&op->owner_worker, NULL);
    if (waker_h) {
        ichor_task_retain((ichor_task_t*)(uintptr_t)waker_h);
    }
    return op;
}

static inline void ichor_reactor_submit_op(ichor_worker_t* w, ichor_io_op_t* op) {
    atomic_store_explicit(&op->owner_worker, w, memory_order_seq_cst);
    int32_t exp = ICHOR_IO_STATE_INIT;
    if (!atomic_compare_exchange_strong_explicit(
            &op->state, &exp, ICHOR_IO_STATE_PENDING,
            memory_order_seq_cst, memory_order_seq_cst)) {
        if (exp == ICHOR_IO_STATE_CANCELLED) {
            atomic_store_explicit(&op->owner_worker, NULL, memory_order_release);
            if (op->op_kind == ICHOR_IO_OP_TCP_CONNECT && op->fd >= 0) {
                close(op->fd);
                op->fd = -1;
            }
            return;
        }
    }
    ichor_io_op_retain(op);
    ichor_reactor_t* r = &w->reactor;
    atomic_fetch_add_explicit(&r->active_ops, 1, memory_order_acq_rel);
    if (w == ichor_tls_worker) {
        /* Push to worker-owned queue without locking r->mu or flushing per op */
        op->next = NULL;
        if (r->local_submit_tail) {
            r->local_submit_tail->next = op;
            r->local_submit_tail = op;
        } else {
            r->local_submit_head = op;
            r->local_submit_tail = op;
        }
        r->local_submit_count += 1;
        if (r->local_submit_count >= r->batch_threshold) {
            ichor_reactor_poll(r, 0);
        }
    } else {
        pthread_mutex_lock(&r->mu);
        op->next = NULL;
        if (r->submit_tail) {
            r->submit_tail->next = op;
            r->submit_tail = op;
        } else {
            r->submit_head = op;
            r->submit_tail = op;
        }
        atomic_store_explicit(&r->remote_submit_pending, 1u, memory_order_release);
        pthread_mutex_unlock(&r->mu);
        ichor_worker_unpark(w);
    }
}

static inline int ichor_io_translate_open_flags(int64_t flags) {
    int oflags = 0;
    if ((flags & 3) == 0) oflags |= O_RDONLY;
    else if ((flags & 3) == 1) oflags |= O_WRONLY;
    else oflags |= O_RDWR;
    if (flags & 4) oflags |= O_CREAT;
    if (flags & 8) oflags |= O_TRUNC;
    if (flags & 16) oflags |= O_APPEND;
    return oflags;
}

static int64_t ichor_io_blocking_file_fn(uint64_t arg) {
    ichor_io_op_t* op = (ichor_io_op_t*)(uintptr_t)arg;
    if (!op) return 0;
    if (atomic_load_explicit(&op->state, memory_order_acquire) == ICHOR_IO_STATE_CANCELLED) {
        ichor_io_op_release(op);
        return -125;
    }
    int64_t res = -ENOSYS;
    if (op->op_kind == ICHOR_IO_OP_FILE_READ) {
        ssize_t n;
        do {
            n = pread(op->fd, (void*)(uintptr_t)op->buf_ptr, (size_t)op->len, (off_t)op->offset);
        } while (n < 0 && errno == EINTR);
        res = (n < 0) ? -(int64_t)errno : (int64_t)n;
    } else if (op->op_kind == ICHOR_IO_OP_FILE_WRITE) {
        ssize_t n;
        do {
            n = pwrite(op->fd, (const void*)(uintptr_t)op->buf_ptr, (size_t)op->len, (off_t)op->offset);
        } while (n < 0 && errno == EINTR);
        res = (n < 0) ? -(int64_t)errno : (int64_t)n;
    } else if (op->op_kind == ICHOR_IO_OP_FILE_OPEN) {
        int fd;
        do {
            fd = open((const char*)(uintptr_t)op->buf_ptr, op->open_flags, (mode_t)op->open_mode);
        } while (fd < 0 && errno == EINTR);
        res = (fd < 0) ? -(int64_t)errno : (int64_t)fd;
    } else if (op->op_kind == ICHOR_IO_OP_FILE_SIZE) {
        struct stat st;
        if (fstat(op->fd, &st) < 0) {
            res = -(int64_t)errno;
        } else {
            res = (int64_t)st.st_size;
        }
    }
    ichor_io_op_complete(op, res);
    ichor_io_op_release(op);
    return res;
}

typedef struct {
    ichor_io_op_t* op;
    ichor_worker_t* worker;
    int64_t port;
    char host[256];
} ichor_tcp_connect_req_t;

static int64_t ichor_io_blocking_tcp_connect_fn(uint64_t arg) {
    ichor_tcp_connect_req_t* req = (ichor_tcp_connect_req_t*)(uintptr_t)arg;
    if (!req) return 0;
    ichor_io_op_t* op = req->op;
    ichor_worker_t* w = req->worker;
    int64_t port = req->port;
    char host_buf[256];
    memcpy(host_buf, req->host, sizeof(host_buf));
    free(req);

    if (atomic_load_explicit(&op->state, memory_order_acquire) == ICHOR_IO_STATE_CANCELLED) {
        ichor_io_op_release(op);
        return -125;
    }

    struct addrinfo hints, *res = NULL;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    char port_buf[16];
    snprintf(port_buf, sizeof(port_buf), "%lld", (long long)port);
    if (getaddrinfo(host_buf, port_buf, &hints, &res) != 0 || !res) {
        ichor_io_op_complete(op, -EHOSTUNREACH);
        ichor_io_op_release(op);
        return -EHOSTUNREACH;
    }

    int fd = -1;
    int last_err = EHOSTUNREACH;
    bool connected = false;
    for (int pass = 0; pass < 2 && fd < 0; ++pass) {
        for (struct addrinfo* ai = res; ai != NULL; ai = ai->ai_next) {
            if ((pass == 0 && ai->ai_family != AF_INET) || (pass == 1 && ai->ai_family == AF_INET)) {
                continue;
            }
#if defined(__linux__)
            int sfd = socket(ai->ai_family, ai->ai_socktype | SOCK_NONBLOCK | SOCK_CLOEXEC, ai->ai_protocol);
#else
            int sfd = socket(ai->ai_family, ai->ai_socktype, ai->ai_protocol);
            if (sfd >= 0) (void)ichor_fd_set_nonblock(sfd);
#endif
            if (sfd < 0) {
                last_err = errno;
                continue;
            }
            int rc = connect(sfd, ai->ai_addr, ai->ai_addrlen);
            if (rc == 0) {
                fd = sfd;
                connected = true;
                break;
            }
            int err = errno;
            if (err == EINPROGRESS) {
                fd = sfd;
                break;
            }
            last_err = err;
            close(sfd);
        }
    }
    freeaddrinfo(res);
    if (fd < 0) {
        ichor_io_op_complete(op, -(int64_t)last_err);
        ichor_io_op_release(op);
        return -(int64_t)last_err;
    }
    if (connected) {
        ichor_io_op_complete(op, (int64_t)fd);
        ichor_io_op_release(op);
        return (int64_t)fd;
    }
    if (atomic_load_explicit(&op->state, memory_order_acquire) == ICHOR_IO_STATE_CANCELLED) {
        close(fd);
        ichor_io_op_release(op);
        return -125;
    }
    if (!w || w->reactor.backend == ICHOR_REACTOR_NONE) {
        close(fd);
        ichor_io_op_complete(op, -ENOSYS);
        ichor_io_op_release(op);
        return -ENOSYS;
    }
    op->fd = fd;
    ichor_reactor_submit_op(w, op);
    ichor_io_op_release(op);
    return 0;
}

ICHOR_RT_API uint64_t ichor_task_rt_io_timer_start(int64_t duration_ns, uint64_t waker_h) {
    ichor_io_op_t* op = ichor_io_op_alloc(ICHOR_IO_OP_TIMER, waker_h);
    if (!op) return 0;
    if (duration_ns <= 0) {
        ichor_io_op_complete(op, 0);
        return (uint64_t)(uintptr_t)op;
    }
    ichor_worker_t* w = ichor_reactor_pick_worker();
    if (!w || w->reactor.backend == ICHOR_REACTOR_NONE) {
        ichor_io_op_complete(op, -ENOSYS);
        return (uint64_t)(uintptr_t)op;
    }
    op->deadline_ns = ichor_i64_saturating_add(ichor_task_rt_monotonic_ns(), duration_ns);
    ichor_reactor_submit_op(w, op);
    return (uint64_t)(uintptr_t)op;
}

ICHOR_RT_API uint64_t ichor_task_rt_io_tcp_accept_start(int64_t listen_fd, uint64_t waker_h) {
    ichor_io_op_t* op = ichor_io_op_alloc(ICHOR_IO_OP_TCP_ACCEPT, waker_h);
    if (!op) return 0;
    if (listen_fd < 0) {
        ichor_io_op_complete(op, -EBADF);
        return (uint64_t)(uintptr_t)op;
    }
    op->fd = (int)listen_fd;
    ichor_worker_t* w = ichor_reactor_pick_worker();
    if (!w || w->reactor.backend == ICHOR_REACTOR_NONE) {
        ichor_io_op_complete(op, -ENOSYS);
        return (uint64_t)(uintptr_t)op;
    }
    ichor_reactor_submit_op(w, op);
    return (uint64_t)(uintptr_t)op;
}

ICHOR_RT_API uint64_t ichor_task_rt_io_tcp_connect_loopback_start(int64_t port, uint64_t waker_h) {
    ichor_io_op_t* op = ichor_io_op_alloc(ICHOR_IO_OP_TCP_CONNECT, waker_h);
    if (!op) return 0;
    if (port <= 0 || port > 65535) {
        ichor_io_op_complete(op, -EINVAL);
        return (uint64_t)(uintptr_t)op;
    }
#if defined(__linux__)
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
#else
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd >= 0) (void)ichor_fd_set_nonblock(fd);
#endif
    if (fd < 0) {
        ichor_io_op_complete(op, -(int64_t)errno);
        return (uint64_t)(uintptr_t)op;
    }
    struct sockaddr_in sa;
    memset(&sa, 0, sizeof(sa));
    sa.sin_family = AF_INET;
    sa.sin_port = htons((uint16_t)port);
    sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int rc = connect(fd, (struct sockaddr*)&sa, sizeof(sa));
    if (rc == 0) {
        ichor_io_op_complete(op, (int64_t)fd);
        return (uint64_t)(uintptr_t)op;
    }
    if (errno != EINPROGRESS) {
        int e = errno;
        close(fd);
        ichor_io_op_complete(op, -(int64_t)e);
        return (uint64_t)(uintptr_t)op;
    }
    op->fd = fd;
    ichor_worker_t* w = ichor_reactor_pick_worker();
    if (!w || w->reactor.backend == ICHOR_REACTOR_NONE) {
        close(fd);
        ichor_io_op_complete(op, -ENOSYS);
        return (uint64_t)(uintptr_t)op;
    }
    ichor_reactor_submit_op(w, op);
    return (uint64_t)(uintptr_t)op;
}

ICHOR_RT_API uint64_t ichor_task_rt_io_tcp_connect_start(uint64_t host_ptr, int64_t host_len, int64_t port, uint64_t waker_h) {
    ichor_io_op_t* op = ichor_io_op_alloc(ICHOR_IO_OP_TCP_CONNECT, waker_h);
    if (!op) return 0;
    if (!host_ptr || host_len <= 0 || host_len >= 256 || port <= 0 || port > 65535) {
        ichor_io_op_complete(op, -EINVAL);
        return (uint64_t)(uintptr_t)op;
    }
    char host_buf[256];
    memcpy(host_buf, (const void*)(uintptr_t)host_ptr, (size_t)host_len);
    host_buf[host_len] = '\0';

    ichor_worker_t* w = ichor_reactor_pick_worker();
    if (!w || w->reactor.backend == ICHOR_REACTOR_NONE) {
        ichor_io_op_complete(op, -ENOSYS);
        return (uint64_t)(uintptr_t)op;
    }

    /* Fast path for numeric IPv4/IPv6 literals: avoid getaddrinfo completely */
    struct sockaddr_storage ss;
    socklen_t sslen = 0;
    int family = 0;
    memset(&ss, 0, sizeof(ss));
    struct in_addr v4;
    struct in6_addr v6;
    if (inet_pton(AF_INET, host_buf, &v4) == 1) {
        struct sockaddr_in* sa4 = (struct sockaddr_in*)&ss;
        sa4->sin_family = AF_INET;
        sa4->sin_port = htons((uint16_t)port);
        sa4->sin_addr = v4;
        family = AF_INET;
        sslen = sizeof(struct sockaddr_in);
    } else if (inet_pton(AF_INET6, host_buf, &v6) == 1) {
        struct sockaddr_in6* sa6 = (struct sockaddr_in6*)&ss;
        sa6->sin6_family = AF_INET6;
        sa6->sin6_port = htons((uint16_t)port);
        sa6->sin6_addr = v6;
        family = AF_INET6;
        sslen = sizeof(struct sockaddr_in6);
    }

    if (family != 0) {
#if defined(__linux__)
        int fd = socket(family, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
#else
        int fd = socket(family, SOCK_STREAM, 0);
        if (fd >= 0) (void)ichor_fd_set_nonblock(fd);
#endif
        if (fd < 0) {
            ichor_io_op_complete(op, -(int64_t)errno);
            return (uint64_t)(uintptr_t)op;
        }
        int rc = connect(fd, (struct sockaddr*)&ss, sslen);
        if (rc == 0) {
            ichor_io_op_complete(op, (int64_t)fd);
            return (uint64_t)(uintptr_t)op;
        }
        if (errno != EINPROGRESS) {
            int e = errno;
            close(fd);
            ichor_io_op_complete(op, -(int64_t)e);
            return (uint64_t)(uintptr_t)op;
        }
        op->fd = fd;
        ichor_reactor_submit_op(w, op);
        return (uint64_t)(uintptr_t)op;
    }

    /* Hostname resolution: offload blocking getaddrinfo to blocking thread pool */
    ichor_tcp_connect_req_t* req = (ichor_tcp_connect_req_t*)malloc(sizeof(ichor_tcp_connect_req_t));
    if (!req) {
        ichor_io_op_complete(op, -ENOMEM);
        return (uint64_t)(uintptr_t)op;
    }
    req->op = op;
    req->worker = w;
    req->port = port;
    memcpy(req->host, host_buf, (size_t)host_len + 1);
    atomic_store_explicit(&op->state, ICHOR_IO_STATE_PENDING, memory_order_release);
    ichor_io_op_retain(op);
    uint64_t bh = ichor_task_rt_spawn_blocking_internal(
        (uint64_t)(uintptr_t)w->rt,
        (uint64_t)(uintptr_t)ichor_io_blocking_tcp_connect_fn,
        (uint64_t)(uintptr_t)req,
        0,
        NULL
    );
    if (!bh) {
        free(req);
        ichor_io_op_complete(op, -ENOMEM);
        ichor_io_op_release(op);
    } else {
        ichor_task_release((ichor_task_t*)(uintptr_t)bh);
    }
    return (uint64_t)(uintptr_t)op;
}

ICHOR_RT_API uint64_t ichor_task_rt_io_tcp_read_start(int64_t fd, uint64_t buf_ptr, int64_t len, uint64_t waker_h) {
    ichor_io_op_t* op = ichor_io_op_alloc(ICHOR_IO_OP_TCP_READ, waker_h);
    if (!op) return 0;
    if (fd < 0 || !buf_ptr || len <= 0) {
        ichor_io_op_complete(op, -EINVAL);
        return (uint64_t)(uintptr_t)op;
    }
    op->fd = (int)fd;
    op->buf_ptr = buf_ptr;
    op->len = len;
    ichor_worker_t* w = ichor_reactor_pick_worker();
    if (!w || w->reactor.backend == ICHOR_REACTOR_NONE) {
        ichor_io_op_complete(op, -ENOSYS);
        return (uint64_t)(uintptr_t)op;
    }
    ichor_reactor_submit_op(w, op);
    return (uint64_t)(uintptr_t)op;
}

ICHOR_RT_API uint64_t ichor_task_rt_io_tcp_write_start(int64_t fd, uint64_t buf_ptr, int64_t len, uint64_t waker_h) {
    ichor_io_op_t* op = ichor_io_op_alloc(ICHOR_IO_OP_TCP_WRITE, waker_h);
    if (!op) return 0;
    if (fd < 0 || !buf_ptr || len < 0) {
        ichor_io_op_complete(op, -EINVAL);
        return (uint64_t)(uintptr_t)op;
    }
    if (len == 0) {
        ichor_io_op_complete(op, 0);
        return (uint64_t)(uintptr_t)op;
    }
    op->fd = (int)fd;
    op->buf_ptr = buf_ptr;
    op->len = len;
    ichor_worker_t* w = ichor_reactor_pick_worker();
    if (!w || w->reactor.backend == ICHOR_REACTOR_NONE) {
        ichor_io_op_complete(op, -ENOSYS);
        return (uint64_t)(uintptr_t)op;
    }
    ichor_reactor_submit_op(w, op);
    return (uint64_t)(uintptr_t)op;
}

ICHOR_RT_API uint64_t ichor_task_rt_io_file_open_start(uint64_t path_ptr, int64_t path_len, int64_t flags, int64_t mode, uint64_t waker_h) {
    ichor_io_op_t* op = ichor_io_op_alloc(ICHOR_IO_OP_FILE_OPEN, waker_h);
    if (!op) return 0;
    if (!path_ptr || path_len <= 0 || path_len >= 4096) {
        ichor_io_op_complete(op, -EINVAL);
        return (uint64_t)(uintptr_t)op;
    }
    char* path_copy = (char*)malloc((size_t)path_len + 1);
    if (!path_copy) {
        ichor_io_op_complete(op, -ENOMEM);
        return (uint64_t)(uintptr_t)op;
    }
    memcpy(path_copy, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_copy[path_len] = '\0';
    op->buf_ptr = (uint64_t)(uintptr_t)path_copy;
    atomic_store_explicit(&op->owned_buf, (uintptr_t)path_copy, memory_order_release);
    op->open_flags = ichor_io_translate_open_flags(flags);
    op->open_mode = (mode == 0) ? 0644 : (int)mode;

    ichor_worker_t* w = ichor_reactor_pick_worker();
    if (!w) {
        ichor_io_op_complete(op, -ENOSYS);
        return (uint64_t)(uintptr_t)op;
    }
#if defined(__linux__)
    if (w->reactor.backend == ICHOR_REACTOR_URING) {
        ichor_reactor_submit_op(w, op);
        return (uint64_t)(uintptr_t)op;
    }
#endif
    atomic_store_explicit(&op->state, ICHOR_IO_STATE_PENDING, memory_order_release);
    ichor_io_op_retain(op);
    uint64_t bh = ichor_task_rt_spawn_blocking_internal(
        (uint64_t)(uintptr_t)w->rt,
        (uint64_t)(uintptr_t)ichor_io_blocking_file_fn,
        (uint64_t)(uintptr_t)op,
        0,
        NULL
    );
    if (!bh) {
        ichor_io_op_complete(op, -ENOMEM);
        ichor_io_op_release(op);
    } else {
        ichor_task_release((ichor_task_t*)(uintptr_t)bh);
    }
    return (uint64_t)(uintptr_t)op;
}

ICHOR_RT_API uint64_t ichor_task_rt_io_file_size_start(int64_t fd, uint64_t waker_h) {
    ichor_io_op_t* op = ichor_io_op_alloc(ICHOR_IO_OP_FILE_SIZE, waker_h);
    if (!op) return 0;
    if (fd < 0) {
        ichor_io_op_complete(op, -EBADF);
        return (uint64_t)(uintptr_t)op;
    }
    op->fd = (int)fd;
    ichor_worker_t* w = ichor_reactor_pick_worker();
    if (!w) {
        ichor_io_op_complete(op, -ENOSYS);
        return (uint64_t)(uintptr_t)op;
    }
    atomic_store_explicit(&op->state, ICHOR_IO_STATE_PENDING, memory_order_release);
    ichor_io_op_retain(op);
    uint64_t bh = ichor_task_rt_spawn_blocking_internal(
        (uint64_t)(uintptr_t)w->rt,
        (uint64_t)(uintptr_t)ichor_io_blocking_file_fn,
        (uint64_t)(uintptr_t)op,
        0,
        NULL
    );
    if (!bh) {
        ichor_io_op_complete(op, -ENOMEM);
        ichor_io_op_release(op);
    } else {
        ichor_task_release((ichor_task_t*)(uintptr_t)bh);
    }
    return (uint64_t)(uintptr_t)op;
}

ICHOR_RT_API uint64_t ichor_task_rt_io_file_read_start(int64_t fd, uint64_t buf_ptr, int64_t len, int64_t offset, uint64_t waker_h) {
    ichor_io_op_t* op = ichor_io_op_alloc(ICHOR_IO_OP_FILE_READ, waker_h);
    if (!op) return 0;
    if (fd < 0 || !buf_ptr || len < 0 || offset < 0) {
        ichor_io_op_complete(op, -EINVAL);
        return (uint64_t)(uintptr_t)op;
    }
    if (len == 0) {
        ichor_io_op_complete(op, 0);
        return (uint64_t)(uintptr_t)op;
    }
    op->fd = (int)fd;
    op->buf_ptr = buf_ptr;
    op->len = len;
    op->offset = offset;
    ichor_worker_t* w = ichor_reactor_pick_worker();
    if (!w) {
        ichor_io_op_complete(op, -ENOSYS);
        return (uint64_t)(uintptr_t)op;
    }
    if (w->reactor.backend == ICHOR_REACTOR_URING) {
        ichor_reactor_submit_op(w, op);
        return (uint64_t)(uintptr_t)op;
    }
    /* Fallback: dispatch file I/O to blocking thread pool so worker threads never stall */
    atomic_store_explicit(&op->state, ICHOR_IO_STATE_PENDING, memory_order_release);
    ichor_io_op_retain(op);
    uint64_t bh = ichor_task_rt_spawn_blocking_internal(
        (uint64_t)(uintptr_t)w->rt,
        (uint64_t)(uintptr_t)ichor_io_blocking_file_fn,
        (uint64_t)(uintptr_t)op,
        0,
        NULL
    );
    if (!bh) {
        ichor_io_op_complete(op, -ENOMEM);
        ichor_io_op_release(op);
    } else {
        ichor_task_release((ichor_task_t*)(uintptr_t)bh);
    }
    return (uint64_t)(uintptr_t)op;
}

ICHOR_RT_API uint64_t ichor_task_rt_io_file_write_start(int64_t fd, uint64_t buf_ptr, int64_t len, int64_t offset, uint64_t waker_h) {
    ichor_io_op_t* op = ichor_io_op_alloc(ICHOR_IO_OP_FILE_WRITE, waker_h);
    if (!op) return 0;
    if (fd < 0 || !buf_ptr || len < 0 || offset < 0) {
        ichor_io_op_complete(op, -EINVAL);
        return (uint64_t)(uintptr_t)op;
    }
    if (len == 0) {
        ichor_io_op_complete(op, 0);
        return (uint64_t)(uintptr_t)op;
    }
    op->fd = (int)fd;
    op->buf_ptr = buf_ptr;
    op->len = len;
    op->offset = offset;
    ichor_worker_t* w = ichor_reactor_pick_worker();
    if (!w) {
        ichor_io_op_complete(op, -ENOSYS);
        return (uint64_t)(uintptr_t)op;
    }
    if (w->reactor.backend == ICHOR_REACTOR_URING) {
        ichor_reactor_submit_op(w, op);
        return (uint64_t)(uintptr_t)op;
    }
    /* Fallback: dispatch file I/O to blocking thread pool so worker threads never stall */
    atomic_store_explicit(&op->state, ICHOR_IO_STATE_PENDING, memory_order_release);
    ichor_io_op_retain(op);
    uint64_t bh = ichor_task_rt_spawn_blocking_internal(
        (uint64_t)(uintptr_t)w->rt,
        (uint64_t)(uintptr_t)ichor_io_blocking_file_fn,
        (uint64_t)(uintptr_t)op,
        0,
        NULL
    );
    if (!bh) {
        ichor_io_op_complete(op, -ENOMEM);
        ichor_io_op_release(op);
    } else {
        ichor_task_release((ichor_task_t*)(uintptr_t)bh);
    }
    return (uint64_t)(uintptr_t)op;
}

ICHOR_RT_API int64_t ichor_task_rt_io_op_poll(uint64_t op_h, uint64_t out_res_ptr) {
    if (!op_h) return 1;
    ichor_io_op_t* op = (ichor_io_op_t*)(uintptr_t)op_h;
    int32_t st = atomic_load_explicit(&op->state, memory_order_acquire);
    if (st == ICHOR_IO_STATE_READY) {
        if (out_res_ptr) {
            atomic_store_explicit(&op->result_taken, 1, memory_order_release);
            *((int64_t*)(uintptr_t)out_res_ptr) = op->result;
        }
        return 1; /* Ready */
    }
    if (st == ICHOR_IO_STATE_CANCELLED) {
        if (out_res_ptr) {
            *((int64_t*)(uintptr_t)out_res_ptr) = -125;
        }
        return 2; /* Cancelled */
    }
    return 0; /* Pending */
}

ICHOR_RT_API int64_t ichor_task_rt_io_op_result(uint64_t op_h) {
    if (!op_h) return -EINVAL;
    ichor_io_op_t* op = (ichor_io_op_t*)(uintptr_t)op_h;
    int32_t st = atomic_load_explicit(&op->state, memory_order_acquire);
    if (st == ICHOR_IO_STATE_READY) {
        atomic_store_explicit(&op->result_taken, 1, memory_order_release);
        return op->result;
    }
    if (st == ICHOR_IO_STATE_CANCELLED) {
        return -125;
    }
    return -EAGAIN;
}

ICHOR_RT_API int64_t ichor_task_rt_io_op_set_waker(uint64_t op_h, uint64_t waker_h) {
    if (!op_h || !waker_h) return 0;
    ichor_io_op_t* op = (ichor_io_op_t*)(uintptr_t)op_h;
    uint64_t cur = atomic_load_explicit(&op->waker_h, memory_order_acquire);
    if (cur != 0) return 0;
    ichor_task_retain((ichor_task_t*)(uintptr_t)waker_h);
    uint64_t exp = 0;
    if (!atomic_compare_exchange_strong_explicit(
            &op->waker_h, &exp, waker_h,
            memory_order_seq_cst, memory_order_acquire)) {
        ichor_task_release((ichor_task_t*)(uintptr_t)waker_h);
        return 0;
    }
    int32_t st = atomic_load_explicit(&op->state, memory_order_seq_cst);
    if (st == ICHOR_IO_STATE_READY || st == ICHOR_IO_STATE_CANCELLED) {
        ichor_task_rt_waker_wake(waker_h);
    }
    return 1;
}

ICHOR_RT_API void ichor_task_rt_io_op_destroy_owned(uint64_t op_h, int64_t owned_fd, uint64_t owned_buf) {
    if (!op_h) {
        if (owned_fd >= 0) close((int)owned_fd);
        if (owned_buf != 0) free((void*)(uintptr_t)owned_buf);
        return;
    }
    ichor_io_op_t* op = (ichor_io_op_t*)(uintptr_t)op_h;
    if (owned_fd >= 0) {
        atomic_store_explicit(&op->owned_fd, (int32_t)owned_fd, memory_order_release);
    }
    if (owned_buf != 0) {
        uintptr_t prev_buf = atomic_exchange_explicit(&op->owned_buf, (uintptr_t)owned_buf, memory_order_acq_rel);
        if (prev_buf != 0 && prev_buf != (uintptr_t)owned_buf) {
            free((void*)prev_buf);
        }
    }
    int32_t st = atomic_load_explicit(&op->state, memory_order_acquire);
    if (st == ICHOR_IO_STATE_READY) {
        if ((op->op_kind == ICHOR_IO_OP_TCP_ACCEPT ||
             op->op_kind == ICHOR_IO_OP_TCP_CONNECT ||
             op->op_kind == ICHOR_IO_OP_FILE_OPEN) &&
            op->result >= 0 &&
            atomic_exchange_explicit(&op->result_taken, 1, memory_order_acq_rel) == 0) {
            close((int)op->result);
            op->result = -1;
        }
        ichor_io_op_release(op);
        return;
    }
    if (st == ICHOR_IO_STATE_CANCELLED) {
        ichor_io_op_release(op);
        return;
    }

    bool poll_self = false;
    ichor_reactor_t* self_reactor = NULL;
    int32_t exp = ICHOR_IO_STATE_PENDING;
    pthread_rwlock_rdlock(&ichor_g_reactor_lifecycle_lock);
    bool cancelled = atomic_compare_exchange_strong_explicit(
        &op->state, &exp, ICHOR_IO_STATE_CANCELLED,
        memory_order_seq_cst, memory_order_acquire);
    if (cancelled) {
        ichor_worker_t* w = atomic_load_explicit(&op->owner_worker, memory_order_seq_cst);
        if (w && w->reactor.backend != ICHOR_REACTOR_NONE) {
            ichor_reactor_t* r = &w->reactor;
#if defined(__linux__)
            if (r->backend == ICHOR_REACTOR_URING && op->op_kind != ICHOR_IO_OP_TIMER) {
                ichor_io_op_retain(op);
                pthread_mutex_lock(&r->mu);
                op->cancel_next = NULL;
                if (r->cancel_tail) {
                    r->cancel_tail->cancel_next = op;
                    r->cancel_tail = op;
                } else {
                    r->cancel_head = op;
                    r->cancel_tail = op;
                }
                atomic_store_explicit(&r->cancel_pending, 1u, memory_order_release);
                pthread_mutex_unlock(&r->mu);
            } else if (r->backend == ICHOR_REACTOR_EPOLL && op->op_kind != ICHOR_IO_OP_TIMER) {
                atomic_store_explicit(&r->epoll_cancel_pending, 1u, memory_order_release);
            }
#endif
            if (w != ichor_tls_worker) {
                ichor_worker_unpark(w);
            } else {
                poll_self = true;
                self_reactor = r;
            }
        }
    }
    pthread_rwlock_unlock(&ichor_g_reactor_lifecycle_lock);

    if (poll_self && self_reactor) {
        ichor_reactor_poll(self_reactor, 0);
    } else if (!cancelled && exp == ICHOR_IO_STATE_READY) {
        if ((op->op_kind == ICHOR_IO_OP_TCP_ACCEPT ||
             op->op_kind == ICHOR_IO_OP_TCP_CONNECT ||
             op->op_kind == ICHOR_IO_OP_FILE_OPEN) &&
            op->result >= 0 &&
            atomic_exchange_explicit(&op->result_taken, 1, memory_order_acq_rel) == 0) {
            close((int)op->result);
            op->result = -1;
        }
    }
    ichor_io_op_release(op);
}

ICHOR_RT_API void ichor_task_rt_io_op_destroy(uint64_t op_h) {
    ichor_task_rt_io_op_destroy_owned(op_h, -1, 0);
}
