/*
 * runtime/ichor_rt.c
 * Pragmatic Native / Platform API Interop Bridge for Ichor.
 *
 * Single source of truth for the C11/POSIX ABI (`ichor_rt_*`) consumed via
 * `extern "C"` by Ichor's standard library (`std/sys/ffi.ichor`, `std/mem.ichor`,
 * `std/env/mod.ichor`, `std/env/raw.ichor`, `std/fs/mod.ichor`, `std/fs/file.ichor`,
 * `std/io/stdio.ichor`, `std/process/mod.ichor`, `std/process/raw.ichor`),
 * by Rust codegen (`c_backend.rs`, `llvm_backend.rs`, `sys_runtime_c.rs`),
 * and by the self-hosted `.ichor` compiler (`compiler/`).
 */

#if defined(__APPLE__) && !defined(_DARWIN_C_SOURCE)
#define _DARWIN_C_SOURCE
#endif
#if !defined(__APPLE__) && !defined(_POSIX_C_SOURCE) && !defined(_GNU_SOURCE)
#define _POSIX_C_SOURCE 200809L
#endif
#if !defined(__APPLE__) && !defined(_DEFAULT_SOURCE) && !defined(_GNU_SOURCE)
#define _DEFAULT_SOURCE
#endif

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <locale.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#ifdef __APPLE__
#include <xlocale.h>
#endif
#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#else
#include <pthread.h>
#include <sched.h>
#ifdef __linux__
#include <sys/syscall.h>
extern long syscall(long number, ...);
#ifndef _GNU_SOURCE
extern double strtod_l(const char* nptr, char** endptr, locale_t loc);
#endif
#endif
#endif

static int ichor_rt_saved_argc = 0;
static char** ichor_rt_saved_argv = NULL;
static _Thread_local int64_t ichor_rt_saved_errno = 0;
static _Thread_local char ichor_rt_cwd_buf[4096];
static _Thread_local char ichor_rt_getenv_buf[8192];

#ifdef _WIN32
static SRWLOCK ichor_rt_env_lock = SRWLOCK_INIT;
static void ichor_rt_env_mutex_lock(void) {
    AcquireSRWLockExclusive(&ichor_rt_env_lock);
}
static void ichor_rt_env_mutex_unlock(void) {
    ReleaseSRWLockExclusive(&ichor_rt_env_lock);
}
#else
static pthread_mutex_t ichor_rt_env_lock = PTHREAD_MUTEX_INITIALIZER;
static void ichor_rt_env_mutex_lock(void) {
    (void)pthread_mutex_lock(&ichor_rt_env_lock);
}
static void ichor_rt_env_mutex_unlock(void) {
    (void)pthread_mutex_unlock(&ichor_rt_env_lock);
}
#endif

void ichor_rt_init_args(int argc, char** argv) {
    ichor_rt_saved_argc = argc;
    ichor_rt_saved_argv = argv;
}

void ichor_rt_set_last_errno(int64_t err) {
    ichor_rt_saved_errno = err;
}

/* --- Memory & raw buffer interop --- */

uint64_t ichor_rt_alloc(int64_t size) {
    if (size <= 0) return 0;
    void* p = malloc((size_t)size);
    return (uint64_t)(uintptr_t)p;
}

uint64_t ichor_rt_realloc(uint64_t ptr, int64_t new_size) {
    if (new_size <= 0) {
        if (ptr != 0) free((void*)(uintptr_t)ptr);
        return 0;
    }
    void* p = realloc((void*)(uintptr_t)ptr, (size_t)new_size);
    return (uint64_t)(uintptr_t)p;
}

void ichor_rt_free(uint64_t ptr) {
    if (ptr != 0) free((void*)(uintptr_t)ptr);
}

int64_t ichor_rt_read_u8(uint64_t ptr, int64_t idx) {
    if (ptr == 0 || idx < 0) return 0;
    return (int64_t)((const uint8_t*)(uintptr_t)ptr)[(size_t)idx];
}

void ichor_rt_write_u8(uint64_t ptr, int64_t idx, int64_t val) {
    if (ptr == 0 || idx < 0) return;
    ((uint8_t*)(uintptr_t)ptr)[(size_t)idx] = (uint8_t)val;
}

int64_t ichor_rt_read_i64(uint64_t ptr, int64_t idx) {
    if (ptr == 0 || idx < 0 || (uint64_t)idx > SIZE_MAX / sizeof(int64_t)) return 0;
    int64_t val = 0;
    memcpy(&val, (const uint8_t*)(uintptr_t)ptr + (size_t)idx * sizeof(int64_t), sizeof(int64_t));
    return val;
}

void ichor_rt_write_i64(uint64_t ptr, int64_t idx, int64_t val) {
    if (ptr == 0 || idx < 0 || (uint64_t)idx > SIZE_MAX / sizeof(int64_t)) return;
    memcpy((uint8_t*)(uintptr_t)ptr + (size_t)idx * sizeof(int64_t), &val, sizeof(int64_t));
}

uint64_t ichor_rt_read_u64(uint64_t ptr, int64_t idx) {
    if (ptr == 0 || idx < 0 || (uint64_t)idx > SIZE_MAX / sizeof(uint64_t)) return 0;
    uint64_t val = 0;
    memcpy(&val, (const uint8_t*)(uintptr_t)ptr + (size_t)idx * sizeof(uint64_t), sizeof(uint64_t));
    return val;
}

void ichor_rt_write_u64(uint64_t ptr, int64_t idx, uint64_t val) {
    if (ptr == 0 || idx < 0 || (uint64_t)idx > SIZE_MAX / sizeof(uint64_t)) return;
    memcpy((uint8_t*)(uintptr_t)ptr + (size_t)idx * sizeof(uint64_t), &val, sizeof(uint64_t));
}

void ichor_rt_memcpy(uint64_t dst, uint64_t src, int64_t len) {
    if (len > 0 && dst != 0 && src != 0) {
        memmove((void*)(uintptr_t)dst, (const void*)(uintptr_t)src, (size_t)len);
    }
}

void ichor_rt_memset(uint64_t dst, int64_t val, int64_t len) {
    if (len > 0 && dst != 0) {
        memset((void*)(uintptr_t)dst, (int)(val & 0xFF), (size_t)len);
    }
}

/* --- C-string interop helpers --- */

int64_t ichor_rt_cstr_len(const uint8_t* s) {
    if (s == NULL) return 0;
    return (int64_t)strlen((const char*)s);
}

uint64_t ichor_rt_cstr_ptr(const uint8_t* s) {
    return (uint64_t)(uintptr_t)s;
}

/* --- CLI arguments, environment variables, and working directory --- */

int64_t ichor_rt_argc(void) {
    return (int64_t)ichor_rt_saved_argc;
}

