/// Isolated C11 runtime bridge for Ichor's built-in ecosystem modules:
/// - `std/net/tcp`   (`eco_tcp_*`: POSIX IPv4 loopback sockets)
/// - `std/db/sqlite` (`eco_sqlite_*`: dynamic `dlopen` SQLite3 C ABI bridge)
/// - `std/ui/gpu`    (`eco_gpu_*`: headless RGBA8 software GPU surface & rasterizer)
/// - `eco_io_*`      (byte-slice stdout helper)
///
/// Only emitted into generated C11 when the MIR program actually calls at least one `eco_*` intrinsic.
pub const ECO_RUNTIME_HEADERS: &str = r#"#if defined(__linux__) && !defined(_GNU_SOURCE)
#define _GNU_SOURCE
#endif
"#;

pub const ECO_RUNTIME_BODY: &str = r#"
#ifndef ICHOR_RT_API
#define ICHOR_RT_API static inline
#endif

#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <math.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

/* ============================================================================
 * 1. Byte/Text Output Helper (eco_io_*)
 * ============================================================================ */

ICHOR_RT_API int64_t ichor_eco_io_write_stdout(uint64_t ptr, int64_t len) {
    if (ptr == 0 || len <= 0) return 0;
    size_t written = fwrite((const void*)(uintptr_t)ptr, 1, (size_t)len, stdout);
    fflush(stdout);
    return (int64_t)written;
}

/* ============================================================================
 * 2. POSIX TCP / Loopback Socket Bridge (eco_tcp_*)
 * ============================================================================ */

ICHOR_RT_API int64_t ichor_eco_tcp_listen_loopback(int64_t port) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -errno;
    int opt = 1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &opt, sizeof(opt));
    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = htons((uint16_t)(port > 0 ? port : 0));
    if (bind(fd, (struct sockaddr*)&addr, sizeof(addr)) < 0) {
        int e = errno;
        close(fd);
        return -e;
    }
    if (listen(fd, 64) < 0) {
        int e = errno;
        close(fd);
        return -e;
    }
    return (int64_t)fd;
}

ICHOR_RT_API int64_t ichor_eco_tcp_local_port(int64_t fd) {
    if (fd < 0) return -EBADF;
    struct sockaddr_in addr;
    socklen_t len = sizeof(addr);
    if (getsockname((int)fd, (struct sockaddr*)&addr, &len) < 0) {
        return -errno;
    }
    return (int64_t)ntohs(addr.sin_port);
}

ICHOR_RT_API int64_t ichor_eco_tcp_accept(int64_t listen_fd) {
    if (listen_fd < 0) return -EBADF;
    struct sockaddr_in peer;
    socklen_t len = sizeof(peer);
    int cfd = accept((int)listen_fd, (struct sockaddr*)&peer, &len);
    if (cfd < 0) return -errno;
    int one = 1;
    setsockopt(cfd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
    return (int64_t)cfd;
}

ICHOR_RT_API int64_t ichor_eco_tcp_connect_loopback(int64_t port) {
    if (port <= 0 || port > 65535) return -EINVAL;
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -errno;
    int one = 1;
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = htons((uint16_t)port);
    if (connect(fd, (struct sockaddr*)&addr, sizeof(addr)) < 0) {
        int e = errno;
        close(fd);
        return -e;
    }
    return (int64_t)fd;
}

ICHOR_RT_API int64_t ichor_eco_tcp_send(int64_t fd, uint64_t ptr, int64_t len) {
    if (fd < 0) return -EBADF;
    if (ptr == 0 || len <= 0) return 0;
#ifdef MSG_NOSIGNAL
    ssize_t n = send((int)fd, (const void*)(uintptr_t)ptr, (size_t)len, MSG_NOSIGNAL);
#else
    ssize_t n = send((int)fd, (const void*)(uintptr_t)ptr, (size_t)len, 0);
#endif
    if (n < 0) return -errno;
    return (int64_t)n;
}

ICHOR_RT_API int64_t ichor_eco_tcp_recv(int64_t fd, uint64_t ptr, int64_t len) {
    if (fd < 0) return -EBADF;
    if (ptr == 0 || len <= 0) return 0;
    ssize_t n = recv((int)fd, (void*)(uintptr_t)ptr, (size_t)len, 0);
    if (n < 0) return -errno;
    return (int64_t)n;
}

ICHOR_RT_API int64_t ichor_eco_tcp_set_timeout_ms(int64_t fd, int64_t ms) {
    if (fd < 0) return -EBADF;
    struct timeval tv;
    tv.tv_sec = ms / 1000;
    tv.tv_usec = (ms % 1000) * 1000;
    if (setsockopt((int)fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv)) < 0) return -errno;
    if (setsockopt((int)fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv)) < 0) return -errno;
    return 0;
}

ICHOR_RT_API int64_t ichor_eco_tcp_close(int64_t fd) {
    if (fd < 0) return -EBADF;
    if (close((int)fd) < 0) return -errno;
    return 0;
}

