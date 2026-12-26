/// Emits the isolated POSIX / Linux io_uring / epoll / macOS kqueue / mmap / splice
/// C11 runtime helpers used exclusively by `std/sys/` modules.
/// Only emitted when the MIR program actually calls at least one `sys_*` intrinsic.
pub const SYS_RUNTIME_HEADERS: &str = r#"#if defined(__linux__) && !defined(_GNU_SOURCE)
#define _GNU_SOURCE
#endif
"#;

pub const SYS_RUNTIME_BODY: &str = r#"
#ifndef ICHOR_RT_API
#define ICHOR_RT_API static inline
#endif

#include <errno.h>
#include <fcntl.h>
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
#include <sys/epoll.h>
#include <sys/random.h>
#include <sys/syscall.h>
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || defined(__NetBSD__)
#include <sys/event.h>
#endif

static _Thread_local int64_t ichor_tls_last_errno = 0;
static int ichor_saved_argc = 0;
static char** ichor_saved_argv = NULL;

ICHOR_RT_API void ichor_sys_set_args(int argc, char** argv) {
    ichor_saved_argc = argc;
    ichor_saved_argv = argv;
}

ICHOR_RT_API int64_t ichor_sys_args_count(void) {
    return (int64_t)ichor_saved_argc;
}

ICHOR_RT_API uint64_t ichor_sys_arg_ptr(int64_t idx) {
    if (idx < 0 || idx >= (int64_t)ichor_saved_argc || ichor_saved_argv == NULL) {
        return 0;
    }
    const char* s = ichor_saved_argv[idx];
    if (s == NULL) {
        return 0;
    }
    return (uint64_t)(uintptr_t)s;
}

ICHOR_RT_API int64_t ichor_sys_arg_len(int64_t idx) {
    if (idx < 0 || idx >= (int64_t)ichor_saved_argc || ichor_saved_argv == NULL) {
        return -1;
    }
    const char* s = ichor_saved_argv[idx];
    if (s == NULL) {
        return -1;
    }
    return (int64_t)strlen(s);
}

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

ICHOR_RT_API int64_t ichor_sys_last_errno(void) {
    return ichor_tls_last_errno;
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

ICHOR_RT_API int64_t ichor_sys_open_bytes(uint64_t path_ptr, int64_t path_len, int64_t flags, int64_t mode) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) {
        ichor_tls_last_errno = EINVAL;
        return -EINVAL;
    }
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    int oflags = 0;
    if ((flags & 3) == 0) oflags |= O_RDONLY;
    else if ((flags & 3) == 1) oflags |= O_WRONLY;
    else oflags |= O_RDWR;
    if (flags & 4) oflags |= O_CREAT;
    if (flags & 8) oflags |= O_TRUNC;
    if (flags & 16) oflags |= O_APPEND;
    int fd = open(path_buf, oflags, (mode_t)(mode == 0 ? 0644 : mode));
    if (fd < 0) {
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return (int64_t)fd;
}

ICHOR_RT_API int64_t ichor_sys_open_temp(void) {
    char tmpl[] = "/tmp/ichor_io_XXXXXX";
    int fd = mkstemp(tmpl);
    if (fd < 0) {
        ichor_tls_last_errno = errno;
        return -errno;
    }
    unlink(tmpl);
    return (int64_t)fd;
}