int64_t ichor_rt_argv_len(int64_t idx) {
    if (idx < 0 || idx >= (int64_t)ichor_rt_saved_argc || ichor_rt_saved_argv == NULL) {
        return -1;
    }
    const char* arg = ichor_rt_saved_argv[idx];
    if (arg == NULL) return -1;
    return (int64_t)strlen(arg);
}

uint64_t ichor_rt_argv_ptr(int64_t idx) {
    if (idx < 0 || idx >= (int64_t)ichor_rt_saved_argc || ichor_rt_saved_argv == NULL) {
        return 0;
    }
    const char* arg = ichor_rt_saved_argv[idx];
    if (arg == NULL) return 0;
    return (uint64_t)(uintptr_t)arg;
}

int64_t ichor_rt_argv_copy(int64_t idx, uint64_t dst, int64_t cap) {
    if (idx < 0 || idx >= (int64_t)ichor_rt_saved_argc || ichor_rt_saved_argv == NULL) {
        return -1;
    }
    const char* arg = ichor_rt_saved_argv[idx];
    if (arg == NULL) return -1;
    int64_t len = (int64_t)strlen(arg);
    if (len > cap) len = cap;
    if (len > 0 && dst != 0) {
        memcpy((void*)(uintptr_t)dst, arg, (size_t)len);
    }
    return len;
}

int64_t ichor_rt_getenv_len(uint64_t name_ptr, int64_t name_len) {
    if (name_ptr == 0 || name_len <= 0 || name_len >= 4096) return -1;
    char key[4096];
    memcpy(key, (const void*)(uintptr_t)name_ptr, (size_t)name_len);
    key[name_len] = '\0';
    ichor_rt_env_mutex_lock();
    const char* val = getenv(key);
    int64_t len = (val == NULL) ? -1 : (int64_t)strlen(val);
    ichor_rt_env_mutex_unlock();
    return len;
}

uint64_t ichor_rt_getenv_ptr(uint64_t name_ptr, int64_t name_len) {
    if (name_ptr == 0 || name_len <= 0 || name_len >= 4096) return 0;
    char key[4096];
    memcpy(key, (const void*)(uintptr_t)name_ptr, (size_t)name_len);
    key[name_len] = '\0';
    ichor_rt_env_mutex_lock();
    const char* val = getenv(key);
    if (val == NULL) {
        ichor_rt_env_mutex_unlock();
        return 0;
    }
    size_t len = strlen(val);
    if (len >= sizeof(ichor_rt_getenv_buf)) {
        len = sizeof(ichor_rt_getenv_buf) - 1;
    }
    if (len > 0) {
        memcpy(ichor_rt_getenv_buf, val, len);
    }
    ichor_rt_getenv_buf[len] = '\0';
    ichor_rt_env_mutex_unlock();
    return (uint64_t)(uintptr_t)ichor_rt_getenv_buf;
}

int64_t ichor_rt_setenv(uint64_t name_ptr, int64_t name_len, uint64_t val_ptr, int64_t val_len) {
    if (name_ptr == 0 || name_len <= 0 || name_len >= 4096 || val_len < 0 ||
        (val_ptr == 0 && val_len > 0)) {
        ichor_rt_saved_errno = EINVAL;
        return -EINVAL;
    }
    if ((uint64_t)val_len >= SIZE_MAX) {
        ichor_rt_saved_errno = ENOMEM;
        return -ENOMEM;
    }
    char key[4096];
    memcpy(key, (const void*)(uintptr_t)name_ptr, (size_t)name_len);
    key[name_len] = '\0';
    char* val = (char*)malloc((size_t)val_len + 1);
    if (val == NULL) {
        ichor_rt_saved_errno = ENOMEM;
        return -ENOMEM;
    }
    if (val_len > 0) {
        memcpy(val, (const void*)(uintptr_t)val_ptr, (size_t)val_len);
    }
    val[val_len] = '\0';
    ichor_rt_env_mutex_lock();
#ifdef _WIN32
    int rc = _putenv_s(key, val);
    int saved_err = (rc != 0) ? rc : 0;
#else
    int rc = setenv(key, val, 1);
    int saved_err = (rc != 0) ? errno : 0;
#endif
    ichor_rt_env_mutex_unlock();
    free(val);
    if (rc != 0) {
        ichor_rt_saved_errno = saved_err;
        return -saved_err;
    }
    return 0;
}

int64_t ichor_rt_getenv_copy(uint64_t name_ptr, int64_t name_len, uint64_t dst, int64_t cap) {
    if (name_ptr == 0 || name_len <= 0 || name_len >= 4096 || cap < 0) return -1;
    char key[4096];
    memcpy(key, (const void*)(uintptr_t)name_ptr, (size_t)name_len);
    key[name_len] = '\0';
    ichor_rt_env_mutex_lock();
    const char* val = getenv(key);
    if (val == NULL) {
        ichor_rt_env_mutex_unlock();
        return -1;
    }
    int64_t len = (int64_t)strlen(val);
    if (len > cap) len = cap;
    if (len > 0 && dst != 0) {
        memcpy((void*)(uintptr_t)dst, val, (size_t)len);
    }
    ichor_rt_env_mutex_unlock();
    return len;
}