/* ============================================================================
 * 3. SQLite3 Dynamic C ABI Bridge (eco_sqlite_*)
 *    Loads libsqlite3 via dlopen at runtime so no hard -lsqlite3 link flag is
 *    required on CI runners while still executing real SQLite3 engines.
 * ============================================================================ */

typedef struct ichor_sqlite3 ichor_sqlite3;
typedef struct ichor_sqlite3_stmt ichor_sqlite3_stmt;

typedef int (*ichor_sq_open_fn)(const char*, ichor_sqlite3**);
typedef int (*ichor_sq_close_fn)(ichor_sqlite3*);
typedef int (*ichor_sq_exec_fn)(ichor_sqlite3*, const char*, void*, void*, char**);
typedef void (*ichor_sq_free_fn)(void*);
typedef int (*ichor_sq_prepare_v2_fn)(ichor_sqlite3*, const char*, int, ichor_sqlite3_stmt**, const char**);
typedef int (*ichor_sq_bind_int64_fn)(ichor_sqlite3_stmt*, int, int64_t);
typedef int (*ichor_sq_bind_double_fn)(ichor_sqlite3_stmt*, int, double);
typedef int (*ichor_sq_bind_text_fn)(ichor_sqlite3_stmt*, int, const char*, int, void(*)(void*));
typedef int (*ichor_sq_bind_blob_fn)(ichor_sqlite3_stmt*, int, const void*, int, void(*)(void*));
typedef int (*ichor_sq_bind_null_fn)(ichor_sqlite3_stmt*, int);
typedef int (*ichor_sq_step_fn)(ichor_sqlite3_stmt*);
typedef int (*ichor_sq_reset_fn)(ichor_sqlite3_stmt*);
typedef int (*ichor_sq_clear_bindings_fn)(ichor_sqlite3_stmt*);
typedef int (*ichor_sq_finalize_fn)(ichor_sqlite3_stmt*);
typedef int (*ichor_sq_col_count_fn)(ichor_sqlite3_stmt*);
typedef int (*ichor_sq_col_type_fn)(ichor_sqlite3_stmt*, int);
typedef int64_t (*ichor_sq_col_int64_fn)(ichor_sqlite3_stmt*, int);
typedef double (*ichor_sq_col_double_fn)(ichor_sqlite3_stmt*, int);
typedef int (*ichor_sq_col_bytes_fn)(ichor_sqlite3_stmt*, int);
typedef const unsigned char* (*ichor_sq_col_text_fn)(ichor_sqlite3_stmt*, int);
typedef const void* (*ichor_sq_col_blob_fn)(ichor_sqlite3_stmt*, int);
typedef int (*ichor_sq_changes_fn)(ichor_sqlite3*);
typedef int64_t (*ichor_sq_last_insert_rowid_fn)(ichor_sqlite3*);
typedef int (*ichor_sq_errcode_fn)(ichor_sqlite3*);

typedef struct {
    int initialized;
    int available;
    void* lib;
    ichor_sq_open_fn open;
    ichor_sq_close_fn close_v2;
    ichor_sq_exec_fn exec;
    ichor_sq_free_fn sq_free;
    ichor_sq_prepare_v2_fn prepare_v2;
    ichor_sq_bind_int64_fn bind_int64;
    ichor_sq_bind_double_fn bind_double;
    ichor_sq_bind_text_fn bind_text;
    ichor_sq_bind_blob_fn bind_blob;
    ichor_sq_bind_null_fn bind_null;
    ichor_sq_step_fn step;
    ichor_sq_reset_fn reset;
    ichor_sq_clear_bindings_fn clear_bindings;
    ichor_sq_finalize_fn finalize;
    ichor_sq_col_count_fn col_count;
    ichor_sq_col_type_fn col_type;
    ichor_sq_col_int64_fn col_int64;
    ichor_sq_col_double_fn col_double;
    ichor_sq_col_bytes_fn col_bytes;
    ichor_sq_col_text_fn col_text;
    ichor_sq_col_blob_fn col_blob;
    ichor_sq_changes_fn changes;
    ichor_sq_last_insert_rowid_fn last_insert_rowid;
    ichor_sq_errcode_fn errcode;
} ichor_sqlite_api_t;

static ichor_sqlite_api_t ichor_sq_api = {0};

