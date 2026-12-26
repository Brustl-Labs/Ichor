//! Minimal, isolated C11 runtime helpers for Ichor's everyday standard library
//! (`std/string`, `std/env`, `std/fs`, `std/process`, `std/test`).
//!
//! Kept completely separate from `sys_runtime_c.rs` so it never conflicts with
//! low-level OS syscall / C ABI interop layers.

pub const STD_RUNTIME_HEADERS: &str = r#"#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#include <unistd.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <limits.h>
"#;

pub const STD_STR_TYPEDEF_AND_HELPERS: &str = r#"
#ifndef ICHOR_RT_API
#define ICHOR_RT_API static inline
#endif
typedef struct { const char* ptr; int64_t len; } ichor_str_t;

ICHOR_RT_API void ichor_print_str(ichor_str_t s) {
    if (s.ptr && s.len > 0) fwrite(s.ptr, 1, (size_t)s.len, stdout);
}
ICHOR_RT_API void ichor_println_str(ichor_str_t s) {
    if (s.ptr && s.len > 0) fwrite(s.ptr, 1, (size_t)s.len, stdout);
    fputc('\n', stdout);
}
ICHOR_RT_API void ichor_rt_panic_str(ichor_str_t s) {
    fprintf(stderr, "panic: ");
    if (s.ptr && s.len > 0) fwrite(s.ptr, 1, (size_t)s.len, stderr);
    fputc('\n', stderr);
    fflush(stderr);
    exit(101);
}
ICHOR_RT_API int64_t ichor_str_len(ichor_str_t s) {
    return s.len;
}
ICHOR_RT_API uint64_t ichor_str_ptr(ichor_str_t s) {
    return (uint64_t)(uintptr_t)s.ptr;
}
ICHOR_RT_API int64_t ichor_str_byte_at(ichor_str_t s, int64_t idx) {
    if (!s.ptr || idx < 0 || idx >= s.len) return -1;
    return (int64_t)(unsigned char)s.ptr[idx];
}
ICHOR_RT_API bool ichor_str_eq(ichor_str_t a, ichor_str_t b) {
    if (a.len != b.len) return false;
    if (a.len == 0) return true;
    return memcmp(a.ptr, b.ptr, (size_t)a.len) == 0;
}
ICHOR_RT_API ichor_str_t ichor_str_from_raw(uint64_t ptr, int64_t len) {
    ichor_str_t s;
    s.ptr = (const char*)(uintptr_t)ptr;
    s.len = len;
    return s;
}
"#;

pub const STD_RUNTIME_BODY: &str = r#"#ifndef ICHOR_RT_API
#define ICHOR_RT_API static inline
#endif
static int ichor_rt_g_argc = 0;
static char** ichor_rt_g_argv = NULL;

ICHOR_RT_API void ichor_std_rt_set_args(int argc, char** argv) {
    ichor_rt_g_argc = argc;
    ichor_rt_g_argv = argv;
}
static char ichor_rt_cwd_buf[4096];

static char* ichor_rt_to_cstr(uint64_t ptr, int64_t len) {
    if (len < 0) len = 0;
    char* buf = (char*)malloc((size_t)len + 1);
    if (!buf) return NULL;
    if (ptr != 0 && len > 0) {
        memcpy(buf, (const void*)(uintptr_t)ptr, (size_t)len);
    }
    buf[len] = '\0';
    return buf;
}

ICHOR_RT_API int64_t ichor_rt_env_argc(void) {
    return (int64_t)ichor_rt_g_argc;
}

ICHOR_RT_API uint64_t ichor_rt_env_argv_ptr(int64_t idx) {
    if (!ichor_rt_g_argv || idx < 0 || idx >= ichor_rt_g_argc) return 0;
    return (uint64_t)(uintptr_t)ichor_rt_g_argv[idx];
}

ICHOR_RT_API int64_t ichor_rt_env_argv_len(int64_t idx) {
    if (!ichor_rt_g_argv || idx < 0 || idx >= ichor_rt_g_argc) return 0;
    return (int64_t)strlen(ichor_rt_g_argv[idx]);
}

ICHOR_RT_API uint64_t ichor_rt_env_get_ptr(uint64_t kptr, int64_t klen) {
    char* key = ichor_rt_to_cstr(kptr, klen);
    if (!key) return 0;
    const char* val = getenv(key);
    free(key);
    if (!val) return 0;
    return (uint64_t)(uintptr_t)val;
}

ICHOR_RT_API int64_t ichor_rt_env_get_len(uint64_t kptr, int64_t klen) {
    char* key = ichor_rt_to_cstr(kptr, klen);
    if (!key) return -1;
    const char* val = getenv(key);
    free(key);
    if (!val) return -1;
    return (int64_t)strlen(val);
}