int64_t ichor_rt_getcwd(uint64_t dst, int64_t cap) {
    if (dst == 0 || cap <= 1) return -1;
    char* res = getcwd((char*)(uintptr_t)dst, (size_t)cap);
    if (res == NULL) {
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    return (int64_t)strlen(res);
}

uint64_t ichor_rt_getcwd_ptr(void) {
    if (getcwd(ichor_rt_cwd_buf, sizeof(ichor_rt_cwd_buf)) == NULL) {
        ichor_rt_saved_errno = errno;
        return 0;
    }
    return (uint64_t)(uintptr_t)ichor_rt_cwd_buf;
}

int64_t ichor_rt_getcwd_len(void) {
    if (getcwd(ichor_rt_cwd_buf, sizeof(ichor_rt_cwd_buf)) == NULL) {
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    return (int64_t)strlen(ichor_rt_cwd_buf);
}

/* --- Process lifecycle & native command execution --- */

void ichor_rt_exit(int64_t code) {
    fflush(stdout);
    fflush(stderr);
    exit((int)code);
}

int64_t ichor_rt_exec(uint64_t cmd_ptr, int64_t cmd_len) {
    if (cmd_ptr == 0 || cmd_len <= 0) return -1;
    char* buf = (char*)malloc((size_t)cmd_len + 1);
    if (buf == NULL) return -ENOMEM;
    memcpy(buf, (const void*)(uintptr_t)cmd_ptr, (size_t)cmd_len);
    buf[cmd_len] = '\0';
    int status = system(buf);
    free(buf);
    if (status == -1) {
        ichor_rt_saved_errno = errno;
        return -1;
    }
    if (WIFEXITED(status)) {
        return (int64_t)WEXITSTATUS(status);
    }
    return -1;
}

int64_t ichor_rt_pid(void) {
    return (int64_t)getpid();
}

/* --- Filesystem & stdio --- */

int64_t ichor_rt_open(uint64_t path_ptr, int64_t path_len, int64_t flags, int64_t mode) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) {
        ichor_rt_saved_errno = EINVAL;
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
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    return (int64_t)fd;
}

int64_t ichor_rt_close(int64_t fd) {
    if (fd < 0) return -EBADF;
    if (close((int)fd) < 0) {
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    return 0;
}

int64_t ichor_rt_read(int64_t fd, uint64_t buf_ptr, int64_t len) {
    if (len < 0) return -EINVAL;
    if (len == 0) return 0;
    ssize_t n;
    do {
        n = read((int)fd, (void*)(uintptr_t)buf_ptr, (size_t)len);
    } while (n < 0 && errno == EINTR);
    if (n < 0) {
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    return (int64_t)n;
}

int64_t ichor_rt_write(int64_t fd, uint64_t buf_ptr, int64_t len) {
    if (len < 0) return -EINVAL;
    if (len == 0) return 0;
    ssize_t n;
    do {
        n = write((int)fd, (const void*)(uintptr_t)buf_ptr, (size_t)len);
    } while (n < 0 && errno == EINTR);
    if (n < 0) {
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    return (int64_t)n;
}

int64_t ichor_rt_file_size(int64_t fd) {
    struct stat st;
    if (fstat((int)fd, &st) < 0) {
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    return (int64_t)st.st_size;
}

int64_t ichor_rt_file_exists(uint64_t path_ptr, int64_t path_len) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) return 0;
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    struct stat st;
    if (stat(path_buf, &st) == 0 && S_ISREG(st.st_mode)) {
        return 1;
    }
    return 0;
}

int64_t ichor_rt_path_exists(uint64_t path_ptr, int64_t path_len) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) return 0;
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    struct stat st;
    return stat(path_buf, &st) == 0 ? 1 : 0;
}

int64_t ichor_rt_mkdir(uint64_t path_ptr, int64_t path_len, int64_t mode) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) {
        ichor_rt_saved_errno = EINVAL;
        return -EINVAL;
    }
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    if (mkdir(path_buf, (mode_t)(mode == 0 ? 0755 : mode)) < 0) {
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    return 0;
}

int64_t ichor_rt_remove(uint64_t path_ptr, int64_t path_len) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) {
        ichor_rt_saved_errno = EINVAL;
        return -EINVAL;
    }
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    if (remove(path_buf) < 0) {
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    return 0;
}

int64_t ichor_rt_unlink(uint64_t path_ptr, int64_t path_len) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) {
        ichor_rt_saved_errno = EINVAL;
        return -EINVAL;
    }
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    if (unlink(path_buf) < 0) {
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    return 0;
}

int64_t ichor_rt_last_errno(void) {
    return ichor_rt_saved_errno;
}

int64_t ichor_rt_clock_monotonic(uint64_t secs_out, uint64_t nanos_out) {
    if (secs_out == 0 || nanos_out == 0) {
        ichor_rt_saved_errno = EINVAL;
        return -EINVAL;
    }
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    *(int64_t*)(uintptr_t)secs_out = (int64_t)ts.tv_sec;
    *(int64_t*)(uintptr_t)nanos_out = (int64_t)ts.tv_nsec;
    return 0;
}

#ifdef _WIN32
static SRWLOCK ichor_rt_c_locale_lock = SRWLOCK_INIT;
static _locale_t ichor_rt_c_locale = NULL;
static _locale_t ichor_rt_get_c_locale(void) {
    AcquireSRWLockExclusive(&ichor_rt_c_locale_lock);
    if (ichor_rt_c_locale == NULL) {
        ichor_rt_c_locale = _create_locale(LC_NUMERIC, "C");
    }
    _locale_t loc = ichor_rt_c_locale;
    ReleaseSRWLockExclusive(&ichor_rt_c_locale_lock);
    return loc;
}
#else
static pthread_once_t ichor_rt_c_locale_once = PTHREAD_ONCE_INIT;
static locale_t ichor_rt_c_locale = (locale_t)0;
static void ichor_rt_init_c_locale(void) {
    ichor_rt_c_locale = newlocale(LC_NUMERIC_MASK, "C", (locale_t)0);
}
static locale_t ichor_rt_get_c_locale(void) {
    (void)pthread_once(&ichor_rt_c_locale_once, ichor_rt_init_c_locale);
    return ichor_rt_c_locale;
}
#endif

int64_t ichor_rt_parse_f64(uint64_t ptr, int64_t len, uint64_t out_val) {
    if (ptr == 0 || out_val == 0 || len <= 0 || len > 1024) {
        ichor_rt_saved_errno = EINVAL;
        return -EINVAL;
    }
    char buf[1025];
    memcpy(buf, (const void*)(uintptr_t)ptr, (size_t)len);
    buf[len] = '\0';

    char* endptr = NULL;
    errno = 0;
#ifdef _WIN32
    _locale_t loc = ichor_rt_get_c_locale();
    if (loc == NULL) {
        ichor_rt_saved_errno = ENOMEM;
        return -ENOMEM;
    }
    double val = _strtod_l(buf, &endptr, loc);
#else
    locale_t loc = ichor_rt_get_c_locale();
    if (loc == (locale_t)0) {
        ichor_rt_saved_errno = ENOMEM;
        return -ENOMEM;
    }
    double val = strtod_l(buf, &endptr, loc);
#endif
    if (endptr != buf + len) {
        ichor_rt_saved_errno = EINVAL;
        return -EINVAL;
    }
    uint64_t bits = 0;
    memcpy(&bits, &val, sizeof(bits));
    if ((bits & 0x7ff0000000000000ULL) == 0x7ff0000000000000ULL
        && (bits & 0x000fffffffffffffULL) != 0ULL) {
        ichor_rt_saved_errno = EINVAL;
        return -EINVAL;
    }
    memcpy((void*)(uintptr_t)out_val, &val, sizeof(double));
    return 0;
}

/* --- Directory traversal, terminal detection, and fast byte scanning --- */

uint64_t ichor_rt_dir_open(uint64_t path_ptr, int64_t path_len) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) {
        ichor_rt_saved_errno = EINVAL;
        return 0;
    }
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    DIR* d = opendir(path_buf);
    if (d == NULL) {
        ichor_rt_saved_errno = errno;
        return 0;
    }
    return (uint64_t)(uintptr_t)d;
}