static int ichor_sqlite_ensure_loaded(void) {
    if (ichor_sq_api.initialized) return ichor_sq_api.available;
    ichor_sq_api.initialized = 1;
    const char* candidates[] = {
        "libsqlite3.so.0",
        "libsqlite3.so",
        "libsqlite3.dylib",
        "/usr/lib/libsqlite3.dylib",
        NULL
    };
    void* h = NULL;
    for (int i = 0; candidates[i] != NULL; i++) {
        h = dlopen(candidates[i], RTLD_LAZY | RTLD_LOCAL);
        if (h != NULL) break;
    }
    if (h == NULL) {
        ichor_sq_api.available = 0;
        return 0;
    }
    ichor_sq_api.lib = h;
    ichor_sq_api.open = (ichor_sq_open_fn)dlsym(h, "sqlite3_open");
    ichor_sq_api.close_v2 = (ichor_sq_close_fn)dlsym(h, "sqlite3_close_v2");
    if (!ichor_sq_api.close_v2) ichor_sq_api.close_v2 = (ichor_sq_close_fn)dlsym(h, "sqlite3_close");
    ichor_sq_api.exec = (ichor_sq_exec_fn)dlsym(h, "sqlite3_exec");
    ichor_sq_api.sq_free = (ichor_sq_free_fn)dlsym(h, "sqlite3_free");
    ichor_sq_api.prepare_v2 = (ichor_sq_prepare_v2_fn)dlsym(h, "sqlite3_prepare_v2");
    ichor_sq_api.bind_int64 = (ichor_sq_bind_int64_fn)dlsym(h, "sqlite3_bind_int64");
    ichor_sq_api.bind_double = (ichor_sq_bind_double_fn)dlsym(h, "sqlite3_bind_double");
    ichor_sq_api.bind_text = (ichor_sq_bind_text_fn)dlsym(h, "sqlite3_bind_text");
    ichor_sq_api.bind_blob = (ichor_sq_bind_blob_fn)dlsym(h, "sqlite3_bind_blob");
    ichor_sq_api.bind_null = (ichor_sq_bind_null_fn)dlsym(h, "sqlite3_bind_null");
    ichor_sq_api.step = (ichor_sq_step_fn)dlsym(h, "sqlite3_step");
    ichor_sq_api.reset = (ichor_sq_reset_fn)dlsym(h, "sqlite3_reset");
    ichor_sq_api.clear_bindings = (ichor_sq_clear_bindings_fn)dlsym(h, "sqlite3_clear_bindings");
    ichor_sq_api.finalize = (ichor_sq_finalize_fn)dlsym(h, "sqlite3_finalize");
    ichor_sq_api.col_count = (ichor_sq_col_count_fn)dlsym(h, "sqlite3_column_count");
    ichor_sq_api.col_type = (ichor_sq_col_type_fn)dlsym(h, "sqlite3_column_type");
    ichor_sq_api.col_int64 = (ichor_sq_col_int64_fn)dlsym(h, "sqlite3_column_int64");
    ichor_sq_api.col_double = (ichor_sq_col_double_fn)dlsym(h, "sqlite3_column_double");
    ichor_sq_api.col_bytes = (ichor_sq_col_bytes_fn)dlsym(h, "sqlite3_column_bytes");
    ichor_sq_api.col_text = (ichor_sq_col_text_fn)dlsym(h, "sqlite3_column_text");
    ichor_sq_api.col_blob = (ichor_sq_col_blob_fn)dlsym(h, "sqlite3_column_blob");
    ichor_sq_api.changes = (ichor_sq_changes_fn)dlsym(h, "sqlite3_changes");
    ichor_sq_api.last_insert_rowid = (ichor_sq_last_insert_rowid_fn)dlsym(h, "sqlite3_last_insert_rowid");
    ichor_sq_api.errcode = (ichor_sq_errcode_fn)dlsym(h, "sqlite3_errcode");

    ichor_sq_api.available = (ichor_sq_api.open && ichor_sq_api.close_v2 &&
        ichor_sq_api.exec && ichor_sq_api.prepare_v2 && ichor_sq_api.step &&
        ichor_sq_api.finalize && ichor_sq_api.bind_int64 && ichor_sq_api.bind_text &&
        ichor_sq_api.col_int64 && ichor_sq_api.col_text) ? 1 : 0;
    return ichor_sq_api.available;
}

ICHOR_RT_API bool ichor_eco_sqlite_is_available(void) {
    return ichor_sqlite_ensure_loaded() != 0;
}

ICHOR_RT_API uint64_t ichor_eco_sqlite_open(uint64_t path_ptr, int64_t path_len) {
    if (!ichor_sqlite_ensure_loaded()) return 0;
    char path_buf[4096];
    const char* path = ":memory:";
    if (path_ptr != 0 && path_len > 0 && path_len < 4096) {
        memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
        path_buf[path_len] = '\0';
        path = path_buf;
    }
    ichor_sqlite3* db = NULL;
    int rc = ichor_sq_api.open(path, &db);
    if (rc != 0) {
        if (db) ichor_sq_api.close_v2(db);
        return 0;
    }
    return (uint64_t)(uintptr_t)db;
}