ICHOR_RT_API int64_t ichor_rt_env_set(uint64_t kptr, int64_t klen, uint64_t vptr, int64_t vlen) {
    char* key = ichor_rt_to_cstr(kptr, klen);
    char* val = ichor_rt_to_cstr(vptr, vlen);
    if (!key || !val) {
        free(key);
        free(val);
        return -1;
    }
    int rc = setenv(key, val, 1);
    free(key);
    free(val);
    return rc == 0 ? 0 : -1;
}

ICHOR_RT_API uint64_t ichor_rt_env_cwd_ptr(void) {
    if (!getcwd(ichor_rt_cwd_buf, sizeof(ichor_rt_cwd_buf))) return 0;
    return (uint64_t)(uintptr_t)ichor_rt_cwd_buf;
}

ICHOR_RT_API int64_t ichor_rt_env_cwd_len(void) {
    if (!getcwd(ichor_rt_cwd_buf, sizeof(ichor_rt_cwd_buf))) return -1;
    return (int64_t)strlen(ichor_rt_cwd_buf);
}

ICHOR_RT_API bool ichor_rt_fs_exists(uint64_t pptr, int64_t plen) {
    char* path = ichor_rt_to_cstr(pptr, plen);
    if (!path) return false;
    struct stat st;
    bool ok = (stat(path, &st) == 0);
    free(path);
    return ok;
}

ICHOR_RT_API int64_t ichor_rt_fs_mkdir(uint64_t pptr, int64_t plen) {
    char* path = ichor_rt_to_cstr(pptr, plen);
    if (!path) return -1;
    int rc = mkdir(path, 0755);
    free(path);
    return rc == 0 ? 0 : -1;
}

ICHOR_RT_API int64_t ichor_rt_fs_remove(uint64_t pptr, int64_t plen) {
    char* path = ichor_rt_to_cstr(pptr, plen);
    if (!path) return -1;
    int rc = remove(path);
    free(path);
    return rc == 0 ? 0 : -1;
}

ICHOR_RT_API int64_t ichor_rt_fs_write(uint64_t pptr, int64_t plen, uint64_t dptr, int64_t dlen) {
    char* path = ichor_rt_to_cstr(pptr, plen);
    if (!path) return -1;
    FILE* f = fopen(path, "wb");
    free(path);
    if (!f) return -1;
    if (dptr != 0 && dlen > 0) {
        size_t written = fwrite((const void*)(uintptr_t)dptr, 1, (size_t)dlen, f);
        if ((int64_t)written != dlen) {
            fclose(f);
            return -1;
        }
    }
    fclose(f);
    return 0;
}

ICHOR_RT_API int64_t ichor_rt_fs_read_len(uint64_t pptr, int64_t plen) {
    char* path = ichor_rt_to_cstr(pptr, plen);
    if (!path) return -1;
    FILE* f = fopen(path, "rb");
    free(path);
    if (!f) return -1;
    if (fseek(f, 0, SEEK_END) != 0) { fclose(f); return -1; }
    long sz = ftell(f);
    fclose(f);
    return sz < 0 ? -1 : (int64_t)sz;
}

ICHOR_RT_API uint64_t ichor_rt_fs_read_ptr(uint64_t pptr, int64_t plen) {
    char* path = ichor_rt_to_cstr(pptr, plen);
    if (!path) return 0;
    FILE* f = fopen(path, "rb");
    free(path);
    if (!f) return 0;
    if (fseek(f, 0, SEEK_END) != 0) { fclose(f); return 0; }
    long sz = ftell(f);
    if (sz < 0) { fclose(f); return 0; }
    if (fseek(f, 0, SEEK_SET) != 0) { fclose(f); return 0; }
    char* buf = (char*)malloc((size_t)sz + 1);
    if (!buf) { fclose(f); return 0; }
    size_t got = (sz > 0) ? fread(buf, 1, (size_t)sz, f) : 0;
    buf[got] = '\0';
    fclose(f);
    return (uint64_t)(uintptr_t)buf;
}

ICHOR_RT_API int64_t ichor_rt_proc_run(uint64_t cptr, int64_t clen) {
    char* cmd = ichor_rt_to_cstr(cptr, clen);
    if (!cmd) return -1;
    int status = system(cmd);
    free(cmd);
    if (status == -1) return -1;
    if (WIFEXITED(status)) return (int64_t)WEXITSTATUS(status);
    return -1;
}

ICHOR_RT_API void ichor_rt_proc_exit(int64_t code) {
    exit((int)code);
}
"#;