int64_t ichor_rt_dir_next(uint64_t dir_handle, uint64_t name_buf, int64_t name_cap, uint64_t type_out) {
    if (dir_handle == 0 || name_buf == 0 || name_cap <= 0) {
        ichor_rt_saved_errno = EINVAL;
        return -1;
    }
    DIR* d = (DIR*)(uintptr_t)dir_handle;
    errno = 0;
    struct dirent* ent = readdir(d);
    if (ent == NULL) {
        if (errno != 0) {
            ichor_rt_saved_errno = errno;
            return -1;
        }
        return 0;
    }
    size_t len = strlen(ent->d_name);
    if ((int64_t)len > name_cap) {
        len = (size_t)name_cap;
    }
    if (len > 0) {
        memcpy((void*)(uintptr_t)name_buf, ent->d_name, len);
    }
    if (type_out != 0) {
        int64_t kind = 0;
#ifdef DT_REG
        if (ent->d_type == DT_REG) kind = 1;
        else if (ent->d_type == DT_DIR) kind = 2;
        else if (ent->d_type == DT_LNK) kind = 3;
#endif
        *(int64_t*)(uintptr_t)type_out = kind;
    }
    return (int64_t)len;
}

void ichor_rt_dir_close(uint64_t dir_handle) {
    if (dir_handle != 0) {
        closedir((DIR*)(uintptr_t)dir_handle);
    }
}

int64_t ichor_rt_is_dir(uint64_t path_ptr, int64_t path_len) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) return 0;
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    struct stat st;
    if (stat(path_buf, &st) == 0 && S_ISDIR(st.st_mode)) {
        return 1;
    }
    return 0;
}

int64_t ichor_rt_is_symlink(uint64_t path_ptr, int64_t path_len) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) return 0;
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    struct stat st;
    if (lstat(path_buf, &st) == 0 && S_ISLNK(st.st_mode)) {
        return 1;
    }
    return 0;
}

int64_t ichor_rt_isatty(int64_t fd) {
    if (fd < 0) return 0;
    return isatty((int)fd) ? 1 : 0;
}

int64_t ichor_rt_openat(int64_t dirfd, uint64_t path_ptr, int64_t path_len, int64_t is_dir) {
    if (path_ptr == 0 || path_len <= 0 || path_len >= 4096) {
        ichor_rt_saved_errno = EINVAL;
        return -EINVAL;
    }
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
#ifdef _WIN32
    (void)dirfd;
    (void)is_dir;
    int fd = open(path_buf, O_RDONLY);
#else
    int dfd = (dirfd < 0) ? AT_FDCWD : (int)dirfd;
    int oflags = O_RDONLY;
#ifdef O_CLOEXEC
    oflags |= O_CLOEXEC;
#endif
#ifdef O_DIRECTORY
    if (is_dir != 0) oflags |= O_DIRECTORY;
#endif
    int fd = openat(dfd, path_buf, oflags);
#endif
    if (fd < 0) {
        ichor_rt_saved_errno = errno;
        return -errno;
    }
    return (int64_t)fd;
}

#ifdef __linux__
struct ichor_linux_dirent64 {
    uint64_t d_ino;
    int64_t  d_off;
    uint16_t d_reclen;
    uint8_t  d_type;
    char     d_name[];
};
#endif

int64_t ichor_rt_dir_read_batch(
    int64_t dirfd,
    uint64_t raw_buf,
    int64_t raw_cap,
    uint64_t offs_out,
    uint64_t lens_out,
    uint64_t kinds_out,
    int64_t max_entries,
    int64_t hidden,
    uint64_t flags_out
) {
#if defined(__linux__) && defined(SYS_getdents64)
    if (dirfd < 0 || raw_buf == 0 || raw_cap < 4096 || offs_out == 0 || lens_out == 0 || kinds_out == 0 || max_entries <= 0) {
        ichor_rt_saved_errno = EINVAL;
        return -EINVAL;
    }
    uint8_t* base = (uint8_t*)(uintptr_t)raw_buf;
    int64_t* offs = (int64_t*)(uintptr_t)offs_out;
    int64_t* lens = (int64_t*)(uintptr_t)lens_out;
    int64_t* kinds = (int64_t*)(uintptr_t)kinds_out;
    int64_t used = 0;
    int64_t count = 0;
    int64_t flags = 0;
    int more = 0;

    while (raw_cap - used >= 4096) {
        int64_t avail = raw_cap - used;
        int64_t max_possible = avail / 24;
        if (count + max_possible > max_entries) {
            int64_t allowed = (max_entries - count) * 24;
            if (allowed < 4096) {
                more = 1;
                break;
            }
            avail = allowed;
        }
        long nread = syscall(SYS_getdents64, (int)dirfd, base + used, (size_t)avail);
        if (nread < 0) {
            if (errno == EINTR) continue;
            ichor_rt_saved_errno = errno;
            return -errno;
        }
        if (nread == 0) {
            more = 0;
            break;
        }
        int64_t bpos = 0;
        while (bpos < (int64_t)nread) {
            const struct ichor_linux_dirent64* d = (const struct ichor_linux_dirent64*)(base + used + bpos);
            uint16_t reclen = d->d_reclen;
            if (reclen == 0) break;
            bpos += (int64_t)reclen;
            const char* name = d->d_name;
            uint8_t c0 = (uint8_t)name[0];
            if (c0 == '.') {
                if (name[1] == '\0') continue;
                if (name[1] == '.' && name[2] == '\0') continue;
                if (strcmp(name, ".gitignore") == 0) {
                    flags |= 1;
                } else if (strcmp(name, ".ignore") == 0) {
                    flags |= 2;
                } else if (strcmp(name, ".git") == 0) {
                    continue;
                }
                if (!hidden) continue;
            }
            uint8_t dt = d->d_type;
#ifdef DT_LNK
            if (dt == DT_LNK) continue;
#endif
            int64_t kind = 0;
#ifdef DT_REG
            if (dt == DT_REG) kind = 1;
            else if (dt == DT_DIR) kind = 2;
#endif
            size_t nlen = strlen(name);
            offs[count] = (int64_t)((const uint8_t*)name - base);
            lens[count] = (int64_t)nlen;
            kinds[count] = kind;
            count++;
        }
        used += (int64_t)nread;
        if (raw_cap - used < 4096) {
            more = 1;
            break;
        }
    }
    if (more) {
        flags |= 4;
    }
    if (flags_out != 0) {
        *(int64_t*)(uintptr_t)flags_out = flags;
    }
    return count;
#else
    (void)dirfd; (void)raw_buf; (void)raw_cap;
    (void)offs_out; (void)lens_out; (void)kinds_out;
    (void)max_entries; (void)hidden; (void)flags_out;
    return -ENOSYS;
#endif
}

void ichor_rt_thread_yield(void) {
#ifndef _WIN32
    sched_yield();
#endif
}

#if defined(__AVX2__) || (defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__)))
#include <immintrin.h>
#elif defined(__SSE2__)
#include <emmintrin.h>
#elif defined(__ARM_NEON)
#include <arm_neon.h>
#endif