ICHOR_RT_API int64_t ichor_eco_sqlite_close(uint64_t db_handle) {
    if (!ichor_sqlite_ensure_loaded() || db_handle == 0) return -1;
    return (int64_t)ichor_sq_api.close_v2((ichor_sqlite3*)(uintptr_t)db_handle);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_exec(uint64_t db_handle, uint64_t sql_ptr, int64_t sql_len) {
    if (!ichor_sqlite_ensure_loaded() || db_handle == 0 || sql_ptr == 0 || sql_len <= 0) return -1;
    char* sql = (char*)malloc((size_t)sql_len + 1);
    if (!sql) return -12;
    memcpy(sql, (const void*)(uintptr_t)sql_ptr, (size_t)sql_len);
    sql[sql_len] = '\0';
    char* errmsg = NULL;
    int rc = ichor_sq_api.exec((ichor_sqlite3*)(uintptr_t)db_handle, sql, NULL, NULL, &errmsg);
    if (errmsg && ichor_sq_api.sq_free) ichor_sq_api.sq_free(errmsg);
    free(sql);
    return (int64_t)rc;
}

ICHOR_RT_API uint64_t ichor_eco_sqlite_prepare(uint64_t db_handle, uint64_t sql_ptr, int64_t sql_len) {
    if (!ichor_sqlite_ensure_loaded() || db_handle == 0 || sql_ptr == 0 || sql_len <= 0) return 0;
    ichor_sqlite3_stmt* stmt = NULL;
    int rc = ichor_sq_api.prepare_v2(
        (ichor_sqlite3*)(uintptr_t)db_handle,
        (const char*)(uintptr_t)sql_ptr,
        (int)sql_len,
        &stmt,
        NULL
    );
    if (rc != 0 || stmt == NULL) return 0;
    return (uint64_t)(uintptr_t)stmt;
}

ICHOR_RT_API int64_t ichor_eco_sqlite_bind_i64(uint64_t stmt, int64_t idx, int64_t val) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return -1;
    return (int64_t)ichor_sq_api.bind_int64((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)idx, val);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_bind_f64(uint64_t stmt, int64_t idx, double val) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return -1;
    return (int64_t)ichor_sq_api.bind_double((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)idx, val);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_bind_text(uint64_t stmt, int64_t idx, uint64_t ptr, int64_t len) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return -1;
    /* SQLITE_TRANSIENT == ((void(*)(void*))-1) so SQLite makes a safe internal copy */
    void (*transient_dtor)(void*) = (void(*)(void*))(intptr_t)-1;
    const char* s = (ptr != 0 && len > 0) ? (const char*)(uintptr_t)ptr : "";
    return (int64_t)ichor_sq_api.bind_text((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)idx, s, (int)(len > 0 ? len : 0), transient_dtor);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_bind_blob(uint64_t stmt, int64_t idx, uint64_t ptr, int64_t len) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return -1;
    void (*transient_dtor)(void*) = (void(*)(void*))(intptr_t)-1;
    const void* b = (ptr != 0 && len > 0) ? (const void*)(uintptr_t)ptr : "";
    return (int64_t)ichor_sq_api.bind_blob((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)idx, b, (int)(len > 0 ? len : 0), transient_dtor);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_bind_null(uint64_t stmt, int64_t idx) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return -1;
    return (int64_t)ichor_sq_api.bind_null((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)idx);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_step(uint64_t stmt) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return -1;
    return (int64_t)ichor_sq_api.step((ichor_sqlite3_stmt*)(uintptr_t)stmt);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_reset(uint64_t stmt) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return -1;
    return (int64_t)ichor_sq_api.reset((ichor_sqlite3_stmt*)(uintptr_t)stmt);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_clear_bindings(uint64_t stmt) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return -1;
    return (int64_t)ichor_sq_api.clear_bindings((ichor_sqlite3_stmt*)(uintptr_t)stmt);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_finalize(uint64_t stmt) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return -1;
    return (int64_t)ichor_sq_api.finalize((ichor_sqlite3_stmt*)(uintptr_t)stmt);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_col_count(uint64_t stmt) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return 0;
    return (int64_t)ichor_sq_api.col_count((ichor_sqlite3_stmt*)(uintptr_t)stmt);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_col_type(uint64_t stmt, int64_t col) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return 5;
    return (int64_t)ichor_sq_api.col_type((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)col);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_col_i64(uint64_t stmt, int64_t col) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return 0;
    return ichor_sq_api.col_int64((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)col);
}

ICHOR_RT_API double ichor_eco_sqlite_col_f64(uint64_t stmt, int64_t col) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return 0.0;
    return ichor_sq_api.col_double((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)col);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_col_bytes(uint64_t stmt, int64_t col) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0) return 0;
    return (int64_t)ichor_sq_api.col_bytes((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)col);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_col_copy_text(uint64_t stmt, int64_t col, uint64_t dst_ptr, int64_t dst_cap) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0 || dst_ptr == 0 || dst_cap <= 0) return 0;
    const unsigned char* txt = ichor_sq_api.col_text((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)col);
    int n = ichor_sq_api.col_bytes((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)col);
    if (!txt || n <= 0) return 0;
    int64_t copy_n = (int64_t)n < dst_cap ? (int64_t)n : dst_cap;
    memcpy((void*)(uintptr_t)dst_ptr, txt, (size_t)copy_n);
    return copy_n;
}

