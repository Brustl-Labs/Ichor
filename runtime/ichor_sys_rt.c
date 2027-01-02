#ifndef ICHOR_RT_API
#define ICHOR_RT_API static inline
#endif

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <stdatomic.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

#if defined(__linux__)
#include <linux/io_uring.h>
#include <linux/time_types.h>
#include <sys/epoll.h>
#include <sys/random.h>
#include <sys/syscall.h>
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
#include <sys/event.h>
#endif

ICHOR_RT_API int64_t ichor_sys_platform_id(void) {
#if defined(__linux__)
    return 1;
#elif defined(__APPLE__) || defined(__FreeBSD__)
    return 2;
#else
    return 0;
#endif
}

ICHOR_RT_API bool ichor_sys_uring_disabled_by_env(void) {
    const char* v = getenv("ICHOR_DISABLE_IO_URING");
    if (v != NULL && v[0] == '1' && v[1] == '\0') {
        return true;
    }
    return false;
}

ICHOR_RT_API int64_t ichor_sys_monotonic_ns(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        return 0;
    }
    return (int64_t)ts.tv_sec * 1000000000LL + (int64_t)ts.tv_nsec;
}

ICHOR_RT_API uint64_t ichor_sys_random_u64(void) {
    uint64_t val = 0;
#if defined(__linux__)
    size_t got = 0;
    uint8_t* ptr = (uint8_t*)&val;
    while (got < sizeof(val)) {
        ssize_t n = getrandom(ptr + got, sizeof(val) - got, 0);
        if (n > 0) {
            got += (size_t)n;
        } else if (n < 0 && errno == EINTR) {
            continue;
        } else {
            int fd = open("/dev/urandom", O_RDONLY);
            if (fd < 0) {
                __builtin_trap();
            }
            while (got < sizeof(val)) {
                ssize_t r = read(fd, ptr + got, sizeof(val) - got);
                if (r > 0) {
                    got += (size_t)r;
                } else if (r < 0 && errno == EINTR) {
                    continue;
                } else {
                    close(fd);
                    __builtin_trap();
                }
            }
            close(fd);
        }
    }
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
    arc4random_buf(&val, sizeof(val));
#else
    int fd = open("/dev/urandom", O_RDONLY);
    if (fd < 0) {
        __builtin_trap();
    }
    size_t got = 0;
    uint8_t* ptr = (uint8_t*)&val;
    while (got < sizeof(val)) {
        ssize_t r = read(fd, ptr + got, sizeof(val) - got);
        if (r > 0) {
            got += (size_t)r;
        } else if (r < 0 && errno == EINTR) {
            continue;
        } else {
            close(fd);
            __builtin_trap();
        }
    }
    close(fd);
#endif
    return val;
}

/* Fast DoS-resistant per-thread hash seed generator: seeds once per thread from
 * OS CSPRNG (getrandom / arc4random_buf), then advances a thread-local SplitMix64
 * state with zero syscalls and zero cross-thread atomic contention. */
static _Thread_local uint64_t ichor_tls_hash_seed_state = 0;
static _Thread_local uint8_t ichor_tls_hash_seed_init = 0;

ICHOR_RT_API uint64_t ichor_sys_hash_seed_u64(void) {
    if (!ichor_tls_hash_seed_init) {
        ichor_tls_hash_seed_state = ichor_sys_random_u64();
        ichor_tls_hash_seed_init = 1;
    }
    uint64_t z = (ichor_tls_hash_seed_state += 0x9e3779b97f4a7c15ULL);
    z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ULL;
    z = (z ^ (z >> 27)) * 0x94d049bb133111ebULL;
    return z ^ (z >> 31);
}

static inline bool ichor_sys_uring_direct_io_env(void) {
    const char* v = getenv("ICHOR_URING_DIRECT_IO");
    return (v != NULL && v[0] == '1' && v[1] == '\0');
}

static inline bool ichor_sys_uring_sqpoll_env(void) {
    const char* v = getenv("ICHOR_URING_SQPOLL");
    return (v != NULL && v[0] == '1' && v[1] == '\0');
}