#if defined(__x86_64__) && !defined(__AVX2__) && (defined(__GNUC__) || defined(__clang__))
#define ICHOR_RT_RUNTIME_AVX2 1
static int ichor_rt_avx2_cached = -1;
static inline int ichor_rt_has_avx2(void) {
    int v = __atomic_load_n(&ichor_rt_avx2_cached, __ATOMIC_RELAXED);
    if (__builtin_expect(v < 0, 0)) {
        __builtin_cpu_init();
        v = __builtin_cpu_supports("avx2") ? 1 : 0;
        __atomic_store_n(&ichor_rt_avx2_cached, v, __ATOMIC_RELAXED);
    }
    return v;
}
#endif

static inline int ichor_rt_ctz32(uint32_t m) {
#if defined(__GNUC__) || defined(__clang__)
    return __builtin_ctz(m);
#else
    int c = 0;
    while ((m & 1u) == 0u) { m >>= 1; c++; }
    return c;
#endif
}

static inline int ichor_rt_clz32(uint32_t m) {
#if defined(__GNUC__) || defined(__clang__)
    return __builtin_clz(m);
#else
    int c = 0;
    for (int i = 31; i >= 0; i--) {
        if ((m & (1u << i)) != 0u) return 31 - i;
        c++;
    }
    return c;
#endif
}

int64_t ichor_rt_memchr(uint64_t hay, int64_t hay_len, int64_t byte_val) {
    if (hay == 0 || hay_len <= 0) return -1;
    const uint8_t* base = (const uint8_t*)(uintptr_t)hay;
    const void* found = memchr(base, (int)(byte_val & 0xFF), (size_t)hay_len);
    if (found == NULL) return -1;
    return (int64_t)((const uint8_t*)found - base);
}

#if defined(ICHOR_RT_RUNTIME_AVX2)
__attribute__((target("avx2")))
static int64_t ichor_rt_memrchr_avx2(const uint8_t* base, int64_t hay_len, uint8_t target) {
    int64_t i = hay_len;
    __m256i vtarget = _mm256_set1_epi8((char)target);
    while (i >= 32) {
        i -= 32;
        __m256i chunk = _mm256_loadu_si256((const __m256i*)(base + i));
        uint32_t m = (uint32_t)_mm256_movemask_epi8(_mm256_cmpeq_epi8(chunk, vtarget));
        if (m != 0u) {
            return i + (31 - ichor_rt_clz32(m));
        }
    }
    for (int64_t j = i - 1; j >= 0; j--) {
        if (base[j] == target) return j;
    }
    return -1;
}
#endif

int64_t ichor_rt_memrchr(uint64_t hay, int64_t hay_len, int64_t byte_val) {
    if (hay == 0 || hay_len <= 0) return -1;
    const uint8_t* base = (const uint8_t*)(uintptr_t)hay;
    uint8_t target = (uint8_t)(byte_val & 0xFF);
#if defined(ICHOR_RT_RUNTIME_AVX2)
    if (hay_len >= 32 && ichor_rt_has_avx2()) {
        return ichor_rt_memrchr_avx2(base, hay_len, target);
    }
#endif
    int64_t i = hay_len;
#if defined(__AVX2__)
    if (i >= 32) {
        __m256i vtarget = _mm256_set1_epi8((char)target);
        while (i >= 32) {
            i -= 32;
            __m256i chunk = _mm256_loadu_si256((const __m256i*)(base + i));
            uint32_t m = (uint32_t)_mm256_movemask_epi8(_mm256_cmpeq_epi8(chunk, vtarget));
            if (m != 0u) {
                return i + (31 - ichor_rt_clz32(m));
            }
        }
    }
#elif defined(__SSE2__)
    if (i >= 16) {
        __m128i vtarget = _mm_set1_epi8((char)target);
        while (i >= 16) {
            i -= 16;
            __m128i chunk = _mm_loadu_si128((const __m128i*)(base + i));
            uint32_t m = (uint32_t)_mm_movemask_epi8(_mm_cmpeq_epi8(chunk, vtarget));
            if (m != 0u) {
                return i + (31 - ichor_rt_clz32(m));
            }
        }
    }
#endif
    for (int64_t j = i - 1; j >= 0; j--) {
        if (base[j] == target) return j;
    }
    return -1;
}

int64_t ichor_rt_memcmp(uint64_t a, uint64_t b, int64_t len) {
    if (len <= 0) return 0;
    if (a == 0 || b == 0) return (a < b) ? -1 : (a > b ? 1 : 0);
    return (int64_t)memcmp((const void*)(uintptr_t)a, (const void*)(uintptr_t)b, (size_t)len);
}

#if defined(ICHOR_RT_RUNTIME_AVX2)
__attribute__((target("avx2")))
static int64_t ichor_rt_memmem_avx2(const uint8_t* h, size_t max_start, const uint8_t* n, size_t nlen) {
    uint8_t first = n[0];
    uint8_t last = n[nlen - 1];
    size_t off2 = nlen - 1;
    size_t pos = 0;
    __m256i vfirst = _mm256_set1_epi8((char)first);
    __m256i vlast = _mm256_set1_epi8((char)last);
    while (pos + 32 <= max_start + 1) {
        __m256i b0 = _mm256_loadu_si256((const __m256i*)(h + pos));
        __m256i b1 = _mm256_loadu_si256((const __m256i*)(h + pos + off2));
        __m256i eq = _mm256_and_si256(_mm256_cmpeq_epi8(b0, vfirst), _mm256_cmpeq_epi8(b1, vlast));
        uint32_t m = (uint32_t)_mm256_movemask_epi8(eq);
        while (m != 0u) {
            int bit = ichor_rt_ctz32(m);
            size_t idx = pos + (size_t)bit;
            if (nlen == 2 || (nlen == 3 ? h[idx + 1] == n[1] : memcmp(h + idx + 1, n + 1, nlen - 2) == 0)) {
                return (int64_t)idx;
            }
            m &= (m - 1u);
        }
        pos += 32;
    }
    while (pos <= max_start) {
        const uint8_t* hit = (const uint8_t*)memchr(h + pos, (int)first, max_start - pos + 1);
        if (hit == NULL) return -1;
        size_t idx = (size_t)(hit - h);
        if (h[idx + off2] == last) {
            if (nlen == 2 || (nlen == 3 ? h[idx + 1] == n[1] : memcmp(h + idx + 1, n + 1, nlen - 2) == 0)) {
                return (int64_t)idx;
            }
        }
        pos = idx + 1;
    }
    return -1;
}
#endif