ICHOR_RT_API int64_t ichor_eco_sqlite_col_copy_blob(uint64_t stmt, int64_t col, uint64_t dst_ptr, int64_t dst_cap) {
    if (!ichor_sqlite_ensure_loaded() || stmt == 0 || dst_ptr == 0 || dst_cap <= 0) return 0;
    const void* blob = ichor_sq_api.col_blob((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)col);
    int n = ichor_sq_api.col_bytes((ichor_sqlite3_stmt*)(uintptr_t)stmt, (int)col);
    if (!blob || n <= 0) return 0;
    int64_t copy_n = (int64_t)n < dst_cap ? (int64_t)n : dst_cap;
    memcpy((void*)(uintptr_t)dst_ptr, blob, (size_t)copy_n);
    return copy_n;
}

ICHOR_RT_API int64_t ichor_eco_sqlite_changes(uint64_t db_handle) {
    if (!ichor_sqlite_ensure_loaded() || db_handle == 0) return 0;
    return (int64_t)ichor_sq_api.changes((ichor_sqlite3*)(uintptr_t)db_handle);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_last_insert_rowid(uint64_t db_handle) {
    if (!ichor_sqlite_ensure_loaded() || db_handle == 0) return 0;
    return ichor_sq_api.last_insert_rowid((ichor_sqlite3*)(uintptr_t)db_handle);
}

ICHOR_RT_API int64_t ichor_eco_sqlite_errcode(uint64_t db_handle) {
    if (!ichor_sqlite_ensure_loaded() || db_handle == 0) return -1;
    return (int64_t)ichor_sq_api.errcode((ichor_sqlite3*)(uintptr_t)db_handle);
}

/* ============================================================================
 * 4. Headless / Native GPU Surface & 2D Rasterizer Bridge (eco_gpu_*)
 * ============================================================================ */

typedef struct {
    int64_t width;
    int64_t height;
    int64_t frame_count;
    uint8_t* pixels; /* RGBA8: width * height * 4 */
} ichor_gpu_surface_t;

ICHOR_RT_API int64_t ichor_eco_gpu_backend_kind(void) {
    /* 0 = headless software rasterizer (CI-safe default; native GPU hooks plug in here) */
    return 0;
}

ICHOR_RT_API uint64_t ichor_eco_gpu_surface_create(int64_t width, int64_t height) {
    if (width <= 0 || height <= 0 || width > 8192 || height > 8192) return 0;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)calloc(1, sizeof(ichor_gpu_surface_t));
    if (!s) return 0;
    size_t byte_len = (size_t)width * (size_t)height * 4;
    s->pixels = (uint8_t*)calloc(1, byte_len);
    if (!s->pixels) {
        free(s);
        return 0;
    }
    s->width = width;
    s->height = height;
    s->frame_count = 0;
    return (uint64_t)(uintptr_t)s;
}

ICHOR_RT_API int64_t ichor_eco_gpu_surface_resize(uint64_t handle, int64_t width, int64_t height) {
    if (handle == 0 || width <= 0 || height <= 0 || width > 8192 || height > 8192) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    size_t byte_len = (size_t)width * (size_t)height * 4;
    uint8_t* np = (uint8_t*)calloc(1, byte_len);
    if (!np) return -12;
    free(s->pixels);
    s->pixels = np;
    s->width = width;
    s->height = height;
    return 0;
}

ICHOR_RT_API int64_t ichor_eco_gpu_surface_width(uint64_t handle) {
    if (handle == 0) return 0;
    return ((ichor_gpu_surface_t*)(uintptr_t)handle)->width;
}

ICHOR_RT_API int64_t ichor_eco_gpu_surface_height(uint64_t handle) {
    if (handle == 0) return 0;
    return ((ichor_gpu_surface_t*)(uintptr_t)handle)->height;
}

ICHOR_RT_API int64_t ichor_eco_gpu_surface_destroy(uint64_t handle) {
    if (handle == 0) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    free(s->pixels);
    free(s);
    return 0;
}

static inline void ichor_gpu_blend_pixel(ichor_gpu_surface_t* s, int64_t x, int64_t y, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    if (x < 0 || y < 0 || x >= s->width || y >= s->height || a == 0) return;
    size_t idx = ((size_t)y * (size_t)s->width + (size_t)x) * 4;
    if (a == 255) {
        s->pixels[idx + 0] = r;
        s->pixels[idx + 1] = g;
        s->pixels[idx + 2] = b;
        s->pixels[idx + 3] = 255;
    } else {
        uint32_t inv = 255 - a;
        s->pixels[idx + 0] = (uint8_t)((r * a + s->pixels[idx + 0] * inv) / 255);
        s->pixels[idx + 1] = (uint8_t)((g * a + s->pixels[idx + 1] * inv) / 255);
        s->pixels[idx + 2] = (uint8_t)((b * a + s->pixels[idx + 2] * inv) / 255);
        s->pixels[idx + 3] = (uint8_t)(a + (s->pixels[idx + 3] * inv) / 255);
    }
}