ICHOR_RT_API int64_t ichor_sys_unlink_bytes(uint64_t path_ptr, int64_t path_len) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) {
        ichor_tls_last_errno = EINVAL;
        return -EINVAL;
    }
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    if (unlink(path_buf) < 0) {
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_close(int64_t fd) {
    if (fd < 0) return -EBADF;
    if (close((int)fd) < 0) {
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_file_size(int64_t fd) {
    struct stat st;
    if (fstat((int)fd, &st) < 0) {
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return (int64_t)st.st_size;
}

ICHOR_RT_API int64_t ichor_sys_ftruncate(int64_t fd, int64_t size) {
    if (size < 0) {
        ichor_tls_last_errno = EINVAL;
        return -EINVAL;
    }
    if (ftruncate((int)fd, (off_t)size) < 0) {
        ichor_tls_last_errno = errno;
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
        ichor_tls_last_errno = errno;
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
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return (int64_t)n;
}

ICHOR_RT_API int64_t ichor_sys_read(int64_t fd, uint64_t buf_ptr, int64_t len) {
    return ichor_sys_pread(fd, buf_ptr, len, -1);
}

ICHOR_RT_API int64_t ichor_sys_write(int64_t fd, uint64_t buf_ptr, int64_t len) {
    return ichor_sys_pwrite(fd, buf_ptr, len, -1);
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
        ichor_tls_last_errno = errno;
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
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return (int64_t)n;
}

ICHOR_RT_API int64_t ichor_sys_pipe_create(uint64_t fds_out_ptr) {
    int fds[2];
    if (pipe(fds) < 0) {
        ichor_tls_last_errno = errno;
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
        ichor_tls_last_errno = errno;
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
    if (n < 0) {
        ichor_tls_last_errno = errno;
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
        ichor_tls_last_errno = EINVAL;
        return 0;
    }
    void* addr = mmap(NULL, (size_t)len, PROT_READ, MAP_PRIVATE, (int)fd, (off_t)offset);
    if (addr == MAP_FAILED) {
        ichor_tls_last_errno = errno;
        return 0;
    }
    return (uint64_t)(uintptr_t)addr;
}

ICHOR_RT_API int64_t ichor_sys_munmap(uint64_t addr, int64_t len) {
    if (addr == 0 || len <= 0) return 0;
    if (munmap((void*)(uintptr_t)addr, (size_t)len) < 0) {
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return 0;
}

/* ======================== Linux io_uring Runtime ======================== */
#if defined(__linux__) && defined(__NR_io_uring_setup)

typedef struct ichor_uring_ctx {
    int ring_fd;
    void* sq_ring_ptr;
    size_t sq_ring_sz;
    void* cq_ring_ptr;
    size_t cq_ring_sz;
    struct io_uring_sqe* sqes;
    size_t sqes_sz;
    bool single_mmap;

    _Atomic uint32_t* sq_head;
    _Atomic uint32_t* sq_tail;
    uint32_t* sq_ring_mask;
    uint32_t* sq_ring_entries;
    uint32_t* sq_array;

    _Atomic uint32_t* cq_head;
    _Atomic uint32_t* cq_tail;
    uint32_t* cq_ring_mask;
    uint32_t* cq_ring_entries;
    struct io_uring_cqe* cqes;

    uint32_t pending_sqes;
    uint32_t iov_cursor;
    struct iovec iov_pool[64][16];
} ichor_uring_ctx;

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

ICHOR_RT_API uint64_t ichor_sys_uring_create(int64_t entries) {
    if (entries <= 0) entries = 64;
    if (entries > 4096) entries = 4096;
    struct io_uring_params p;
    memset(&p, 0, sizeof(p));
    long fd = syscall(__NR_io_uring_setup, (unsigned)entries, &p);
    if (fd < 0) {
        ichor_tls_last_errno = errno;
        return 0;
    }
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)calloc(1, sizeof(ichor_uring_ctx));
    if (!ctx) {
        close((int)fd);
        ichor_tls_last_errno = ENOMEM;
        return 0;
    }
    ctx->ring_fd = (int)fd;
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
        ichor_tls_last_errno = errno;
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
            ichor_tls_last_errno = errno;
            munmap(ctx->sq_ring_ptr, ctx->sq_ring_sz);
            close(ctx->ring_fd);
            free(ctx);
            return 0;
        }
    }
    ctx->sqes_sz = p.sq_entries * sizeof(struct io_uring_sqe);
    ctx->sqes = (struct io_uring_sqe*)mmap(NULL, ctx->sqes_sz, PROT_READ | PROT_WRITE,
                                           MAP_SHARED | MAP_POPULATE, ctx->ring_fd, IORING_OFF_SQES);
    if (ctx->sqes == MAP_FAILED) {
        ichor_tls_last_errno = errno;
        if (!ctx->single_mmap) munmap(ctx->cq_ring_ptr, ctx->cq_ring_sz);
        munmap(ctx->sq_ring_ptr, ctx->sq_ring_sz);
        close(ctx->ring_fd);
        free(ctx);
        return 0;
    }
    uint8_t* sq_base = (uint8_t*)ctx->sq_ring_ptr;
    uint8_t* cq_base = (uint8_t*)ctx->cq_ring_ptr;
    ctx->sq_head = (_Atomic uint32_t*)(sq_base + p.sq_off.head);
    ctx->sq_tail = (_Atomic uint32_t*)(sq_base + p.sq_off.tail);
    ctx->sq_ring_mask = (uint32_t*)(sq_base + p.sq_off.ring_mask);
    ctx->sq_ring_entries = (uint32_t*)(sq_base + p.sq_off.ring_entries);
    ctx->sq_array = (uint32_t*)(sq_base + p.sq_off.array);

    ctx->cq_head = (_Atomic uint32_t*)(cq_base + p.cq_off.head);
    ctx->cq_tail = (_Atomic uint32_t*)(cq_base + p.cq_off.tail);
    ctx->cq_ring_mask = (uint32_t*)(cq_base + p.cq_off.ring_mask);
    ctx->cq_ring_entries = (uint32_t*)(cq_base + p.cq_off.ring_entries);
    ctx->cqes = (struct io_uring_cqe*)(cq_base + p.cq_off.cqes);
    return (uint64_t)(uintptr_t)ctx;
}

ICHOR_RT_API int64_t ichor_sys_uring_destroy(uint64_t ring) {
    if (ring == 0) return 0;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    if (ctx->sqes) munmap(ctx->sqes, ctx->sqes_sz);
    if (!ctx->single_mmap && ctx->cq_ring_ptr) munmap(ctx->cq_ring_ptr, ctx->cq_ring_sz);
    if (ctx->sq_ring_ptr) munmap(ctx->sq_ring_ptr, ctx->sq_ring_sz);
    if (ctx->ring_fd >= 0) close(ctx->ring_fd);
    free(ctx);
    return 0;
}

static inline struct io_uring_sqe* ichor_uring_next_sqe(ichor_uring_ctx* ctx, uint32_t* out_tail) {
    uint32_t tail = atomic_load_explicit(ctx->sq_tail, memory_order_relaxed);
    uint32_t head = atomic_load_explicit(ctx->sq_head, memory_order_acquire);
    if (tail - head >= *ctx->sq_ring_entries) {
        return NULL;
    }
    uint32_t idx = tail & *ctx->sq_ring_mask;
    struct io_uring_sqe* sqe = &ctx->sqes[idx];
    memset(sqe, 0, sizeof(*sqe));
    ctx->sq_array[idx] = idx;
    *out_tail = tail + 1;
    return sqe;
}

static inline void ichor_uring_commit_sqe(ichor_uring_ctx* ctx, uint32_t new_tail) {
    atomic_store_explicit(ctx->sq_tail, new_tail, memory_order_release);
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
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_unregister_buffers(uint64_t ring) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    long r = syscall(__NR_io_uring_register, ctx->ring_fd, IORING_UNREGISTER_BUFFERS, NULL, 0);
    if (r < 0) {
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_nop(uint64_t ring, uint64_t user_data) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail);
    if (!sqe) return -EAGAIN;
    sqe->opcode = IORING_OP_NOP;
    sqe->fd = -1;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_read(uint64_t ring, int64_t fd, uint64_t buf_ptr, int64_t len, int64_t offset, uint64_t user_data) {
    if (ring == 0 || len < 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail);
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
    if (ring == 0 || len < 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail);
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
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail);
    if (!sqe) return -EAGAIN;
    uint32_t slot = ctx->iov_cursor & 63;
    ctx->iov_cursor += 1;
    const uint64_t* ptrs = (const uint64_t*)(uintptr_t)ptrs_arr;
    const int64_t* lens = (const int64_t*)(uintptr_t)lens_arr;
    for (int64_t i = 0; i < count; i++) {
        ctx->iov_pool[slot][i].iov_base = (void*)(uintptr_t)ptrs[i];
        ctx->iov_pool[slot][i].iov_len = (size_t)(lens[i] < 0 ? 0 : lens[i]);
    }
    sqe->opcode = IORING_OP_READV;
    sqe->fd = (int32_t)fd;
    sqe->addr = (uint64_t)(uintptr_t)&ctx->iov_pool[slot][0];
    sqe->len = (uint32_t)count;
    sqe->off = (offset < 0) ? (uint64_t)-1 : (uint64_t)offset;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_writev(uint64_t ring, int64_t fd, uint64_t ptrs_arr, uint64_t lens_arr, int64_t count, int64_t offset, uint64_t user_data) {
    if (ring == 0 || count <= 0 || count > 16) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail);
    if (!sqe) return -EAGAIN;
    uint32_t slot = ctx->iov_cursor & 63;
    ctx->iov_cursor += 1;
    const uint64_t* ptrs = (const uint64_t*)(uintptr_t)ptrs_arr;
    const int64_t* lens = (const int64_t*)(uintptr_t)lens_arr;
    for (int64_t i = 0; i < count; i++) {
        ctx->iov_pool[slot][i].iov_base = (void*)(uintptr_t)ptrs[i];
        ctx->iov_pool[slot][i].iov_len = (size_t)(lens[i] < 0 ? 0 : lens[i]);
    }
    sqe->opcode = IORING_OP_WRITEV;
    sqe->fd = (int32_t)fd;
    sqe->addr = (uint64_t)(uintptr_t)&ctx->iov_pool[slot][0];
    sqe->len = (uint32_t)count;
    sqe->off = (offset < 0) ? (uint64_t)-1 : (uint64_t)offset;
    sqe->user_data = user_data;
    ichor_uring_commit_sqe(ctx, new_tail);
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_uring_prep_read_fixed(uint64_t ring, int64_t fd, uint64_t buf_ptr, int64_t len, int64_t offset, int64_t buf_index, uint64_t user_data) {
    if (ring == 0 || len < 0 || buf_index < 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail);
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
    if (ring == 0 || len < 0 || buf_index < 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t new_tail = 0;
    struct io_uring_sqe* sqe = ichor_uring_next_sqe(ctx, &new_tail);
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

ICHOR_RT_API int64_t ichor_sys_uring_submit_and_wait(uint64_t ring, int64_t wait_nr) {
    if (ring == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t to_submit = ctx->pending_sqes;
    unsigned int flags = (wait_nr > 0) ? IORING_ENTER_GETEVENTS : 0;
    if (to_submit == 0 && wait_nr <= 0) return 0;
    long r;
    do {
        r = syscall(__NR_io_uring_enter, ctx->ring_fd, to_submit,
                    (unsigned)(wait_nr > 0 ? wait_nr : 0), flags, NULL, 0);
    } while (r < 0 && errno == EINTR);
    if (r < 0) {
        ichor_tls_last_errno = errno;
        return -errno;
    }
    if ((uint32_t)r >= ctx->pending_sqes) ctx->pending_sqes = 0;
    else ctx->pending_sqes -= (uint32_t)r;
    return (int64_t)r;
}

ICHOR_RT_API int64_t ichor_sys_uring_submit(uint64_t ring) {
    return ichor_sys_uring_submit_and_wait(ring, 0);
}

ICHOR_RT_API int64_t ichor_sys_uring_peek_cqe(uint64_t ring, uint64_t out_buf) {
    if (ring == 0 || out_buf == 0) return -EINVAL;
    ichor_uring_ctx* ctx = (ichor_uring_ctx*)(uintptr_t)ring;
    uint32_t head = atomic_load_explicit(ctx->cq_head, memory_order_relaxed);
    uint32_t tail = atomic_load_explicit(ctx->cq_tail, memory_order_acquire);
    if (head == tail) return 0;
    struct io_uring_cqe* cqe = &ctx->cqes[head & *ctx->cq_ring_mask];
    int64_t* out = (int64_t*)(uintptr_t)out_buf;
    out[0] = (int64_t)cqe->user_data;
    out[1] = (int64_t)cqe->res;
    out[2] = (int64_t)cqe->flags;
    atomic_store_explicit(ctx->cq_head, head + 1, memory_order_release);
    return 1;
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
ICHOR_RT_API uint64_t ichor_sys_uring_create(int64_t entries) { (void)entries; ichor_tls_last_errno = ENOSYS; return 0; }
ICHOR_RT_API int64_t ichor_sys_uring_destroy(uint64_t ring) { (void)ring; return 0; }
ICHOR_RT_API int64_t ichor_sys_uring_register_buffers(uint64_t ring, uint64_t p, uint64_t l, int64_t c) { (void)ring;(void)p;(void)l;(void)c; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_unregister_buffers(uint64_t ring) { (void)ring; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_nop(uint64_t ring, uint64_t u) { (void)ring;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_read(uint64_t r, int64_t f, uint64_t b, int64_t l, int64_t o, uint64_t u) { (void)r;(void)f;(void)b;(void)l;(void)o;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_write(uint64_t r, int64_t f, uint64_t b, int64_t l, int64_t o, uint64_t u) { (void)r;(void)f;(void)b;(void)l;(void)o;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_readv(uint64_t r, int64_t f, uint64_t p, uint64_t l, int64_t c, int64_t o, uint64_t u) { (void)r;(void)f;(void)p;(void)l;(void)c;(void)o;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_writev(uint64_t r, int64_t f, uint64_t p, uint64_t l, int64_t c, int64_t o, uint64_t u) { (void)r;(void)f;(void)p;(void)l;(void)c;(void)o;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_read_fixed(uint64_t r, int64_t f, uint64_t b, int64_t l, int64_t o, int64_t i, uint64_t u) { (void)r;(void)f;(void)b;(void)l;(void)o;(void)i;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_prep_write_fixed(uint64_t r, int64_t f, uint64_t b, int64_t l, int64_t o, int64_t i, uint64_t u) { (void)r;(void)f;(void)b;(void)l;(void)o;(void)i;(void)u; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_submit(uint64_t r) { (void)r; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_submit_and_wait(uint64_t r, int64_t w) { (void)r;(void)w; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_peek_cqe(uint64_t r, uint64_t o) { (void)r;(void)o; return -ENOSYS; }
ICHOR_RT_API int64_t ichor_sys_uring_wait_cqe(uint64_t r, uint64_t o) { (void)r;(void)o; return -ENOSYS; }
#endif

/* ======================== Portable epoll / kqueue Poll Runtime ======================== */
#if defined(__linux__)

ICHOR_RT_API int64_t ichor_sys_poll_create(void) {
    int fd = epoll_create1(EPOLL_CLOEXEC);
    if (fd < 0) {
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return (int64_t)fd;
}

ICHOR_RT_API int64_t ichor_sys_poll_close(int64_t pfd) {
    return ichor_sys_close(pfd);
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
        ichor_tls_last_errno = errno;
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
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_sys_poll_del(int64_t pfd, int64_t fd) {
    if (epoll_ctl((int)pfd, EPOLL_CTL_DEL, (int)fd, NULL) < 0) {
        ichor_tls_last_errno = errno;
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
        ichor_tls_last_errno = errno;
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
        ichor_tls_last_errno = errno;
        return -errno;
    }
    return (int64_t)fd;
}

ICHOR_RT_API int64_t ichor_sys_poll_close(int64_t pfd) {
    return ichor_sys_close(pfd);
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
        ichor_tls_last_errno = errno;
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
        ichor_tls_last_errno = errno;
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
"#;