int64_t ichor_rt_memmem(uint64_t hay, int64_t hay_len, uint64_t needle, int64_t needle_len) {
    if (needle_len <= 0) return 0;
    if (hay == 0 || needle == 0 || hay_len < needle_len) return -1;
    const uint8_t* h = (const uint8_t*)(uintptr_t)hay;
    const uint8_t* n = (const uint8_t*)(uintptr_t)needle;
    if (needle_len == 1) {
        const void* f = memchr(h, (int)n[0], (size_t)hay_len);
        return f ? (int64_t)((const uint8_t*)f - h) : -1;
    }
    size_t nlen = (size_t)needle_len;
    size_t max_start = (size_t)(hay_len - needle_len);
#if defined(ICHOR_RT_RUNTIME_AVX2)
    if (max_start + 1 >= 32 && ichor_rt_has_avx2()) {
        return ichor_rt_memmem_avx2(h, max_start, n, nlen);
    }
#endif
    uint8_t first = n[0];
    uint8_t last = n[needle_len - 1];
    size_t off2 = nlen - 1;
    size_t pos = 0;

#if defined(__AVX2__)
    if (max_start + 1 >= 32) {
        __m256i vfirst = _mm256_set1_epi8((char)first);
        __m256i vlast = _mm256_set1_epi8((char)last);
        while (pos + 32 <= max_start + 1) {
            __m256i b0 = _mm256_loadu_si256((const __m256i*)(h + pos));
            __m256i b1 = _mm256_loadu_si256((const __m256i*)(h + pos + off2));
            __m256i eq = _mm256_and_si256(_mm256_cmpeq_epi8(b0, vfirst), _mm256_cmpeq_epi8(b1, vlast));
            uint32_t m = (uint32_t)_mm256_movemask_epi8(eq);
            while (m != 0u) {
                int bit = ichor_rt_ctz32(m);
                size_t idx = pos + (size_t)bit;
                if (nlen == 2 || (nlen == 3 ? h[idx + 1] == n[1] : memcmp(h + idx + 1, n + 1, nlen - 2) == 0)) {
                    return (int64_t)idx;
                }
                m &= (m - 1u);
            }
            pos += 32;
        }
    }
#elif defined(__SSE2__)
    if (max_start + 1 >= 16) {
        __m128i vfirst = _mm_set1_epi8((char)first);
        __m128i vlast = _mm_set1_epi8((char)last);
        while (pos + 16 <= max_start + 1) {
            __m128i b0 = _mm_loadu_si128((const __m128i*)(h + pos));
            __m128i b1 = _mm_loadu_si128((const __m128i*)(h + pos + off2));
            __m128i eq = _mm_and_si128(_mm_cmpeq_epi8(b0, vfirst), _mm_cmpeq_epi8(b1, vlast));
            uint32_t m = (uint32_t)_mm_movemask_epi8(eq);
            while (m != 0u) {
                int bit = ichor_rt_ctz32(m);
                size_t idx = pos + (size_t)bit;
                if (nlen == 2 || (nlen == 3 ? h[idx + 1] == n[1] : memcmp(h + idx + 1, n + 1, nlen - 2) == 0)) {
                    return (int64_t)idx;
                }
                m &= (m - 1u);
            }
            pos += 16;
        }
    }
#elif defined(__ARM_NEON)
    if (max_start + 1 >= 16) {
        uint8x16_t vfirst = vdupq_n_u8(first);
        uint8x16_t vlast = vdupq_n_u8(last);
        while (pos + 16 <= max_start + 1) {
            uint8x16_t b0 = vld1q_u8(h + pos);
            uint8x16_t b1 = vld1q_u8(h + pos + off2);
            uint8x16_t eq = vandq_u8(vceqq_u8(b0, vfirst), vceqq_u8(b1, vlast));
            uint64x2_t eq64 = vreinterpretq_u64_u8(eq);
            if ((vgetq_lane_u64(eq64, 0) | vgetq_lane_u64(eq64, 1)) != 0ULL) {
                for (size_t b = 0; b < 16; b++) {
                    size_t idx = pos + b;
                    if (h[idx] == first && h[idx + off2] == last) {
                        if (nlen == 2 || (nlen == 3 ? h[idx + 1] == n[1] : memcmp(h + idx + 1, n + 1, nlen - 2) == 0)) {
                            return (int64_t)idx;
                        }
                    }
                }
            }
            pos += 16;
        }
    }
#endif

    while (pos <= max_start) {
        const uint8_t* hit = (const uint8_t*)memchr(h + pos, (int)first, max_start - pos + 1);
        if (hit == NULL) return -1;
        size_t idx = (size_t)(hit - h);
        if (h[idx + off2] == last) {
            if (nlen == 2 || (nlen == 3 ? h[idx + 1] == n[1] : memcmp(h + idx + 1, n + 1, nlen - 2) == 0)) {
                return (int64_t)idx;
            }
        }
        pos = idx + 1;
    }
    return -1;
}

static inline uint8_t ichor_rt_ascii_lower(uint8_t c) {
    return (c >= 'A' && c <= 'Z') ? (uint8_t)(c + 32) : c;
}

static inline int ichor_rt_ci_verify(const uint8_t* h, const uint8_t* n, size_t nlen) {
    for (size_t k = 1; k + 1 < nlen; k++) {
        if (ichor_rt_ascii_lower(h[k]) != ichor_rt_ascii_lower(n[k])) {
            return 0;
        }
    }
    return 1;
}

#if defined(ICHOR_RT_RUNTIME_AVX2)
__attribute__((target("avx2")))
static int64_t ichor_rt_memmem_ci_avx2(
    const uint8_t* h, size_t max_start, const uint8_t* n, size_t nlen,
    uint8_t first_lo, uint8_t last_lo, uint8_t mask0_b, uint8_t mask1_b
) {
    size_t off2 = nlen - 1;
    size_t pos = 0;
    __m256i vpat0 = _mm256_set1_epi8((char)first_lo);
    __m256i vpat1 = _mm256_set1_epi8((char)last_lo);
    __m256i vmask0 = _mm256_set1_epi8((char)mask0_b);
    __m256i vmask1 = _mm256_set1_epi8((char)mask1_b);
    while (pos + 32 <= max_start + 1) {
        __m256i b0 = _mm256_or_si256(_mm256_loadu_si256((const __m256i*)(h + pos)), vmask0);
        __m256i b1 = _mm256_or_si256(_mm256_loadu_si256((const __m256i*)(h + pos + off2)), vmask1);
        __m256i eq = _mm256_and_si256(_mm256_cmpeq_epi8(b0, vpat0), _mm256_cmpeq_epi8(b1, vpat1));
        uint32_t m = (uint32_t)_mm256_movemask_epi8(eq);
        while (m != 0u) {
            int bit = ichor_rt_ctz32(m);
            size_t idx = pos + (size_t)bit;
            if (nlen <= 2 || ichor_rt_ci_verify(h + idx, n, nlen)) {
                return (int64_t)idx;
            }
            m &= (m - 1u);
        }
        pos += 32;
    }
    for (; pos <= max_start; pos++) {
        if (((h[pos] | mask0_b) == first_lo) && ((h[pos + off2] | mask1_b) == last_lo)) {
            if (nlen <= 2 || ichor_rt_ci_verify(h + pos, n, nlen)) {
                return (int64_t)pos;
            }
        }
    }
    return -1;
}
#endif