ICHOR_RT_API int64_t ichor_eco_gpu_clear(uint64_t handle, int64_t rgba) {
    if (handle == 0) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    uint8_t r = (uint8_t)((rgba >> 24) & 0xFF);
    uint8_t g = (uint8_t)((rgba >> 16) & 0xFF);
    uint8_t b = (uint8_t)((rgba >> 8) & 0xFF);
    uint8_t a = (uint8_t)(rgba & 0xFF);
    size_t total = (size_t)s->width * (size_t)s->height;
    for (size_t i = 0; i < total; i++) {
        s->pixels[i * 4 + 0] = r;
        s->pixels[i * 4 + 1] = g;
        s->pixels[i * 4 + 2] = b;
        s->pixels[i * 4 + 3] = a;
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_eco_gpu_fill_rect(uint64_t handle, int64_t x, int64_t y, int64_t w, int64_t h, int64_t rgba) {
    if (handle == 0) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    uint8_t r = (uint8_t)((rgba >> 24) & 0xFF);
    uint8_t g = (uint8_t)((rgba >> 16) & 0xFF);
    uint8_t b = (uint8_t)((rgba >> 8) & 0xFF);
    uint8_t a = (uint8_t)(rgba & 0xFF);
    int64_t x0 = x < 0 ? 0 : x;
    int64_t y0 = y < 0 ? 0 : y;
    int64_t x1 = (x + w) > s->width ? s->width : (x + w);
    int64_t y1 = (y + h) > s->height ? s->height : (y + h);
    for (int64_t py = y0; py < y1; py++) {
        for (int64_t px = x0; px < x1; px++) {
            ichor_gpu_blend_pixel(s, px, py, r, g, b, a);
        }
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_eco_gpu_stroke_rect(uint64_t handle, int64_t x, int64_t y, int64_t w, int64_t h, int64_t thickness, int64_t rgba) {
    if (handle == 0 || thickness <= 0) return -1;
    ichor_eco_gpu_fill_rect(handle, x, y, w, thickness, rgba);
    ichor_eco_gpu_fill_rect(handle, x, y + h - thickness, w, thickness, rgba);
    ichor_eco_gpu_fill_rect(handle, x, y + thickness, thickness, h - 2 * thickness, rgba);
    ichor_eco_gpu_fill_rect(handle, x + w - thickness, y + thickness, thickness, h - 2 * thickness, rgba);
    return 0;
}

ICHOR_RT_API int64_t ichor_eco_gpu_fill_rounded_rect(uint64_t handle, int64_t x, int64_t y, int64_t w, int64_t h, int64_t radius, int64_t rgba) {
    if (handle == 0 || w <= 0 || h <= 0) return -1;
    if (radius <= 0) return ichor_eco_gpu_fill_rect(handle, x, y, w, h, rgba);
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    int64_t rad = radius;
    if (rad * 2 > w) rad = w / 2;
    if (rad * 2 > h) rad = h / 2;
    uint8_t r = (uint8_t)((rgba >> 24) & 0xFF);
    uint8_t g = (uint8_t)((rgba >> 16) & 0xFF);
    uint8_t b = (uint8_t)((rgba >> 8) & 0xFF);
    uint8_t a = (uint8_t)(rgba & 0xFF);
    int64_t x0 = x < 0 ? 0 : x;
    int64_t y0 = y < 0 ? 0 : y;
    int64_t x1 = (x + w) > s->width ? s->width : (x + w);
    int64_t y1 = (y + h) > s->height ? s->height : (y + h);
    double r2 = (double)(rad * rad);
    for (int64_t py = y0; py < y1; py++) {
        for (int64_t px = x0; px < x1; px++) {
            int64_t dx = 0, dy = 0;
            if (px < x + rad) dx = (x + rad) - px;
            else if (px >= x + w - rad) dx = px - (x + w - rad - 1);
            if (py < y + rad) dy = (y + rad) - py;
            else if (py >= y + h - rad) dy = py - (y + h - rad - 1);
            if (dx > 0 && dy > 0) {
                double dist2 = (double)(dx * dx + dy * dy);
                if (dist2 > r2) continue;
            }
            ichor_gpu_blend_pixel(s, px, py, r, g, b, a);
        }
    }
    return 0;
}

ICHOR_RT_API int64_t ichor_eco_gpu_draw_line(uint64_t handle, int64_t x0, int64_t y0, int64_t x1, int64_t y1, int64_t thickness, int64_t rgba) {
    if (handle == 0) return -1;
    int64_t t = thickness > 0 ? thickness : 1;
    int64_t dx = x1 > x0 ? (x1 - x0) : (x0 - x1);
    int64_t dy = y1 > y0 ? (y1 - y0) : (y0 - y1);
    int64_t sx = x0 < x1 ? 1 : -1;
    int64_t sy = y0 < y1 ? 1 : -1;
    int64_t err = dx - dy;
    int64_t cx = x0, cy = y0;
    while (1) {
        ichor_eco_gpu_fill_rect(handle, cx - t / 2, cy - t / 2, t, t, rgba);
        if (cx == x1 && cy == y1) break;
        int64_t e2 = 2 * err;
        if (e2 > -dy) { err -= dy; cx += sx; }
        if (e2 < dx) { err += dx; cy += sy; }
    }
    return 0;
}

/* Crisp 5x7 ASCII bitmap font (32..95 uppercase + digits + punctuation; lowercase maps to uppercase) */
static void ichor_gpu_glyph_5x7(char c, uint8_t rows[7]) {
    if (c >= 'a' && c <= 'z') c = (char)(c - 'a' + 'A');
    static const uint8_t blank[7] = {0,0,0,0,0,0,0};
    memcpy(rows, blank, 7);
    switch (c) {
        case '0': { const uint8_t g[7]={0x0E,0x11,0x13,0x15,0x19,0x11,0x0E}; memcpy(rows,g,7); break; }
        case '1': { const uint8_t g[7]={0x04,0x0C,0x04,0x04,0x04,0x04,0x0E}; memcpy(rows,g,7); break; }
        case '2': { const uint8_t g[7]={0x0E,0x11,0x01,0x02,0x04,0x08,0x1F}; memcpy(rows,g,7); break; }
        case '3': { const uint8_t g[7]={0x1F,0x02,0x04,0x02,0x01,0x11,0x0E}; memcpy(rows,g,7); break; }
        case '4': { const uint8_t g[7]={0x02,0x06,0x0A,0x12,0x1F,0x02,0x02}; memcpy(rows,g,7); break; }
        case '5': { const uint8_t g[7]={0x1F,0x10,0x1E,0x01,0x01,0x11,0x0E}; memcpy(rows,g,7); break; }
        case '6': { const uint8_t g[7]={0x06,0x08,0x10,0x1E,0x11,0x11,0x0E}; memcpy(rows,g,7); break; }
        case '7': { const uint8_t g[7]={0x1F,0x01,0x02,0x04,0x08,0x08,0x08}; memcpy(rows,g,7); break; }
        case '8': { const uint8_t g[7]={0x0E,0x11,0x11,0x0E,0x11,0x11,0x0E}; memcpy(rows,g,7); break; }
        case '9': { const uint8_t g[7]={0x0E,0x11,0x11,0x0F,0x01,0x02,0x0C}; memcpy(rows,g,7); break; }
        case 'A': { const uint8_t g[7]={0x0E,0x11,0x11,0x1F,0x11,0x11,0x11}; memcpy(rows,g,7); break; }
        case 'B': { const uint8_t g[7]={0x1E,0x11,0x11,0x1E,0x11,0x11,0x1E}; memcpy(rows,g,7); break; }
        case 'C': { const uint8_t g[7]={0x0E,0x11,0x10,0x10,0x10,0x11,0x0E}; memcpy(rows,g,7); break; }
        case 'D': { const uint8_t g[7]={0x1C,0x12,0x11,0x11,0x11,0x12,0x1C}; memcpy(rows,g,7); break; }
        case 'E': { const uint8_t g[7]={0x1F,0x10,0x10,0x1E,0x10,0x10,0x1F}; memcpy(rows,g,7); break; }
        case 'F': { const uint8_t g[7]={0x1F,0x10,0x10,0x1E,0x10,0x10,0x10}; memcpy(rows,g,7); break; }
        case 'G': { const uint8_t g[7]={0x0E,0x11,0x10,0x17,0x11,0x11,0x0F}; memcpy(rows,g,7); break; }
        case 'H': { const uint8_t g[7]={0x11,0x11,0x11,0x1F,0x11,0x11,0x11}; memcpy(rows,g,7); break; }
        case 'I': { const uint8_t g[7]={0x0E,0x04,0x04,0x04,0x04,0x04,0x0E}; memcpy(rows,g,7); break; }
        case 'J': { const uint8_t g[7]={0x07,0x02,0x02,0x02,0x02,0x12,0x0C}; memcpy(rows,g,7); break; }
        case 'K': { const uint8_t g[7]={0x11,0x12,0x14,0x18,0x14,0x12,0x11}; memcpy(rows,g,7); break; }
        case 'L': { const uint8_t g[7]={0x10,0x10,0x10,0x10,0x10,0x10,0x1F}; memcpy(rows,g,7); break; }
        case 'M': { const uint8_t g[7]={0x11,0x1B,0x15,0x15,0x11,0x11,0x11}; memcpy(rows,g,7); break; }
        case 'N': { const uint8_t g[7]={0x11,0x19,0x15,0x13,0x11,0x11,0x11}; memcpy(rows,g,7); break; }
        case 'O': { const uint8_t g[7]={0x0E,0x11,0x11,0x11,0x11,0x11,0x0E}; memcpy(rows,g,7); break; }
        case 'P': { const uint8_t g[7]={0x1E,0x11,0x11,0x1E,0x10,0x10,0x10}; memcpy(rows,g,7); break; }
        case 'Q': { const uint8_t g[7]={0x0E,0x11,0x11,0x11,0x15,0x12,0x0D}; memcpy(rows,g,7); break; }
        case 'R': { const uint8_t g[7]={0x1E,0x11,0x11,0x1E,0x14,0x12,0x11}; memcpy(rows,g,7); break; }
        case 'S': { const uint8_t g[7]={0x0F,0x10,0x10,0x0E,0x01,0x01,0x1E}; memcpy(rows,g,7); break; }
        case 'T': { const uint8_t g[7]={0x1F,0x04,0x04,0x04,0x04,0x04,0x04}; memcpy(rows,g,7); break; }
        case 'U': { const uint8_t g[7]={0x11,0x11,0x11,0x11,0x11,0x11,0x0E}; memcpy(rows,g,7); break; }
        case 'V': { const uint8_t g[7]={0x11,0x11,0x11,0x11,0x11,0x0A,0x04}; memcpy(rows,g,7); break; }
        case 'W': { const uint8_t g[7]={0x11,0x11,0x11,0x15,0x15,0x1B,0x11}; memcpy(rows,g,7); break; }
        case 'X': { const uint8_t g[7]={0x11,0x11,0x0A,0x04,0x0A,0x11,0x11}; memcpy(rows,g,7); break; }
        case 'Y': { const uint8_t g[7]={0x11,0x11,0x0A,0x04,0x04,0x04,0x04}; memcpy(rows,g,7); break; }
        case 'Z': { const uint8_t g[7]={0x1F,0x01,0x02,0x04,0x08,0x10,0x1F}; memcpy(rows,g,7); break; }
        case ':': { const uint8_t g[7]={0x00,0x04,0x04,0x00,0x04,0x04,0x00}; memcpy(rows,g,7); break; }
        case '.': { const uint8_t g[7]={0x00,0x00,0x00,0x00,0x00,0x0C,0x0C}; memcpy(rows,g,7); break; }
        case '-': { const uint8_t g[7]={0x00,0x00,0x00,0x1F,0x00,0x00,0x00}; memcpy(rows,g,7); break; }
        case '/': { const uint8_t g[7]={0x01,0x02,0x02,0x04,0x08,0x08,0x10}; memcpy(rows,g,7); break; }
        case '%': { const uint8_t g[7]={0x18,0x19,0x02,0x04,0x08,0x13,0x03}; memcpy(rows,g,7); break; }
        case '+': { const uint8_t g[7]={0x00,0x04,0x04,0x1F,0x04,0x04,0x00}; memcpy(rows,g,7); break; }
        case '_': { const uint8_t g[7]={0x00,0x00,0x00,0x00,0x00,0x00,0x1F}; memcpy(rows,g,7); break; }
        default: break;
    }
}

ICHOR_RT_API int64_t ichor_eco_gpu_draw_text(uint64_t handle, int64_t x, int64_t y, uint64_t ptr, int64_t len, int64_t scale, int64_t rgba) {
    if (handle == 0 || ptr == 0 || len <= 0) return 0;
    int64_t sc = scale > 0 ? scale : 1;
    const char* s = (const char*)(uintptr_t)ptr;
    int64_t cx = x;
    for (int64_t i = 0; i < len; i++) {
        uint8_t rows[7];
        ichor_gpu_glyph_5x7(s[i], rows);
        for (int row = 0; row < 7; row++) {
            for (int col = 0; col < 5; col++) {
                if (rows[row] & (1 << (4 - col))) {
                    ichor_eco_gpu_fill_rect(handle, cx + col * sc, y + row * sc, sc, sc, rgba);
                }
            }
        }
        cx += 6 * sc;
    }
    return len;
}

ICHOR_RT_API int64_t ichor_eco_gpu_read_pixel(uint64_t handle, int64_t x, int64_t y) {
    if (handle == 0) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    if (x < 0 || y < 0 || x >= s->width || y >= s->height) return -1;
    size_t idx = ((size_t)y * (size_t)s->width + (size_t)x) * 4;
    return ((int64_t)s->pixels[idx + 0] << 24)
         | ((int64_t)s->pixels[idx + 1] << 16)
         | ((int64_t)s->pixels[idx + 2] << 8)
         | ((int64_t)s->pixels[idx + 3]);
}

ICHOR_RT_API int64_t ichor_eco_gpu_present(uint64_t handle) {
    if (handle == 0) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    s->frame_count += 1;
    return s->frame_count;
}

ICHOR_RT_API int64_t ichor_eco_gpu_export_ppm(uint64_t handle, uint64_t path_ptr, int64_t path_len) {
    if (handle == 0 || path_ptr == 0 || path_len <= 0 || path_len >= 4096) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    FILE* f = fopen(path_buf, "wb");
    if (!f) return -errno;
    fprintf(f, "P6\n%lld %lld\n255\n", (long long)s->width, (long long)s->height);
    size_t total = (size_t)s->width * (size_t)s->height;
    for (size_t i = 0; i < total; i++) {
        fputc(s->pixels[i * 4 + 0], f);
        fputc(s->pixels[i * 4 + 1], f);
        fputc(s->pixels[i * 4 + 2], f);
    }
    fclose(f);
    return 0;
}
"#;
