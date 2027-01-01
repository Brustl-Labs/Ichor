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
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#else
#include <pthread.h>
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

int64_t ichor_rt_memchr(uint64_t hay, int64_t hay_len, int64_t byte_val) {
    if (hay == 0 || hay_len <= 0) return -1;
    const uint8_t* base = (const uint8_t*)(uintptr_t)hay;
    const void* found = memchr(base, (int)(byte_val & 0xFF), (size_t)hay_len);
    if (found == NULL) return -1;
    return (int64_t)((const uint8_t*)found - base);
}

int64_t ichor_rt_memrchr(uint64_t hay, int64_t hay_len, int64_t byte_val) {
    if (hay == 0 || hay_len <= 0) return -1;
    const uint8_t* base = (const uint8_t*)(uintptr_t)hay;
    uint8_t target = (uint8_t)(byte_val & 0xFF);
    for (int64_t i = hay_len - 1; i >= 0; i--) {
        if (base[i] == target) return i;
    }
    return -1;
}

int64_t ichor_rt_memcmp(uint64_t a, uint64_t b, int64_t len) {
    if (len <= 0) return 0;
    if (a == 0 || b == 0) return (a < b) ? -1 : (a > b ? 1 : 0);
    return (int64_t)memcmp((const void*)(uintptr_t)a, (const void*)(uintptr_t)b, (size_t)len);
}

int64_t ichor_rt_memmem(uint64_t hay, int64_t hay_len, uint64_t needle, int64_t needle_len) {
    if (needle_len <= 0) return 0;
    if (hay == 0 || needle == 0 || hay_len < needle_len) return -1;
    const uint8_t* h = (const uint8_t*)(uintptr_t)hay;
    const uint8_t* n = (const uint8_t*)(uintptr_t)needle;
    if (needle_len == 1) {
        const void* f = memchr(h, (int)n[0], (size_t)hay_len);
        return f ? (int64_t)((const uint8_t*)f - h) : -1;
    }
    uint8_t first = n[0];
    uint8_t last = n[needle_len - 1];
    size_t max_start = (size_t)(hay_len - needle_len);
    size_t pos = 0;
    while (pos <= max_start) {
        const uint8_t* hit = (const uint8_t*)memchr(h + pos, (int)first, max_start - pos + 1);
        if (hit == NULL) return -1;
        size_t idx = (size_t)(hit - h);
        if (h[idx + (size_t)needle_len - 1] == last) {
            if (needle_len == 2 || memcmp(h + idx + 1, n + 1, (size_t)needle_len - 2) == 0) {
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

int64_t ichor_rt_memmem_ci(uint64_t hay, int64_t hay_len, uint64_t needle_lower, int64_t needle_len) {
    if (needle_len <= 0) return 0;
    if (hay == 0 || needle_lower == 0 || hay_len < needle_len) return -1;
    const uint8_t* h = (const uint8_t*)(uintptr_t)hay;
    const uint8_t* n = (const uint8_t*)(uintptr_t)needle_lower;
    size_t max_start = (size_t)(hay_len - needle_len);
    /* Prefer any case-invariant byte (non-ASCII-letter) as a memchr anchor! */
    int64_t anchor = -1;
    for (int64_t k = 0; k < needle_len; k++) {
        uint8_t c = ichor_rt_ascii_lower(n[k]);
        if (c < 'a' || c > 'z') {
            anchor = k;
            break;
        }
    }
    uint8_t last_lo = ichor_rt_ascii_lower(n[needle_len - 1]);
    if (anchor >= 0) {
        uint8_t ab = n[anchor];
        size_t pos = 0;
        while (pos <= max_start) {
            const uint8_t* hit = (const uint8_t*)memchr(h + pos + (size_t)anchor, (int)ab, max_start - pos + 1);
            if (hit == NULL) return -1;
            size_t idx = (size_t)(hit - h) - (size_t)anchor;
            if (ichor_rt_ascii_lower(h[idx + (size_t)needle_len - 1]) == last_lo) {
                int64_t k = 0;
                while (k < needle_len - 1 && ichor_rt_ascii_lower(h[idx + (size_t)k]) == ichor_rt_ascii_lower(n[k])) {
                    k++;
                }
                if (k >= needle_len - 1) return (int64_t)idx;
            }
            pos = idx + 1;
        }
        return -1;
    }
    uint8_t first_lo = ichor_rt_ascii_lower(n[0]);
    uint8_t first_hi = (uint8_t)(first_lo - 32);
    size_t i = 0;
    /* Portable 64-bit SWAR: test 8 bytes per iteration for (byte | 0x20) == first_lo */
    uint64_t pat8 = (uint64_t)first_lo * 0x0101010101010101ULL;
    uint64_t case8 = 0x2020202020202020ULL;
    while (i + 8 <= max_start + 1) {
        uint64_t word = 0;
        memcpy(&word, h + i, 8);
        uint64_t x = (word | case8) ^ pat8;
        uint64_t has_zero = (x - 0x0101010101010101ULL) & ~x & 0x8080808080808080ULL;
        if (has_zero != 0) {
            for (size_t b = 0; b < 8; b++) {
                size_t idx = i + b;
                uint8_t c = h[idx];
                if (c == first_lo || c == first_hi) {
                    if (ichor_rt_ascii_lower(h[idx + (size_t)needle_len - 1]) == last_lo) {
                        int64_t k = 1;
                        while (k < needle_len - 1 && ichor_rt_ascii_lower(h[idx + (size_t)k]) == ichor_rt_ascii_lower(n[k])) {
                            k++;
                        }
                        if (k >= needle_len - 1) return (int64_t)idx;
                    }
                }
            }
        }
        i += 8;
    }
    for (; i <= max_start; i++) {
        uint8_t c = h[i];
        if (c == first_lo || c == first_hi) {
            if (ichor_rt_ascii_lower(h[i + (size_t)needle_len - 1]) == last_lo) {
                int64_t k = 1;
                while (k < needle_len - 1 && ichor_rt_ascii_lower(h[i + (size_t)k]) == ichor_rt_ascii_lower(n[k])) {
                    k++;
                }
                if (k >= needle_len - 1) return (int64_t)i;
            }
        }
    }
    return -1;
}

int64_t ichor_rt_count_byte(uint64_t hay, int64_t hay_len, int64_t byte_val) {
    if (hay == 0 || hay_len <= 0) return 0;
    const uint8_t* p = (const uint8_t*)(uintptr_t)hay;
    const uint8_t* end = p + (size_t)hay_len;
    int target = (int)(byte_val & 0xFF);
    int64_t count = 0;
    while (p < end) {
        const uint8_t* hit = (const uint8_t*)memchr(p, target, (size_t)(end - p));
        if (hit == NULL) break;
        count++;
        p = hit + 1;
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