int64_t ichor_rt_memmem_ci(uint64_t hay, int64_t hay_len, uint64_t needle_lower, int64_t needle_len) {
    if (needle_len <= 0) return 0;
    if (hay == 0 || needle_lower == 0 || hay_len < needle_len) return -1;
    const uint8_t* h = (const uint8_t*)(uintptr_t)hay;
    const uint8_t* n = (const uint8_t*)(uintptr_t)needle_lower;
    size_t nlen = (size_t)needle_len;
    size_t off2 = nlen - 1;
    size_t max_start = (size_t)(hay_len - needle_len);

    uint8_t first_lo = ichor_rt_ascii_lower(n[0]);
    uint8_t last_lo = ichor_rt_ascii_lower(n[off2]);
    uint8_t mask0_b = (first_lo >= 'a' && first_lo <= 'z') ? 0x20u : 0x00u;
    uint8_t mask1_b = (last_lo >= 'a' && last_lo <= 'z') ? 0x20u : 0x00u;
#if defined(ICHOR_RT_RUNTIME_AVX2)
    if (max_start + 1 >= 32 && ichor_rt_has_avx2()) {
        return ichor_rt_memmem_ci_avx2(h, max_start, n, nlen, first_lo, last_lo, mask0_b, mask1_b);
    }
#endif
    size_t pos = 0;

#if defined(__AVX2__)
    if (max_start + 1 >= 32) {
        __m256i vpat0 = _mm256_set1_epi8((char)first_lo);
        __m256i vpat1 = _mm256_set1_epi8((char)last_lo);
        __m256i vmask0 = _mm256_set1_epi8((char)mask0_b);
        __m256i vmask1 = _mm256_set1_epi8((char)mask1_b);
        while (pos + 32 <= max_start + 1) {
            __m256i b0 = _mm256_or_si256(_mm256_loadu_si256((const __m256i*)(h + pos)), vmask0);
            __m256i b1 = _mm256_or_si256(_mm256_loadu_si256((const __m256i*)(h + pos + off2)), vmask1);
            __m256i eq = _mm256_and_si256(_mm256_cmpeq_epi8(b0, vpat0), _mm256_cmpeq_epi8(b1, vpat1));
            uint32_t m = (uint32_t)_mm256_movemask_epi8(eq);
            while (m != 0u) {
                int bit = ichor_rt_ctz32(m);
                size_t idx = pos + (size_t)bit;
                if (nlen <= 2 || ichor_rt_ci_verify(h + idx, n, nlen)) {
                    return (int64_t)idx;
                }
                m &= (m - 1u);
            }
            pos += 32;
        }
    }
#elif defined(__SSE2__)
    if (max_start + 1 >= 16) {
        __m128i vpat0 = _mm_set1_epi8((char)first_lo);
        __m128i vpat1 = _mm_set1_epi8((char)last_lo);
        __m128i vmask0 = _mm_set1_epi8((char)mask0_b);
        __m128i vmask1 = _mm_set1_epi8((char)mask1_b);
        while (pos + 16 <= max_start + 1) {
            __m128i b0 = _mm_or_si128(_mm_loadu_si128((const __m128i*)(h + pos)), vmask0);
            __m128i b1 = _mm_or_si128(_mm_loadu_si128((const __m128i*)(h + pos + off2)), vmask1);
            __m128i eq = _mm_and_si128(_mm_cmpeq_epi8(b0, vpat0), _mm_cmpeq_epi8(b1, vpat1));
            uint32_t m = (uint32_t)_mm_movemask_epi8(eq);
            while (m != 0u) {
                int bit = ichor_rt_ctz32(m);
                size_t idx = pos + (size_t)bit;
                if (nlen <= 2 || ichor_rt_ci_verify(h + idx, n, nlen)) {
                    return (int64_t)idx;
                }
                m &= (m - 1u);
            }
            pos += 16;
        }
    }
#elif defined(__ARM_NEON)
    if (max_start + 1 >= 16) {
        uint8x16_t vpat0 = vdupq_n_u8(first_lo);
        uint8x16_t vpat1 = vdupq_n_u8(last_lo);
        uint8x16_t vmask0 = vdupq_n_u8(mask0_b);
        uint8x16_t vmask1 = vdupq_n_u8(mask1_b);
        while (pos + 16 <= max_start + 1) {
            uint8x16_t b0 = vorrq_u8(vld1q_u8(h + pos), vmask0);
            uint8x16_t b1 = vorrq_u8(vld1q_u8(h + pos + off2), vmask1);
            uint8x16_t eq = vandq_u8(vceqq_u8(b0, vpat0), vceqq_u8(b1, vpat1));
            uint64x2_t eq64 = vreinterpretq_u64_u8(eq);
            if ((vgetq_lane_u64(eq64, 0) | vgetq_lane_u64(eq64, 1)) != 0ULL) {
                for (size_t b = 0; b < 16; b++) {
                    size_t idx = pos + b;
                    if (((h[idx] | mask0_b) == first_lo) && ((h[idx + off2] | mask1_b) == last_lo)) {
                        if (nlen <= 2 || ichor_rt_ci_verify(h + idx, n, nlen)) {
                            return (int64_t)idx;
                        }
                    }
                }
            }
            pos += 16;
        }
    }
#else
    /* Portable 64-bit SWAR two-byte prefilter */
    uint64_t pat0_8 = (uint64_t)first_lo * 0x0101010101010101ULL;
    uint64_t pat1_8 = (uint64_t)last_lo * 0x0101010101010101ULL;
    uint64_t mask0_8 = (uint64_t)mask0_b * 0x0101010101010101ULL;
    uint64_t mask1_8 = (uint64_t)mask1_b * 0x0101010101010101ULL;
    while (pos + 8 <= max_start + 1) {
        uint64_t w0 = 0, w1 = 0;
        memcpy(&w0, h + pos, 8);
        memcpy(&w1, h + pos + off2, 8);
        uint64_t x0 = (w0 | mask0_8) ^ pat0_8;
        uint64_t x1 = (w1 | mask1_8) ^ pat1_8;
        uint64_t z0 = (x0 - 0x0101010101010101ULL) & ~x0 & 0x8080808080808080ULL;
        uint64_t z1 = (x1 - 0x0101010101010101ULL) & ~x1 & 0x8080808080808080ULL;
        if ((z0 & z1) != 0ULL) {
            for (size_t b = 0; b < 8; b++) {
                size_t idx = pos + b;
                if (((h[idx] | mask0_b) == first_lo) && ((h[idx + off2] | mask1_b) == last_lo)) {
                    if (nlen <= 2 || ichor_rt_ci_verify(h + idx, n, nlen)) {
                        return (int64_t)idx;
                    }
                }
            }
        }
        pos += 8;
    }
#endif

    for (; pos <= max_start; pos++) {
        if (((h[pos] | mask0_b) == first_lo) && ((h[pos + off2] | mask1_b) == last_lo)) {
            if (nlen <= 2 || ichor_rt_ci_verify(h + pos, n, nlen)) {
                return (int64_t)pos;
            }
        }
    }
    return -1;
}

