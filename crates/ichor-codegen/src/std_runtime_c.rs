//! Minimal C11 string slice (`ichor_str_t`) helpers for Ichor's `str` primitive.
//!
//! All POSIX OS, memory, `argc`/`argv`, environment, filesystem, and process helpers
//! live in the single-source-of-truth `runtime/ichor_rt.c` (`rt_bridge_c::RT_BRIDGE_C`).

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