ICHOR_RT_API int64_t ichor_sys_open_temp(void) {
    char tmpl[] = "/tmp/ichor_io_XXXXXX";
    int fd = mkstemp(tmpl);
    if (fd < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    unlink(tmpl);
#if defined(__linux__) && defined(O_DIRECT)
    if (ichor_sys_uring_direct_io_env()) {
        int fl = fcntl(fd, F_GETFL, 0);
        if (fl >= 0 && fcntl(fd, F_SETFL, fl | O_DIRECT) == 0) {
            void* probe = NULL;
            if (posix_memalign(&probe, 4096, 4096) == 0 && probe) {
                memset(probe, 0, 4096);
                ssize_t pw = pwrite(fd, probe, 4096, 0);
                free(probe);
                if (pw < 0 && errno == EINVAL) {
                    (void)fcntl(fd, F_SETFL, fl);
                } else {
                    (void)ftruncate(fd, 0);
                }
            }
        }
    }
#endif
    return (int64_t)fd;
}

ICHOR_RT_API int64_t ichor_sys_ftruncate(int64_t fd, int64_t size) {
    if (size < 0) {
        ichor_rt_set_last_errno(EINVAL);
        return -EINVAL;
    }
    if (ftruncate((int)fd, (off_t)size) < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_pread(int64_t fd, uint64_t buf_ptr, int64_t len, int64_t offset) {
    if (len < 0) return -EINVAL;
    if (len == 0) return 0;
    ssize_t n;
    do {
        if (offset < 0) {
            n = read((int)fd, (void*)(uintptr_t)buf_ptr, (size_t)len);
        } else {
            n = pread((int)fd, (void*)(uintptr_t)buf_ptr, (size_t)len, (off_t)offset);
        }
    } while (n < 0 && errno == EINTR);
    if (n < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return (int64_t)n;
}

ICHOR_RT_API int64_t ichor_sys_pwrite(int64_t fd, uint64_t buf_ptr, int64_t len, int64_t offset) {
    if (len < 0) return -EINVAL;
    if (len == 0) return 0;
    ssize_t n;
    do {
        if (offset < 0) {
            n = write((int)fd, (const void*)(uintptr_t)buf_ptr, (size_t)len);
        } else {
            n = pwrite((int)fd, (const void*)(uintptr_t)buf_ptr, (size_t)len, (off_t)offset);
        }
    } while (n < 0 && errno == EINTR);
    if (n < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return (int64_t)n;
}

ICHOR_RT_API int64_t ichor_sys_readv(int64_t fd, uint64_t iov_ptrs, uint64_t iov_lens, int64_t count, int64_t offset) {
    if (count <= 0 || count > 16) return -EINVAL;
    struct iovec iovs[16];
    const uint64_t* ptrs = (const uint64_t*)(uintptr_t)iov_ptrs;
    const int64_t* lens = (const int64_t*)(uintptr_t)iov_lens;
    for (int64_t i = 0; i < count; i++) {
        iovs[i].iov_base = (void*)(uintptr_t)ptrs[i];
        iovs[i].iov_len = (size_t)(lens[i] < 0 ? 0 : lens[i]);
    }
    ssize_t n;
    do {
        if (offset < 0) {
            n = readv((int)fd, iovs, (int)count);
        } else {
            n = preadv((int)fd, iovs, (int)count, (off_t)offset);
        }
    } while (n < 0 && errno == EINTR);
    if (n < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return (int64_t)n;
}

ICHOR_RT_API int64_t ichor_sys_writev(int64_t fd, uint64_t iov_ptrs, uint64_t iov_lens, int64_t count, int64_t offset) {
    if (count <= 0 || count > 16) return -EINVAL;
    struct iovec iovs[16];
    const uint64_t* ptrs = (const uint64_t*)(uintptr_t)iov_ptrs;
    const int64_t* lens = (const int64_t*)(uintptr_t)iov_lens;
    for (int64_t i = 0; i < count; i++) {
        iovs[i].iov_base = (void*)(uintptr_t)ptrs[i];
        iovs[i].iov_len = (size_t)(lens[i] < 0 ? 0 : lens[i]);
    }
    ssize_t n;
    do {
        if (offset < 0) {
            n = writev((int)fd, iovs, (int)count);
        } else {
            n = pwritev((int)fd, iovs, (int)count, (off_t)offset);
        }
    } while (n < 0 && errno == EINTR);
    if (n < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return (int64_t)n;
}

ICHOR_RT_API int64_t ichor_sys_pipe_create(uint64_t fds_out_ptr) {
    int fds[2];
    if (pipe(fds) < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    int64_t* out = (int64_t*)(uintptr_t)fds_out_ptr;
    out[0] = (int64_t)fds[0];
    out[1] = (int64_t)fds[1];
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_socketpair_create(uint64_t fds_out_ptr, bool nonblock) {
    int fds[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, fds) < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    if (nonblock) {
        for (int i = 0; i < 2; i++) {
            int fl = fcntl(fds[i], F_GETFL, 0);
            if (fl >= 0) fcntl(fds[i], F_SETFL, fl | O_NONBLOCK);
        }
    }
    int64_t* out = (int64_t*)(uintptr_t)fds_out_ptr;
    out[0] = (int64_t)fds[0];
    out[1] = (int64_t)fds[1];
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_splice(int64_t fd_in, int64_t off_in, int64_t fd_out, int64_t off_out, int64_t len, int64_t flags) {
    if (len < 0) return -EINVAL;
    if (len == 0) return 0;
#if defined(__linux__)
    loff_t oin = (loff_t)off_in;
    loff_t oout = (loff_t)off_out;
    loff_t* pin = (off_in >= 0) ? &oin : NULL;
    loff_t* pout = (off_out >= 0) ? &oout : NULL;
    unsigned int sflags = (unsigned int)flags;
    ssize_t n;
    do {
        n = splice((int)fd_in, pin, (int)fd_out, pout, (size_t)len, sflags);
    } while (n < 0 && errno == EINTR);
#if defined(O_DIRECT)
    if (n < 0 && errno == EINVAL && ichor_sys_uring_direct_io_env()) {
        int fl_in = fcntl((int)fd_in, F_GETFL, 0);
        int fl_out = fcntl((int)fd_out, F_GETFL, 0);
        if ((fl_in >= 0 && (fl_in & O_DIRECT)) || (fl_out >= 0 && (fl_out & O_DIRECT))) {
            if (fl_in >= 0 && (fl_in & O_DIRECT)) (void)fcntl((int)fd_in, F_SETFL, fl_in & ~O_DIRECT);
            if (fl_out >= 0 && (fl_out & O_DIRECT)) (void)fcntl((int)fd_out, F_SETFL, fl_out & ~O_DIRECT);
            do {
                n = splice((int)fd_in, pin, (int)fd_out, pout, (size_t)len, sflags);
            } while (n < 0 && errno == EINTR);
        }
    }
#endif
    if (n < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return (int64_t)n;
#else
    (void)flags;
    uint8_t tmp[16384];
    size_t chunk = (size_t)len < sizeof(tmp) ? (size_t)len : sizeof(tmp);
    int64_t r = ichor_sys_pread(fd_in, (uint64_t)(uintptr_t)tmp, (int64_t)chunk, off_in);
    if (r <= 0) return r;
    return ichor_sys_pwrite(fd_out, (uint64_t)(uintptr_t)tmp, r, off_out);
#endif
}

ICHOR_RT_API uint64_t ichor_sys_mmap_ro(int64_t fd, int64_t len, int64_t offset) {
    if (fd < 0 || len <= 0 || offset < 0) {
        ichor_rt_set_last_errno(EINVAL);
        return 0;
    }
    void* addr = mmap(NULL, (size_t)len, PROT_READ, MAP_PRIVATE, (int)fd, (off_t)offset);
    if (addr == MAP_FAILED) {
        ichor_rt_set_last_errno(errno);
        return 0;
    }
    return (uint64_t)(uintptr_t)addr;
}

ICHOR_RT_API int64_t ichor_sys_munmap(uint64_t addr, int64_t len) {
    if (addr == 0 || len <= 0) return 0;
    if (munmap((void*)(uintptr_t)addr, (size_t)len) < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return 0;
}

/* ======================== Minimal Loopback TCP Socket Helpers ======================== */
ICHOR_RT_API int64_t ichor_sys_tcp_socket_create(bool nonblock) {
    int flags = SOCK_STREAM;
#if defined(SOCK_CLOEXEC)
    flags |= SOCK_CLOEXEC;
#endif
#if defined(SOCK_NONBLOCK)
    if (nonblock) flags |= SOCK_NONBLOCK;
#endif
    int fd = socket(AF_INET, flags, 0);
    if (fd < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
#if !defined(SOCK_NONBLOCK)
    if (nonblock) {
        int cur = fcntl(fd, F_GETFL, 0);
        if (cur >= 0) fcntl(fd, F_SETFL, cur | O_NONBLOCK);
    }
#endif
    return (int64_t)fd;
}

ICHOR_RT_API int64_t ichor_sys_tcp_listen_loopback(int64_t port) {
    int64_t fd = ichor_sys_tcp_socket_create(false);
    if (fd < 0) return fd;
    int one = 1;
    setsockopt((int)fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));
    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = htons((uint16_t)(port > 0 ? port : 0));
    if (bind((int)fd, (struct sockaddr*)&addr, sizeof(addr)) < 0) {
        int e = errno;
        close((int)fd);
        ichor_rt_set_last_errno(e);
        return -e;
    }
    if (listen((int)fd, 128) < 0) {
        int e = errno;
        close((int)fd);
        ichor_rt_set_last_errno(e);
        return -e;
    }
    return fd;
}

ICHOR_RT_API int64_t ichor_sys_tcp_local_port(int64_t fd) {
    struct sockaddr_in addr;
    socklen_t len = sizeof(addr);
    memset(&addr, 0, sizeof(addr));
    if (getsockname((int)fd, (struct sockaddr*)&addr, &len) < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return (int64_t)ntohs(addr.sin_port);
}

ICHOR_RT_API int64_t ichor_sys_sockaddr_ipv4_loopback(uint64_t out_buf, int64_t port) {
    if (out_buf == 0 || port < 0 || port > 65535) return -EINVAL;
    struct sockaddr_in* addr = (struct sockaddr_in*)(uintptr_t)out_buf;
    memset(addr, 0, sizeof(*addr));
    addr->sin_family = AF_INET;
    addr->sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr->sin_port = htons((uint16_t)port);
    return (int64_t)sizeof(struct sockaddr_in);
}

/* ======================== Linux io_uring Runtime ======================== */
#if defined(__linux__) && defined(__NR_io_uring_setup)

#ifndef IORING_SETUP_SQPOLL
#define IORING_SETUP_SQPOLL (1U << 1)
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
#ifndef IORING_SQ_NEED_WAKEUP
#define IORING_SQ_NEED_WAKEUP (1U << 0)
#endif
#ifndef IORING_SQ_TASKRUN
#define IORING_SQ_TASKRUN (1U << 2)
#endif
#ifndef IORING_CQE_F_MORE
#define IORING_CQE_F_MORE (1U << 1)
#endif
#ifndef IORING_ENTER_SQ_WAKEUP
#define IORING_ENTER_SQ_WAKEUP (1U << 1)
#endif
#ifndef IORING_ACCEPT_MULTISHOT
#define IORING_ACCEPT_MULTISHOT (1U << 0)
#endif
#ifndef IORING_RECV_MULTISHOT
#define IORING_RECV_MULTISHOT (1U << 1)
#endif
#ifndef IOSQE_FIXED_FILE
#define IOSQE_FIXED_FILE (1U << 0)
#endif
#ifndef IOSQE_BUFFER_SELECT
#define IOSQE_BUFFER_SELECT (1U << 5)
#endif

typedef struct ichor_uring_ctx {
    int ring_fd;
    void* sq_ring_ptr;
    size_t sq_ring_sz;
    void* cq_ring_ptr;
    size_t cq_ring_sz;
    struct io_uring_sqe* sqes;
    size_t sqes_sz;
    bool single_mmap;
    bool is_sqpoll;
    uint32_t setup_flags;
    uint32_t features;
    uint32_t sq_entries;
    uint32_t sq_mask_cached;
    uint32_t sq_tail_cached;
    uint32_t sq_head_cached;
    uint8_t next_sqe_flags;

    _Atomic uint32_t* sq_head;
    _Atomic uint32_t* sq_tail;
    _Atomic uint32_t* sq_flags;
    uint32_t* sq_ring_mask;
    uint32_t* sq_ring_entries;
    uint32_t* sq_array;

    _Atomic uint32_t* cq_head;
    _Atomic uint32_t* cq_tail;
    uint32_t* cq_ring_mask;
    uint32_t* cq_ring_entries;
    struct io_uring_cqe* cqes;

    uint32_t pending_sqes;
    struct iovec* iov_pool;
    uint32_t iov_pool_cap;
    uint32_t iov_pool_in_use;
    uint8_t* iov_slot_used;
    uint64_t* iov_slot_user_data;

    struct __kernel_timespec* ts_pool;
    uint32_t ts_pool_cap;
    uint32_t ts_pool_in_use;
    uint8_t* ts_slot_used;
    uint64_t* ts_slot_user_data;
} ichor_uring_ctx;

static inline void ichor_uring_free_pools(ichor_uring_ctx* ctx) {
    free(ctx->iov_pool);
    free(ctx->iov_slot_used);
    free(ctx->iov_slot_user_data);
    free(ctx->ts_pool);
    free(ctx->ts_slot_used);
    free(ctx->ts_slot_user_data);
    ctx->iov_pool = NULL;
    ctx->iov_slot_used = NULL;
    ctx->iov_slot_user_data = NULL;
    ctx->ts_pool = NULL;
    ctx->ts_slot_used = NULL;
    ctx->ts_slot_user_data = NULL;
}

static inline int32_t ichor_uring_alloc_slot(
    uint8_t* used,
    uint64_t* owners,
    uint32_t cap,
    uint32_t* in_use,
    uint64_t user_data
) {
    if (*in_use >= cap) return -1;
    for (uint32_t i = 0; i < cap; i++) {
        if (!used[i]) {
            used[i] = 1;
            owners[i] = user_data;
            *in_use += 1;
            return (int32_t)i;
        }
    }
    return -1;
}

static inline void ichor_uring_release_aux_slot(
    ichor_uring_ctx* ctx,
    uint64_t user_data,
    uint32_t cqe_flags
) {
    if ((cqe_flags & IORING_CQE_F_MORE) != 0) {
        return;
    }
    if (ctx->iov_pool_in_use > 0) {
        for (uint32_t i = 0; i < ctx->iov_pool_cap; i++) {
            if (ctx->iov_slot_used[i] && ctx->iov_slot_user_data[i] == user_data) {
                ctx->iov_slot_used[i] = 0;
                ctx->iov_slot_user_data[i] = 0;
                ctx->iov_pool_in_use -= 1;
                return;
            }
        }
    }
    if (ctx->ts_pool_in_use > 0) {
        for (uint32_t i = 0; i < ctx->ts_pool_cap; i++) {
            if (ctx->ts_slot_used[i] && ctx->ts_slot_user_data[i] == user_data) {
                ctx->ts_slot_used[i] = 0;
                ctx->ts_slot_user_data[i] = 0;
                ctx->ts_pool_in_use -= 1;
                return;
            }
        }
    }
}

static inline int64_t ichor_uring_flush_taskrun(ichor_uring_ctx* ctx) {
    if ((atomic_load_explicit(ctx->sq_flags, memory_order_acquire) & IORING_SQ_TASKRUN) == 0) {
        return 0;
    }
    long r;
    do {
        r = syscall(__NR_io_uring_enter, ctx->ring_fd, 0, 0, IORING_ENTER_GETEVENTS, NULL, 0);
    } while (r < 0 && errno == EINTR);
    if (r < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return 0;
}

typedef struct ichor_uring_pbuf_ring {
    struct io_uring_buf_ring* br;
    size_t alloc_sz;
    uint32_t ring_entries;
    uint32_t mask;
    uint16_t bgid;
    uint16_t tail;
} ichor_uring_pbuf_ring;

ICHOR_RT_API bool ichor_sys_uring_probe(void) {
    if (ichor_sys_uring_disabled_by_env()) return false;
    struct io_uring_params p;
    memset(&p, 0, sizeof(p));
    long fd = syscall(__NR_io_uring_setup, 4, &p);
    if (fd < 0) {
        return false;
    }
    close((int)fd);
    return true;
}

ICHOR_RT_API uint64_t ichor_sys_uring_create_with_config(int64_t entries, int64_t config_flags, int64_t sq_thread_idle_ms) {
    if (entries <= 0) entries = 64;
    if (entries > 4096) entries = 4096;
    struct io_uring_params p;
    long fd = -1;

    bool explicit_sqpoll = (config_flags & 1) != 0;
    bool env_sqpoll = (!explicit_sqpoll) && ichor_sys_uring_sqpoll_env();

    if (explicit_sqpoll || env_sqpoll) {
        /* SQPOLL mode: try SQPOLL | SINGLE_ISSUER first, fall back to SQPOLL on EINVAL */
        uint32_t idle = (sq_thread_idle_ms > 0) ? (uint32_t)sq_thread_idle_ms : 1000U;
        uint32_t candidates[2] = {
            IORING_SETUP_SQPOLL | IORING_SETUP_SINGLE_ISSUER,
            IORING_SETUP_SQPOLL
        };
        for (int ci = 0; ci < 2; ci++) {
            memset(&p, 0, sizeof(p));
            p.flags = candidates[ci];
            p.sq_thread_idle = idle;
            fd = syscall(__NR_io_uring_setup, (unsigned)entries, &p);
            if (fd >= 0) break;
            if (errno != EINVAL) break;
        }
    }
    if (fd < 0 && !explicit_sqpoll) {
        /* Default unprivileged high-throughput path: probe modern flags with graceful EINVAL fallback.
         * Always pair COOP_TASKRUN / DEFER_TASKRUN with TASKRUN_FLAG so IORING_SQ_TASKRUN is reliable. */
        uint32_t candidates[4] = {
            IORING_SETUP_SINGLE_ISSUER | IORING_SETUP_COOP_TASKRUN | IORING_SETUP_DEFER_TASKRUN | IORING_SETUP_TASKRUN_FLAG,
            IORING_SETUP_SINGLE_ISSUER | IORING_SETUP_COOP_TASKRUN | IORING_SETUP_TASKRUN_FLAG,
            IORING_SETUP_COOP_TASKRUN | IORING_SETUP_TASKRUN_FLAG,
            0U
        };
        for (int ci = 0; ci < 4; ci++) {
            memset(&p, 0, sizeof(p));
            p.flags = candidates[ci];
            fd = syscall(__NR_io_uring_setup, (unsigned)entries, &p);
            if (fd >= 0) break;
            if (errno != EINVAL) break;
        }
    }

    if (fd < 0) {
        ichor_rt_set_last_errno(errno);
        return 0;
    }

    ichor_uring_ctx* ctx = (ichor_uring_ctx*)calloc(1, sizeof(ichor_uring_ctx));
    if (!ctx) {
        close((int)fd);
        ichor_rt_set_last_errno(ENOMEM);
        return 0;
    }
    ctx->ring_fd = (int)fd;
    ctx->setup_flags = p.flags;
    ctx->features = p.features;
    ctx->sq_entries = p.sq_entries;
    ctx->is_sqpoll = (p.flags & IORING_SETUP_SQPOLL) != 0;

    ctx->iov_pool_cap = p.sq_entries;
    ctx->ts_pool_cap = p.sq_entries;
    ctx->iov_pool = (struct iovec*)calloc((size_t)p.sq_entries * 16, sizeof(struct iovec));
    ctx->iov_slot_used = (uint8_t*)calloc((size_t)p.sq_entries, sizeof(uint8_t));
    ctx->iov_slot_user_data = (uint64_t*)calloc((size_t)p.sq_entries, sizeof(uint64_t));
    ctx->ts_pool = (struct __kernel_timespec*)calloc((size_t)p.sq_entries, sizeof(struct __kernel_timespec));
    ctx->ts_slot_used = (uint8_t*)calloc((size_t)p.sq_entries, sizeof(uint8_t));
    ctx->ts_slot_user_data = (uint64_t*)calloc((size_t)p.sq_entries, sizeof(uint64_t));
    if (!ctx->iov_pool || !ctx->iov_slot_used || !ctx->iov_slot_user_data ||
        !ctx->ts_pool || !ctx->ts_slot_used || !ctx->ts_slot_user_data) {
        ichor_uring_free_pools(ctx);
        close(ctx->ring_fd);
        free(ctx);
        ichor_rt_set_last_errno(ENOMEM);
        return 0;
    }

    ctx->sq_ring_sz = p.sq_off.array + p.sq_entries * sizeof(uint32_t);
    ctx->cq_ring_sz = p.cq_off.cqes + p.cq_entries * sizeof(struct io_uring_cqe);
    ctx->single_mmap = (p.features & IORING_FEAT_SINGLE_MMAP) != 0;
    if (ctx->single_mmap) {
        if (ctx->cq_ring_sz > ctx->sq_ring_sz) ctx->sq_ring_sz = ctx->cq_ring_sz;
        ctx->cq_ring_sz = ctx->sq_ring_sz;
    }
    ctx->sq_ring_ptr = mmap(NULL, ctx->sq_ring_sz, PROT_READ | PROT_WRITE,
                            MAP_SHARED | MAP_POPULATE, ctx->ring_fd, IORING_OFF_SQ_RING);
    if (ctx->sq_ring_ptr == MAP_FAILED) {
        ichor_rt_set_last_errno(errno);
        ichor_uring_free_pools(ctx);
        close(ctx->ring_fd);
        free(ctx);
        return 0;
    }
    if (ctx->single_mmap) {
        ctx->cq_ring_ptr = ctx->sq_ring_ptr;
    } else {
        ctx->cq_ring_ptr = mmap(NULL, ctx->cq_ring_sz, PROT_READ | PROT_WRITE,
                                MAP_SHARED | MAP_POPULATE, ctx->ring_fd, IORING_OFF_CQ_RING);
        if (ctx->cq_ring_ptr == MAP_FAILED) {
            ichor_rt_set_last_errno(errno);
            munmap(ctx->sq_ring_ptr, ctx->sq_ring_sz);
            ichor_uring_free_pools(ctx);
            close(ctx->ring_fd);
            free(ctx);
            return 0;
        }
    }
    ctx->sqes_sz = p.sq_entries * sizeof(struct io_uring_sqe);
    ctx->sqes = (struct io_uring_sqe*)mmap(NULL, ctx->sqes_sz, PROT_READ | PROT_WRITE,
                                           MAP_SHARED | MAP_POPULATE, ctx->ring_fd, IORING_OFF_SQES);
    if (ctx->sqes == MAP_FAILED) {
        ichor_rt_set_last_errno(errno);
        if (!ctx->single_mmap) munmap(ctx->cq_ring_ptr, ctx->cq_ring_sz);
        munmap(ctx->sq_ring_ptr, ctx->sq_ring_sz);
        ichor_uring_free_pools(ctx);
        close(ctx->ring_fd);
        free(ctx);
        return 0;
    }
    uint8_t* sq_base = (uint8_t*)ctx->sq_ring_ptr;
    uint8_t* cq_base = (uint8_t*)ctx->cq_ring_ptr;
    ctx->sq_head = (_Atomic uint32_t*)(sq_base + p.sq_off.head);
    ctx->sq_tail = (_Atomic uint32_t*)(sq_base + p.sq_off.tail);
    ctx->sq_flags = (_Atomic uint32_t*)(sq_base + p.sq_off.flags);
    ctx->sq_ring_mask = (uint32_t*)(sq_base + p.sq_off.ring_mask);
    ctx->sq_ring_entries = (uint32_t*)(sq_base + p.sq_off.ring_entries);
    ctx->sq_array = (uint32_t*)(sq_base + p.sq_off.array);

    ctx->cq_head = (_Atomic uint32_t*)(cq_base + p.cq_off.head);
    ctx->cq_tail = (_Atomic uint32_t*)(cq_base + p.cq_off.tail);
    ctx->cq_ring_mask = (uint32_t*)(cq_base + p.cq_off.ring_mask);
    ctx->cq_ring_entries = (uint32_t*)(cq_base + p.cq_off.ring_entries);
    ctx->cqes = (struct io_uring_cqe*)(cq_base + p.cq_off.cqes);
    ctx->sq_mask_cached = *ctx->sq_ring_mask;
    ctx->sq_tail_cached = atomic_load_explicit(ctx->sq_tail, memory_order_relaxed);
    ctx->sq_head_cached = atomic_load_explicit(ctx->sq_head, memory_order_acquire);
    for (uint32_t i = 0; i < p.sq_entries; ++i) {
        ctx->sq_array[i] = i;
    }
    return (uint64_t)(uintptr_t)ctx;
}

ICHOR_RT_API uint64_t ichor_sys_uring_create(int64_t entries) {
    return ichor_sys_uring_create_with_config(entries, 0, 0);
}

ICHOR_RT_API int64_t ichor_sys_uring_setup_flags(uint64_t ring) {
    if (ring == 0) return 0;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    return (int64_t)ctx->setup_flags;
}

ICHOR_RT_API int64_t ichor_sys_uring_sq_entries(uint64_t ring) {
    if (ring == 0) return 0;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    return (int64_t)ctx->sq_entries;
}

ICHOR_RT_API int64_t ichor_sys_uring_set_next_sqe_flags(uint64_t ring, int64_t sqe_flags) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    ctx->next_sqe_flags = (uint8_t)sqe_flags;
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_destroy(uint64_t ring) {
    if (ring == 0) return 0;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    if (ctx->sqes) munmap(ctx->sqes, ctx->sqes_sz);
    if (!ctx->single_mmap && ctx->cq_ring_ptr) munmap(ctx->cq_ring_ptr, ctx->cq_ring_sz);
    if (ctx->sq_ring_ptr) munmap(ctx->sq_ring_ptr, ctx->sq_ring_sz);
    if (ctx->ring_fd >= 0) close(ctx->ring_fd);
    ichor_uring_free_pools(ctx);
    free(ctx);
    return 0;
}

static inline struct io_uring_sqe* ichor_uring_next_sqe(ichor_uring_ctx* ctx, uint32_t* out_tail, uint32_t* out_idx) {
    uint32_t tail = ctx->sq_tail_cached;
    if (tail - ctx->sq_head_cached >= ctx->sq_entries) {
        ctx->sq_head_cached = atomic_load_explicit(ctx->sq_head, memory_order_acquire);
        if (tail - ctx->sq_head_cached >= ctx->sq_entries) {
            ctx->next_sqe_flags = 0;
            return NULL;
        }
    }
    uint32_t idx = tail & ctx->sq_mask_cached;
    struct io_uring_sqe* sqe = &ctx->sqes[idx];
    memset(sqe, 0, sizeof(*sqe));
    sqe->flags = ctx->next_sqe_flags;
    ctx->next_sqe_flags = 0;
    *out_tail = tail + 1;
    if (out_idx) *out_idx = idx;
    return sqe;
}

static inline void ichor_uring_commit_sqe(ichor_uring_ctx* ctx, uint32_t new_tail) {
    ctx->sq_tail_cached = new_tail;
    ctx->pending_sqes += 1;
}

ICHOR_RT_API int64_t ichor_sys_uring_register_buffers(uint64_t ring, uint64_t ptrs_arr, uint64_t lens_arr, int64_t count) {
    if (ring == 0 || count <= 0 || count > 64) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    struct iovec iovs[64];
    const uint64_t* ptrs = (const uint64_t*)(uintptr_t)ptrs_arr;
    const int64_t* lens = (const int64_t*)(uintptr_t)lens_arr;
    for (int64_t i = 0; i < count; i++) {
        iovs[i].iov_base = (void*)(uintptr_t)ptrs[i];
        iovs[i].iov_len = (size_t)(lens[i] < 0 ? 0 : lens[i]);
    }
    long r = syscall(__NR_io_uring_register, ctx->ring_fd, IORING_REGISTER_BUFFERS, iovs, (unsigned)count);
    if (r < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_unregister_buffers(uint64_t ring) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    long r = syscall(__NR_io_uring_register, ctx->ring_fd, IORING_UNREGISTER_BUFFERS, NULL, 0);
    if (r < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_register_files(uint64_t ring, uint64_t fds_arr, int64_t count) {
    if (ring == 0 || fds_arr == 0 || count <= 0 || count > 65536) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    int32_t stack_fds[64];
    int32_t* fds32 = (count <= 64) ? stack_fds : (int32_t*)malloc((size_t)count * sizeof(int32_t));
    if (!fds32) return -ENOMEM;
    const int64_t* fds64 = (const int64_t*)(uintptr_t)fds_arr;
    for (int64_t i = 0; i < count; i++) {
        fds32[i] = (int32_t)fds64[i];
    }
    long r = syscall(__NR_io_uring_register, ctx->ring_fd, IORING_REGISTER_FILES, fds32, (unsigned)count);
    int saved_err = (r < 0) ? errno : 0;
    if (fds32 != stack_fds) free(fds32);
    if (r < 0) {
        ichor_rt_set_last_errno(saved_err);
        return -saved_err;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_unregister_files(uint64_t ring) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    long r = syscall(__NR_io_uring_register, ctx->ring_fd, IORING_UNREGISTER_FILES, NULL, 0);
    if (r < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_register_files_update(uint64_t ring, int64_t offset, uint64_t fds_arr, int64_t count) {
    if (ring == 0 || fds_arr == 0 || offset < 0 || count <= 0 || count > 65536) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    int32_t stack_fds[64];
    int32_t* fds32 = (count <= 64) ? stack_fds : (int32_t*)malloc((size_t)count * sizeof(int32_t));
    if (!fds32) return -ENOMEM;
    const int64_t* fds64 = (const int64_t*)(uintptr_t)fds_arr;
    for (int64_t i = 0; i < count; i++) {
        fds32[i] = (int32_t)fds64[i];
    }
    struct io_uring_files_update up;
    memset(&up, 0, sizeof(up));
    up.offset = (uint32_t)offset;
    up.fds = (uint64_t)(uintptr_t)fds32;
    long r = syscall(__NR_io_uring_register, ctx->ring_fd, IORING_REGISTER_FILES_UPDATE, &up, (unsigned)count);
    int saved_err = (r < 0) ? errno : 0;
    if (fds32 != stack_fds) free(fds32);
    if (r < 0) {
        ichor_rt_set_last_errno(saved_err);
        return -saved_err;
    }
    return (int64_t)r;
}

ICHOR_RT_API uint64_t ichor_sys_uring_pbuf_ring_create(uint64_t ring, int64_t ring_entries, int64_t bgid) {
    if (ring == 0 || ring_entries <= 0 || ring_entries > 32768 || (ring_entries & (ring_entries - 1)) != 0 || bgid < 0 || bgid > 65535) {
        ichor_rt_set_last_errno(EINVAL);
        return 0;
    }
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    size_t sz = (size_t)ring_entries * sizeof(struct io_uring_buf);
    if (sz < 4096) sz = 4096;
    void* mem = NULL;
    if (posix_memalign(&mem, 4096, sz) != 0 || !mem) {
        ichor_rt_set_last_errno(ENOMEM);
        return 0;
    }
    memset(mem, 0, sz);
    struct io_uring_buf_reg reg;
    memset(&reg, 0, sizeof(reg));
    reg.ring_addr = (uint64_t)(uintptr_t)mem;
    reg.ring_entries = (uint32_t)ring_entries;
    reg.bgid = (uint16_t)bgid;
    long r = syscall(__NR_io_uring_register, ctx->ring_fd, IORING_REGISTER_PBUF_RING, &reg, 1);
    if (r < 0) {
        ichor_rt_set_last_errno(errno);
        free(mem);
        return 0;
    }
    ichor_uring_pbuf_ring* pbr = (ichor_uring_pbuf_ring*)calloc(1, sizeof(ichor_uring_pbuf_ring));
    if (!pbr) {
        syscall(__NR_io_uring_register, ctx->ring_fd, IORING_UNREGISTER_PBUF_RING, &reg, 1);
        free(mem);
        ichor_rt_set_last_errno(ENOMEM);
        return 0;
    }
    pbr->br = (struct io_uring_buf_ring*)mem;
    pbr->alloc_sz = sz;
    pbr->ring_entries = (uint32_t)ring_entries;
    pbr->mask = (uint32_t)(ring_entries - 1);
    pbr->bgid = (uint16_t)bgid;
    pbr->tail = 0;
    return (uint64_t)(uintptr_t)pbr;
}

ICHOR_RT_API int64_t ichor_sys_uring_pbuf_ring_add(uint64_t pbuf_ring, uint64_t addr, int64_t len, int64_t bid) {
    if (pbuf_ring == 0 || len < 0 || len > (int64_t)UINT32_MAX || bid < 0 || bid > 65535) return -EINVAL;
    ichor_uring_pbuf_ring* pbr = (ichor_uring_pbuf_ring*)(uintptr_t)pbuf_ring;
    struct io_uring_buf* b = &pbr->br->bufs[pbr->tail & pbr->mask];
    b->addr = addr;
    b->len = (uint32_t)len;
    b->bid = (uint16_t)bid;
    b->resv = 0;
    pbr->tail = (uint16_t)(pbr->tail + 1);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_pbuf_ring_advance(uint64_t pbuf_ring) {
    if (pbuf_ring == 0) return -EINVAL;
    ichor_uring_pbuf_ring* pbr = (ichor_uring_pbuf_ring*)(uintptr_t)pbuf_ring;
    atomic_store_explicit((_Atomic uint16_t*)&pbr->br->tail, pbr->tail, memory_order_release);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_pbuf_ring_destroy(uint64_t ring, uint64_t pbuf_ring) {
    if (pbuf_ring == 0) return 0;
    ichor_uring_pbuf_ring* pbr = (ichor_uring_pbuf_ring*)(uintptr_t)pbuf_ring;
    int64_t rc = 0;
    if (ring != 0) {
        ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
        struct io_uring_buf_reg reg;
        memset(&reg, 0, sizeof(reg));
        reg.bgid = pbr->bgid;
        long r = syscall(__NR_io_uring_register, ctx->ring_fd, IORING_UNREGISTER_PBUF_RING, &reg, 1);
        if (r < 0) {
            ichor_rt_set_last_errno(errno);
            rc = -errno;
        }
    }
    free(pbr->br);
    free(pbr);
    return rc;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_nop(uint64_t ring, uint64_t user_data) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_NOP;
    sqe->fd = -1;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_read(uint64_t ring, int64_t fd, uint64_t buf_ptr, int64_t len, int64_t offset, uint64_t user_data) {
    if (ring == 0 || len < 0 || len > (int64_t)UINT32_MAX) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_READ;
    sqe->fd = (int32_t)fd;
    sqe->addr = buf_ptr;
    sqe->len = (uint32_t)len;
    sqe->off = (offset < 0) ? (uint64_t)-1 : (uint64_t)offset;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_write(uint64_t ring, int64_t fd, uint64_t buf_ptr, int64_t len, int64_t offset, uint64_t user_data) {
    if (ring == 0 || len < 0 || len > (int64_t)UINT32_MAX) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_WRITE;
    sqe->fd = (int32_t)fd;
    sqe->addr = buf_ptr;
    sqe->len = (uint32_t)len;
    sqe->off = (offset < 0) ? (uint64_t)-1 : (uint64_t)offset;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_readv(uint64_t ring, int64_t fd, uint64_t ptrs_arr, uint64_t lens_arr, int64_t count, int64_t offset, uint64_t user_data) {
    if (ring == 0 || count <= 0 || count > 16) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    if (ctx->iov_pool_in_use >= ctx->iov_pool_cap) {
        ctx->next_sqe_flags = 0;
        return -EAGAIN;
    }
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    int32_t slot = ichor_uring_alloc_slot(
        ctx->iov_slot_used, ctx->iov_slot_user_data,
        ctx->iov_pool_cap, &ctx->iov_pool_in_use, user_data);
    if (slot < 0) return -EAGAIN;
    struct iovec* slot_iovs = &ctx->iov_pool[(size_t)slot * 16];
    const uint64_t* ptrs = (const uint64_t*)(uintptr_t)ptrs_arr;
    const int64_t* lens = (const int64_t*)(uintptr_t)lens_arr;
    for (int64_t i = 0; i < count; i++) {
        slot_iovs[i].iov_base = (void*)(uintptr_t)ptrs[i];
        slot_iovs[i].iov_len = (size_t)(lens[i] < 0 ? 0 : lens[i]);
    }
    sqe->opcode = IORING_OP_READV;
    sqe->fd = (int32_t)fd;
    sqe->addr = (uint64_t)(uintptr_t)slot_iovs;
    sqe->len = (uint32_t)count;
    sqe->off = (offset < 0) ? (uint64_t)-1 : (uint64_t)offset;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_writev(uint64_t ring, int64_t fd, uint64_t ptrs_arr, uint64_t lens_arr, int64_t count, int64_t offset, uint64_t user_data) {
    if (ring == 0 || count <= 0 || count > 16) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    if (ctx->iov_pool_in_use >= ctx->iov_pool_cap) {
        ctx->next_sqe_flags = 0;
        return -EAGAIN;
    }
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    int32_t slot = ichor_uring_alloc_slot(
        ctx->iov_slot_used, ctx->iov_slot_user_data,
        ctx->iov_pool_cap, &ctx->iov_pool_in_use, user_data);
    if (slot < 0) return -EAGAIN;
    struct iovec* slot_iovs = &ctx->iov_pool[(size_t)slot * 16];
    const uint64_t* ptrs = (const uint64_t*)(uintptr_t)ptrs_arr;
    const int64_t* lens = (const int64_t*)(uintptr_t)lens_arr;
    for (int64_t i = 0; i < count; i++) {
        slot_iovs[i].iov_base = (void*)(uintptr_t)ptrs[i];
        slot_iovs[i].iov_len = (size_t)(lens[i] < 0 ? 0 : lens[i]);
    }
    sqe->opcode = IORING_OP_WRITEV;
    sqe->fd = (int32_t)fd;
    sqe->addr = (uint64_t)(uintptr_t)slot_iovs;
    sqe->len = (uint32_t)count;
    sqe->off = (offset < 0) ? (uint64_t)-1 : (uint64_t)offset;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_read_fixed(uint64_t ring, int64_t fd, uint64_t buf_ptr, int64_t len, int64_t offset, int64_t buf_index, uint64_t user_data) {
    if (ring == 0 || len < 0 || len > (int64_t)UINT32_MAX || buf_index < 0 || buf_index > 65535) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_READ_FIXED;
    sqe->fd = (int32_t)fd;
    sqe->addr = buf_ptr;
    sqe->len = (uint32_t)len;
    sqe->off = (offset < 0) ? (uint64_t)-1 : (uint64_t)offset;
    sqe->buf_index = (uint16_t)buf_index;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_write_fixed(uint64_t ring, int64_t fd, uint64_t buf_ptr, int64_t len, int64_t offset, int64_t buf_index, uint64_t user_data) {
    if (ring == 0 || len < 0 || len > (int64_t)UINT32_MAX || buf_index < 0 || buf_index > 65535) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_WRITE_FIXED;
    sqe->fd = (int32_t)fd;
    sqe->addr = buf_ptr;
    sqe->len = (uint32_t)len;
    sqe->off = (offset < 0) ? (uint64_t)-1 : (uint64_t)offset;
    sqe->buf_index = (uint16_t)buf_index;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_accept(uint64_t ring, int64_t fd, int64_t flags, int64_t sqe_flags, uint64_t user_data) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_ACCEPT;
    sqe->fd = (int32_t)fd;
    sqe->addr = 0;
    sqe->addr2 = 0;
    sqe->accept_flags = (uint32_t)flags;
    sqe->flags |= (uint8_t)sqe_flags;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_accept_multishot(uint64_t ring, int64_t fd, int64_t flags, int64_t sqe_flags, uint64_t user_data) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_ACCEPT;
    sqe->fd = (int32_t)fd;
    sqe->addr = 0;
    sqe->addr2 = 0;
    sqe->accept_flags = (uint32_t)flags;
    sqe->ioprio |= IORING_ACCEPT_MULTISHOT;
    sqe->flags |= (uint8_t)sqe_flags;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_connect(uint64_t ring, int64_t fd, uint64_t addr_ptr, int64_t addr_len, int64_t sqe_flags, uint64_t user_data) {
    if (ring == 0 || addr_ptr == 0 || addr_len <= 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_CONNECT;
    sqe->fd = (int32_t)fd;
    sqe->addr = addr_ptr;
    sqe->off = (uint64_t)addr_len;
    sqe->flags |= (uint8_t)sqe_flags;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_recv(uint64_t ring, int64_t fd, uint64_t buf_ptr, int64_t len, int64_t msg_flags, int64_t sqe_flags, uint64_t user_data) {
    if (ring == 0 || len < 0 || len > (int64_t)UINT32_MAX) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_RECV;
    sqe->fd = (int32_t)fd;
    sqe->addr = buf_ptr;
    sqe->len = (uint32_t)len;
    sqe->msg_flags = (uint32_t)msg_flags;
    sqe->flags |= (uint8_t)sqe_flags;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_recv_buf_select(uint64_t ring, int64_t fd, int64_t len, int64_t buf_group, int64_t msg_flags, int64_t sqe_flags, uint64_t user_data) {
    if (ring == 0 || len < 0 || len > (int64_t)UINT32_MAX || buf_group < 0 || buf_group > 65535) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_RECV;
    sqe->fd = (int32_t)fd;
    sqe->addr = 0;
    sqe->len = (uint32_t)len;
    sqe->buf_group = (uint16_t)buf_group;
    sqe->msg_flags = (uint32_t)msg_flags;
    sqe->flags |= (uint8_t)(sqe_flags | IOSQE_BUFFER_SELECT);
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_recv_multishot(uint64_t ring, int64_t fd, int64_t buf_group, int64_t msg_flags, int64_t sqe_flags, uint64_t user_data) {
    if (ring == 0 || buf_group < 0 || buf_group > 65535) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_RECV;
    sqe->fd = (int32_t)fd;
    sqe->addr = 0;
    sqe->len = 0;
    sqe->buf_group = (uint16_t)buf_group;
    sqe->msg_flags = (uint32_t)msg_flags;
    sqe->ioprio |= IORING_RECV_MULTISHOT;
    sqe->flags |= (uint8_t)(sqe_flags | IOSQE_BUFFER_SELECT);
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_send(uint64_t ring, int64_t fd, uint64_t buf_ptr, int64_t len, int64_t msg_flags, int64_t sqe_flags, uint64_t user_data) {
    if (ring == 0 || len < 0 || len > (int64_t)UINT32_MAX) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_SEND;
    sqe->fd = (int32_t)fd;
    sqe->addr = buf_ptr;
    sqe->len = (uint32_t)len;
    sqe->msg_flags = (uint32_t)msg_flags;
    sqe->flags |= (uint8_t)sqe_flags;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_send_zc(uint64_t ring, int64_t fd, uint64_t buf_ptr, int64_t len, int64_t msg_flags, int64_t zc_flags, int64_t sqe_flags, uint64_t user_data) {
    if (ring == 0 || len < 0 || len > (int64_t)UINT32_MAX) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_SEND_ZC;
    sqe->fd = (int32_t)fd;
    sqe->addr = buf_ptr;
    sqe->len = (uint32_t)len;
    sqe->msg_flags = (uint32_t)msg_flags;
    sqe->ioprio = (uint16_t)zc_flags;
    sqe->flags |= (uint8_t)sqe_flags;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_poll_add(uint64_t ring, int64_t fd, int64_t poll_mask, int64_t sqe_flags, uint64_t user_data) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_POLL_ADD;
    sqe->fd = (int32_t)fd;
    sqe->poll32_events = (uint32_t)poll_mask;
    sqe->flags |= (uint8_t)sqe_flags;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_timeout(uint64_t ring, int64_t timeout_ns, int64_t count, int64_t flags, uint64_t user_data) {
    if (ring == 0 || timeout_ns < 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    if (ctx->ts_pool_in_use >= ctx->ts_pool_cap) {
        ctx->next_sqe_flags = 0;
        return -EAGAIN;
    }
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    int32_t slot = ichor_uring_alloc_slot(
        ctx->ts_slot_used, ctx->ts_slot_user_data,
        ctx->ts_pool_cap, &ctx->ts_pool_in_use, user_data);
    if (slot < 0) return -EAGAIN;
    ctx->ts_pool[slot].tv_sec = timeout_ns / 1000000000LL;
    ctx->ts_pool[slot].tv_nsec = timeout_ns % 1000000000LL;
    sqe->opcode = IORING_OP_TIMEOUT;
    sqe->fd = -1;
    sqe->addr = (uint64_t)(uintptr_t)&ctx->ts_pool[slot];
    sqe->len = 1;
    sqe->off = (uint64_t)(count > 0 ? count : 0);
    sqe->timeout_flags = (uint32_t)flags;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_splice(uint64_t ring, int64_t fd_in, int64_t off_in, int64_t fd_out, int64_t off_out, int64_t nbytes, int64_t splice_flags, int64_t sqe_flags, uint64_t user_data) {
    if (ring == 0 || nbytes < 0 || nbytes > (int64_t)UINT32_MAX) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_SPLICE;
    sqe->splice_fd_in = (int32_t)fd_in;
    sqe->splice_off_in = (off_in < 0) ? (uint64_t)-1 : (uint64_t)off_in;
    sqe->fd = (int32_t)fd_out;
    sqe->off = (off_out < 0) ? (uint64_t)-1 : (uint64_t)off_out;
    sqe->len = (uint32_t)nbytes;
    sqe->splice_flags = (uint32_t)splice_flags;
    sqe->flags |= (uint8_t)sqe_flags;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_async_cancel(uint64_t ring, uint64_t target_user_data, int64_t flags, uint64_t user_data) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail, NULL);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_ASYNC_CANCEL;
    sqe->fd = -1;
    sqe->addr = target_user_data;
    sqe->cancel_flags = (uint32_t)flags;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_submit_and_wait(uint64_t ring, int64_t wait_nr) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t min_complete = (wait_nr > 0) ? (uint32_t)wait_nr : 0U;

    /* Flush batched SQE tail once with release semantics before entering kernel. */
    if (ctx->pending_sqes > 0) {
        atomic_store_explicit(ctx->sq_tail, ctx->sq_tail_cached, memory_order_release);
    }

    if (ctx->is_sqpoll) {
        uint32_t submitted = ctx->pending_sqes;
        ctx->pending_sqes = 0;
        /* Full fence/acquire before reading sq_flags after sq_tail release */
        atomic_thread_fence(memory_order_seq_cst);
        uint32_t sq_flags = atomic_load_explicit(ctx->sq_flags, memory_order_acquire);
        bool need_wakeup = (sq_flags & IORING_SQ_NEED_WAKEUP) != 0;
        if (min_complete == 0 && !need_wakeup) {
            return (int64_t)submitted;
        }
        if (min_complete > 0 && !need_wakeup) {
            uint32_t cq_h = atomic_load_explicit(ctx->cq_head, memory_order_relaxed);
            uint32_t cq_t = atomic_load_explicit(ctx->cq_tail, memory_order_acquire);
            if (cq_t - cq_h >= min_complete) {
                return (int64_t)submitted;
            }
        }
        long r;
        do {
            sq_flags = atomic_load_explicit(ctx->sq_flags, memory_order_acquire);
            unsigned int flags = 0;
            if (min_complete > 0) flags |= IORING_ENTER_GETEVENTS;
            if ((sq_flags & IORING_SQ_NEED_WAKEUP) != 0) flags |= IORING_ENTER_SQ_WAKEUP;
            uint32_t cur_tail = atomic_load_explicit(ctx->sq_tail, memory_order_relaxed);
            uint32_t cur_head = atomic_load_explicit(ctx->sq_head, memory_order_acquire);
            uint32_t rem = cur_tail - cur_head;
            if (flags == 0 && rem == 0) {
                r = 0;
                break;
            }
            r = syscall(__NR_io_uring_enter, ctx->ring_fd, rem, min_complete, flags, NULL, 0);
        } while (r < 0 && errno == EINTR);
        if (r < 0) {
            ichor_rt_set_last_errno(errno);
            return -errno;
        }
        return (int64_t)submitted;
    }

    uint32_t start_head = atomic_load_explicit(ctx->sq_head, memory_order_acquire);
    uint32_t initial_tail = atomic_load_explicit(ctx->sq_tail, memory_order_relaxed);
    uint32_t initial_rem = initial_tail - start_head;
    bool initial_taskrun = (atomic_load_explicit(ctx->sq_flags, memory_order_acquire) & IORING_SQ_TASKRUN) != 0;
    if (initial_rem == 0 && min_complete == 0 && !initial_taskrun) {
        ctx->pending_sqes = 0;
        return 0;
    }
    if (initial_rem == 0 && min_complete > 0) {
        uint32_t cq_h = atomic_load_explicit(ctx->cq_head, memory_order_relaxed);
        uint32_t cq_t = atomic_load_explicit(ctx->cq_tail, memory_order_acquire);
        if (cq_t - cq_h >= min_complete) {
            ctx->pending_sqes = 0;
            return 0;
        }
    }

    long r = 0;
    for (;;) {
        uint32_t cur_tail = atomic_load_explicit(ctx->sq_tail, memory_order_relaxed);
        uint32_t cur_head = atomic_load_explicit(ctx->sq_head, memory_order_acquire);
        uint32_t remaining = cur_tail - cur_head;
        bool need_taskrun = (atomic_load_explicit(ctx->sq_flags, memory_order_acquire) & IORING_SQ_TASKRUN) != 0;
        if (remaining == 0 && min_complete > 0) {
            uint32_t cq_h = atomic_load_explicit(ctx->cq_head, memory_order_relaxed);
            uint32_t cq_t = atomic_load_explicit(ctx->cq_tail, memory_order_acquire);
            if (cq_t - cq_h >= min_complete) {
                r = 0;
                break;
            }
        }
        if (remaining == 0 && min_complete == 0 && !need_taskrun) {
            r = 0;
            break;
        }
        unsigned int flags = (min_complete > 0 || need_taskrun) ? IORING_ENTER_GETEVENTS : 0;
        r = syscall(__NR_io_uring_enter, ctx->ring_fd, remaining, min_complete, flags, NULL, 0);
        if (r < 0 && errno == EINTR) {
            continue;
        }
        break;
    }
    uint32_t final_head = atomic_load_explicit(ctx->sq_head, memory_order_acquire);
    uint32_t final_tail = atomic_load_explicit(ctx->sq_tail, memory_order_relaxed);
    ctx->pending_sqes = final_tail - final_head;
    if (r < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return (int64_t)(final_head - start_head);
}

ICHOR_RT_API int64_t ichor_sys_uring_submit(uint64_t ring) {
    return ichor_sys_uring_submit_and_wait(ring, 0);
}

ICHOR_RT_API int64_t ichor_sys_uring_peek_cqe(uint64_t ring, uint64_t out_buf) {
    if (ring == 0 || out_buf == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t head = atomic_load_explicit(ctx->cq_head, memory_order_relaxed);
    uint32_t tail = atomic_load_explicit(ctx->cq_tail, memory_order_acquire);
    if (head == tail) {
        int64_t flush_rc = ichor_uring_flush_taskrun(ctx);
        if (flush_rc < 0) return flush_rc;
        tail = atomic_load_explicit(ctx->cq_tail, memory_order_acquire);
        if (head == tail) return 0;
    }
    struct io_uring_cqe* cqe = &ctx->cqes[head & *ctx->cq_ring_mask];
    uint64_t user_data = cqe->user_data;
    int32_t res = cqe->res;
    uint32_t flags = cqe->flags;
    int64_t* out = (int64_t*)(uintptr_t)out_buf;
    out[0] = (int64_t)user_data;
    out[1] = (int64_t)res;
    out[2] = (int64_t)flags;
    ichor_uring_release_aux_slot(ctx, user_data, flags);
    atomic_store_explicit(ctx->cq_head, head + 1, memory_order_release);
    return 1;
}

ICHOR_RT_API int64_t ichor_sys_uring_peek_batch_cqe(uint64_t ring, uint64_t out_buf, int64_t max_count) {
    if (ring == 0 || out_buf == 0 || max_count <= 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t head = atomic_load_explicit(ctx->cq_head, memory_order_relaxed);
    uint32_t tail = atomic_load_explicit(ctx->cq_tail, memory_order_acquire);
    uint32_t avail = tail - head;
    if (avail == 0) {
        int64_t flush_rc = ichor_uring_flush_taskrun(ctx);
        if (flush_rc < 0) return flush_rc;
        tail = atomic_load_explicit(ctx->cq_tail, memory_order_acquire);
        avail = tail - head;
        if (avail == 0) return 0;
    }
    uint32_t count = (avail < (uint32_t)max_count) ? avail : (uint32_t)max_count;
    uint32_t mask = *ctx->cq_ring_mask;
    int64_t* out = (int64_t*)(uintptr_t)out_buf;
    bool has_aux = (ctx->iov_pool_in_use | ctx->ts_pool_in_use) != 0;
    for (uint32_t i = 0; i < count; i++) {
        struct io_uring_cqe* cqe = &ctx->cqes[(head + i) & mask];
        uint64_t user_data = cqe->user_data;
        int32_t res = cqe->res;
        uint32_t flags = cqe->flags;
        out[(size_t)i * 3 + 0] = (int64_t)user_data;
        out[(size_t)i * 3 + 1] = (int64_t)res;
        out[(size_t)i * 3 + 2] = (int64_t)flags;
        if (__builtin_expect(has_aux, 0)) {
            ichor_uring_release_aux_slot(ctx, user_data, flags);
        }
    }
    atomic_store_explicit(ctx->cq_head, head + count, memory_order_release);
    return (int64_t)count;
}

ICHOR_RT_API int64_t ichor_sys_uring_wait_cqe(uint64_t ring, uint64_t out_buf) {
    int64_t r = ichor_sys_uring_peek_cqe(ring, out_buf);
    if (r != 0) return r;
    int64_t w = ichor_sys_uring_submit_and_wait(ring, 1);
    if (w < 0) return w;
    return ichor_sys_uring_peek_cqe(ring, out_buf);
}

#else
/* Non-Linux fallback stubs for io_uring (triggers poll/kqueue backend automatically) */
ICHOR_RT_API bool ichor_sys_uring_probe(void) { return false; }
ICHOR_RT_API uint64_t ichor_sys_uring_create_with_config(int64_t entries, int64_t flags, int64_t idle) { (void)entries;(void)flags;(void)idle; ichor_rt_set_last_errno(ENOSYS); return 0; }
ICHOR_RT_API uint64_t ichor_sys_uring_create(int64_t entries) { (void)entries; ichor_rt_set_last_errno(ENOSYS); return 0; }
ICHOR_RT_API int64_t ichor_sys_uring_setup_flags(uint64_t ring) { (void)ring; return 0; }
ICHOR_RT_API int64_t ichor_sys_uring_sq_entries(uint64_t ring) { (void)ring; return 0; }
ICHOR_RT_API int64_t ichor_sys_uring_set_next_sqe_flags(uint64_t ring, int64_t f) { (void)ring;(void)f; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_destroy(uint64_t ring) { (void)ring; return 0; }
ICHOR_RT_API int64_t ichor_sys_uring_register_buffers(uint64_t ring, uint64_t p, uint64_t l, int64_t c) { (void)ring;(void)p;(void)l;(void)c; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_unregister_buffers(uint64_t ring) { (void)ring; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_register_files(uint64_t r, uint64_t f, int64_t c) { (void)r;(void)f;(void)c; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_unregister_files(uint64_t r) { (void)r; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_register_files_update(uint64_t r, int64_t o, uint64_t f, int64_t c) { (void)r;(void)o;(void)f;(void)c; return -ENOSYS; }
ICHOR_RT_API uint64_t ichor_sys_uring_pbuf_ring_create(uint64_t r, int64_t e, int64_t g) { (void)r;(void)e;(void)g; ichor_rt_set_last_errno(ENOSYS); return 0; }
ICHOR_RT_API int64_t ichor_sys_uring_pbuf_ring_add(uint64_t p, uint64_t a, int64_t l, int64_t b) { (void)p;(void)a;(void)l;(void)b; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_pbuf_ring_advance(uint64_t p) { (void)p; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_pbuf_ring_destroy(uint64_t r, uint64_t p) { (void)r;(void)p; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_nop(uint64_t ring, uint64_t u) { (void)ring;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_read(uint64_t r, int64_t f, uint64_t b, int64_t l, int64_t o, uint64_t u) { (void)r;(void)f;(void)b;(void)l;(void)o;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_write(uint64_t r, int64_t f, uint64_t b, int64_t l, int64_t o, uint64_t u) { (void)r;(void)f;(void)b;(void)l;(void)o;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_readv(uint64_t r, int64_t f, uint64_t p, uint64_t l, int64_t c, int64_t o, uint64_t u) { (void)r;(void)f;(void)p;(void)l;(void)c;(void)o;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_writev(uint64_t r, int64_t f, uint64_t p, uint64_t l, int64_t c, int64_t o, uint64_t u) { (void)r;(void)f;(void)p;(void)l;(void)c;(void)o;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_read_fixed(uint64_t r, int64_t f, uint64_t b, int64_t l, int64_t o, int64_t i, uint64_t u) { (void)r;(void)f;(void)b;(void)l;(void)o;(void)i;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_write_fixed(uint64_t r, int64_t f, uint64_t b, int64_t l, int64_t o, int64_t i, uint64_t u) { (void)r;(void)f;(void)b;(void)l;(void)o;(void)i;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_accept(uint64_t r, int64_t f, int64_t fl, int64_t sf, uint64_t u) { (void)r;(void)f;(void)fl;(void)sf;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_accept_multishot(uint64_t r, int64_t f, int64_t fl, int64_t sf, uint64_t u) { (void)r;(void)f;(void)fl;(void)sf;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_connect(uint64_t r, int64_t f, uint64_t a, int64_t l, int64_t sf, uint64_t u) { (void)r;(void)f;(void)a;(void)l;(void)sf;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_recv(uint64_t r, int64_t f, uint64_t b, int64_t l, int64_t mf, int64_t sf, uint64_t u) { (void)r;(void)f;(void)b;(void)l;(void)mf;(void)sf;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_recv_buf_select(uint64_t r, int64_t f, int64_t l, int64_t bg, int64_t mf, int64_t sf, uint64_t u) { (void)r;(void)f;(void)l;(void)bg;(void)mf;(void)sf;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_recv_multishot(uint64_t r, int64_t f, int64_t bg, int64_t mf, int64_t sf, uint64_t u) { (void)r;(void)f;(void)bg;(void)mf;(void)sf;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_send(uint64_t r, int64_t f, uint64_t b, int64_t l, int64_t mf, int64_t sf, uint64_t u) { (void)r;(void)f;(void)b;(void)l;(void)mf;(void)sf;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_send_zc(uint64_t r, int64_t f, uint64_t b, int64_t l, int64_t mf, int64_t zf, int64_t sf, uint64_t u) { (void)r;(void)f;(void)b;(void)l;(void)mf;(void)zf;(void)sf;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_poll_add(uint64_t r, int64_t f, int64_t pm, int64_t sf, uint64_t u) { (void)r;(void)f;(void)pm;(void)sf;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_timeout(uint64_t r, int64_t ns, int64_t c, int64_t fl, uint64_t u) { (void)r;(void)ns;(void)c;(void)fl;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_splice(uint64_t r, int64_t fi, int64_t oi, int64_t fo, int64_t oo, int64_t n, int64_t fl, int64_t sf, uint64_t u) { (void)r;(void)fi;(void)oi;(void)fo;(void)oo;(void)n;(void)fl;(void)sf;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_async_cancel(uint64_t r, uint64_t t, int64_t fl, uint64_t u) { (void)r;(void)t;(void)fl;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_submit(uint64_t r) { (void)r; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_submit_and_wait(uint64_t r, int64_t w) { (void)r;(void)w; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_peek_cqe(uint64_t r, uint64_t o) { (void)r;(void)o; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_peek_batch_cqe(uint64_t r, uint64_t o, int64_t m) { (void)r;(void)o;(void)m; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_wait_cqe(uint64_t r, uint64_t o) { (void)r;(void)o; return -ENOSYS; }
#endif

/* ======================== Portable epoll / kqueue Poll Runtime ======================== */
#if defined(__linux__)

ICHOR_RT_API int64_t ichor_sys_poll_create(void) {
    int fd = epoll_create1(EPOLL_CLOEXEC);
    if (fd < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return (int64_t)fd;
}

ICHOR_RT_API int64_t ichor_sys_poll_close(int64_t pfd) {
    return ichor_rt_close(pfd);
}

static inline uint32_t ichor_interest_to_epoll(int64_t interest) {
    uint32_t ev = 0;
    if (interest & 1) ev |= EPOLLIN;
    if (interest & 2) ev |= EPOLLOUT;
    if (interest & 4) ev |= EPOLLONESHOT;
    return ev;
}

ICHOR_RT_API int64_t ichor_sys_poll_add(int64_t pfd, int64_t fd, int64_t interest, uint64_t token) {
    struct epoll_event ev;
    memset(&ev, 0, sizeof(ev));
    ev.events = ichor_interest_to_epoll(interest);
    ev.data.u64 = token;
    if (epoll_ctl((int)pfd, EPOLL_CTL_ADD, (int)fd, &ev) < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_poll_mod(int64_t pfd, int64_t fd, int64_t interest, uint64_t token) {
    struct epoll_event ev;
    memset(&ev, 0, sizeof(ev));
    ev.events = ichor_interest_to_epoll(interest);
    ev.data.u64 = token;
    if (epoll_ctl((int)pfd, EPOLL_CTL_MOD, (int)fd, &ev) < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_poll_del(int64_t pfd, int64_t fd) {
    if (epoll_ctl((int)pfd, EPOLL_CTL_DEL, (int)fd, NULL) < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_poll_wait(int64_t pfd, uint64_t events_out, int64_t max_events, int64_t timeout_ms) {
    if (max_events <= 0) return 0;
    if (max_events > 64) max_events = 64;
    struct epoll_event evs[64];
    int n;
    do {
        n = epoll_wait((int)pfd, evs, (int)max_events, (int)timeout_ms);
    } while (n < 0 && errno == EINTR);
    if (n < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    int64_t* out = (int64_t*)(uintptr_t)events_out;
    for (int i = 0; i < n; i++) {
        int64_t flags = 0;
        if (evs[i].events & EPOLLIN) flags |= 1;
        if (evs[i].events & EPOLLOUT) flags |= 2;
        if (evs[i].events & (EPOLLERR | EPOLLHUP)) flags |= 8;
        out[i * 2] = (int64_t)evs[i].data.u64;
        out[i * 2 + 1] = flags;
    }
    return (int64_t)n;
}

#elif defined(__APPLE__) || defined(__FreeBSD__)

ICHOR_RT_API int64_t ichor_sys_poll_create(void) {
    int fd = kqueue();
    if (fd < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return (int64_t)fd;
}

ICHOR_RT_API int64_t ichor_sys_poll_close(int64_t pfd) {
    return ichor_rt_close(pfd);
}

ICHOR_RT_API int64_t ichor_sys_poll_add(int64_t pfd, int64_t fd, int64_t interest, uint64_t token) {
    struct kevent changes[2];
    int n = 0;
    uint16_t flags = EV_ADD | EV_ENABLE | ((interest & 4) ? EV_ONESHOT : 0);
    if (interest & 1) {
        EV_SET(&changes[n++], (uintptr_t)fd, EVFILT_READ, flags, 0, 0, (void*)(uintptr_t)token);
    }
    if (interest & 2) {
        EV_SET(&changes[n++], (uintptr_t)fd, EVFILT_WRITE, flags, 0, 0, (void*)(uintptr_t)token);
    }
    if (n == 0) return 0;
    if (kevent((int)pfd, changes, n, NULL, 0, NULL) < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_poll_mod(int64_t pfd, int64_t fd, int64_t interest, uint64_t token) {
    return ichor_sys_poll_add(pfd, fd, interest, token);
}

ICHOR_RT_API int64_t ichor_sys_poll_del(int64_t pfd, int64_t fd) {
    struct kevent changes[2];
    EV_SET(&changes[0], (uintptr_t)fd, EVFILT_READ, EV_DELETE, 0, 0, NULL);
    EV_SET(&changes[1], (uintptr_t)fd, EVFILT_WRITE, EV_DELETE, 0, 0, NULL);
    kevent((int)pfd, &changes[0], 1, NULL, 0, NULL);
    kevent((int)pfd, &changes[1], 1, NULL, 0, NULL);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_poll_wait(int64_t pfd, uint64_t events_out, int64_t max_events, int64_t timeout_ms) {
    if (max_events <= 0) return 0;
    if (max_events > 64) max_events = 64;
    struct kevent evs[64];
    struct timespec ts;
    struct timespec* tsp = NULL;
    if (timeout_ms >= 0) {
        ts.tv_sec = timeout_ms / 1000;
        ts.tv_nsec = (timeout_ms % 1000) * 1000000L;
        tsp = &ts;
    }
    int n;
    do {
        n = kevent((int)pfd, NULL, 0, evs, (int)max_events, tsp);
    } while (n < 0 && errno == EINTR);
    if (n < 0) {
        ichor_rt_set_last_errno(errno);
        return -errno;
    }
    int64_t* out = (int64_t*)(uintptr_t)events_out;
    for (int i = 0; i < n; i++) {
        int64_t flags = 0;
        if (evs[i].filter == EVFILT_READ) flags |= 1;
        if (evs[i].filter == EVFILT_WRITE) flags |= 2;
        if (evs[i].flags & (EV_EOF | EV_ERROR)) flags |= 8;
        out[i * 2] = (int64_t)(uintptr_t)evs[i].udata;
        out[i * 2 + 1] = flags;
    }
    return (int64_t)n;
}

#else
ICHOR_RT_API int64_t ichor_sys_poll_create(void) { return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_poll_close(int64_t pfd) { (void)pfd; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_poll_add(int64_t p, int64_t f, int64_t i, uint64_t t) { (void)p;(void)f;(void)i;(void)t; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_poll_mod(int64_t p, int64_t f, int64_t i, uint64_t t) { (void)p;(void)f;(void)i;(void)t; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_poll_del(int64_t p, int64_t f) { (void)p;(void)f; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_poll_wait(int64_t p, uint64_t o, int64_t m, int64_t t) { (void)p;(void)o;(void)m;(void)t; return -ENOSYS; }
#endif