#if defined(ICHOR_RT_RUNTIME_AVX2)
__attribute__((target("avx2")))
static int64_t ichor_rt_count_byte_avx2(const uint8_t* p, size_t rem, uint8_t target) {
    int64_t count = 0;
    __m256i vtarget = _mm256_set1_epi8((char)target);
    __m256i vzero = _mm256_setzero_si256();
    while (rem >= 32) {
        size_t chunk_iters = rem / 32;
        if (chunk_iters > 255) chunk_iters = 255;
        __m256i acc = _mm256_setzero_si256();
        for (size_t k = 0; k < chunk_iters; k++) {
            __m256i v = _mm256_loadu_si256((const __m256i*)p);
            acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(v, vtarget));
            p += 32;
        }
        rem -= chunk_iters * 32;
        __m256i sad = _mm256_sad_epu8(acc, vzero);
        __m128i lo = _mm256_castsi256_si128(sad);
        __m128i hi = _mm256_extracti128_si256(sad, 1);
        __m128i sum = _mm_add_epi64(lo, hi);
        count += (int64_t)(uint32_t)_mm_cvtsi128_si32(sum)
               + (int64_t)(uint32_t)_mm_cvtsi128_si32(_mm_srli_si128(sum, 8));
    }
    for (size_t i = 0; i < rem; i++) {
        if (p[i] == target) count++;
    }
    return count;
}
#endif

int64_t ichor_rt_count_byte(uint64_t hay, int64_t hay_len, int64_t byte_val) {
    if (hay == 0 || hay_len <= 0) return 0;
    const uint8_t* p = (const uint8_t*)(uintptr_t)hay;
    size_t rem = (size_t)hay_len;
    uint8_t target = (uint8_t)(byte_val & 0xFF);
#if defined(ICHOR_RT_RUNTIME_AVX2)
    if (rem >= 32 && ichor_rt_has_avx2()) {
        return ichor_rt_count_byte_avx2(p, rem, target);
    }
#endif
    int64_t count = 0;

#if defined(__AVX2__)
    if (rem >= 32) {
        __m256i vtarget = _mm256_set1_epi8((char)target);
        __m256i vzero = _mm256_setzero_si256();
        while (rem >= 32) {
            size_t chunk_iters = rem / 32;
            if (chunk_iters > 255) chunk_iters = 255;
            __m256i acc = _mm256_setzero_si256();
            for (size_t k = 0; k < chunk_iters; k++) {
                __m256i v = _mm256_loadu_si256((const __m256i*)p);
                acc = _mm256_sub_epi8(acc, _mm256_cmpeq_epi8(v, vtarget));
                p += 32;
            }
            rem -= chunk_iters * 32;
            __m256i sad = _mm256_sad_epu8(acc, vzero);
            __m128i lo = _mm256_castsi256_si128(sad);
            __m128i hi = _mm256_extracti128_si256(sad, 1);
            __m128i sum = _mm_add_epi64(lo, hi);
            count += (int64_t)(uint32_t)_mm_cvtsi128_si32(sum)
                   + (int64_t)(uint32_t)_mm_cvtsi128_si32(_mm_srli_si128(sum, 8));
        }
    }
#elif defined(__SSE2__)
    if (rem >= 16) {
        __m128i vtarget = _mm_set1_epi8((char)target);
        __m128i vzero = _mm_setzero_si128();
        while (rem >= 16) {
            size_t chunk_iters = rem / 16;
            if (chunk_iters > 255) chunk_iters = 255;
            __m128i acc = _mm_setzero_si128();
            for (size_t k = 0; k < chunk_iters; k++) {
                __m128i v = _mm_loadu_si128((const __m128i*)p);
                acc = _mm_sub_epi8(acc, _mm_cmpeq_epi8(v, vtarget));
                p += 16;
            }
            rem -= chunk_iters * 16;
            __m128i sad = _mm_sad_epu8(acc, vzero);
            count += (int64_t)(uint32_t)_mm_cvtsi128_si32(sad)
                   + (int64_t)(uint32_t)_mm_cvtsi128_si32(_mm_srli_si128(sad, 8));
        }
    }
#elif defined(__ARM_NEON)
    if (rem >= 16) {
        uint8x16_t vtarget = vdupq_n_u8(target);
        while (rem >= 16) {
            size_t chunk_iters = rem / 16;
            if (chunk_iters > 255) chunk_iters = 255;
            uint8x16_t acc = vdupq_n_u8(0);
            for (size_t k = 0; k < chunk_iters; k++) {
                uint8x16_t v = vld1q_u8(p);
                acc = vsubq_u8(acc, vceqq_u8(v, vtarget));
                p += 16;
            }
            rem -= chunk_iters * 16;
            count += (int64_t)vaddlvq_u8(acc);
        }
    }
#else
    uint64_t pat8 = (uint64_t)target * 0x0101010101010101ULL;
    while (rem >= 8) {
        uint64_t w = 0;
        memcpy(&w, p, 8);
        uint64_t x = w ^ pat8;
        uint64_t z = (x - 0x0101010101010101ULL) & ~x & 0x8080808080808080ULL;
        count += (int64_t)(((z >> 7) * 0x0101010101010101ULL) >> 56);
        p += 8;
        rem -= 8;
    }
#endif

    for (size_t i = 0; i < rem; i++) {
        if (p[i] == target) count++;
    }
    return count;
}

#ifndef _WIN32
typedef struct {
    int64_t (*fn)(uint64_t);
    uint64_t ctx;
} ichor_rt_par_arg_t;

static void* ichor_rt_par_tramp(void* p) {
    ichor_rt_par_arg_t* a = (ichor_rt_par_arg_t*)p;
    (void)a->fn(a->ctx);
    return NULL;
}
#endif

int64_t ichor_rt_parallel_run(int64_t num_threads, uint64_t fn_ptr, uint64_t ctx_raw) {
    if (fn_ptr == 0 || num_threads <= 0) return -EINVAL;
    int64_t (*fn)(uint64_t) = (int64_t (*)(uint64_t))(uintptr_t)fn_ptr;
#ifdef _WIN32
    return fn(ctx_raw);
#else
    if (num_threads == 1) {
        return fn(ctx_raw);
    }
    if (num_threads > 64) num_threads = 64;
    ichor_rt_par_arg_t arg;
    arg.fn = fn;
    arg.ctx = ctx_raw;
    pthread_t tids[64];
    int64_t spawned = 0;
    for (int64_t i = 0; i < num_threads - 1; i++) {
        if (pthread_create(&tids[spawned], NULL, ichor_rt_par_tramp, &arg) == 0) {
            spawned++;
        }
    }
    (void)fn(ctx_raw);
    for (int64_t i = 0; i < spawned; i++) {
        (void)pthread_join(tids[i], NULL);
    }
    return 0;
#endif
}
