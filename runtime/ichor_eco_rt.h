#ifndef ICHOR_ECO_RT_H
#define ICHOR_ECO_RT_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* ============================================================================
 * 1. Byte/Text Output Helper (eco_io_*)
 * ============================================================================ */

int64_t ichor_eco_io_write_stdout(uint64_t ptr, int64_t len);

/* ============================================================================
 * 2. Dual-Stack IPv4/IPv6 + DNS TCP Socket Bridge (eco_tcp_*)
 * ============================================================================ */

int64_t ichor_eco_tcp_listen(uint64_t host_ptr, int64_t host_len, int64_t port);
int64_t ichor_eco_tcp_connect(uint64_t host_ptr, int64_t host_len, int64_t port);
int64_t ichor_eco_tcp_connect_timeout_ms(uint64_t host_ptr, int64_t host_len, int64_t port, int64_t timeout_ms);
int64_t ichor_eco_tcp_listen_loopback(int64_t port);
int64_t ichor_eco_tcp_local_port(int64_t fd);
int64_t ichor_eco_tcp_accept(int64_t listen_fd);
int64_t ichor_eco_tcp_connect_loopback(int64_t port);
int64_t ichor_eco_tcp_send(int64_t fd, uint64_t ptr, int64_t len);
int64_t ichor_eco_tcp_recv(int64_t fd, uint64_t ptr, int64_t len);
int64_t ichor_eco_tcp_set_timeout_ms(int64_t fd, int64_t ms);
int64_t ichor_eco_tcp_close(int64_t fd);

/* ============================================================================
 * 3. SQLite3 Dynamic C ABI Bridge (eco_sqlite_*)
 * ============================================================================ */

bool ichor_eco_sqlite_is_available(void);
uint64_t ichor_eco_sqlite_open(uint64_t path_ptr, int64_t path_len);
uint64_t ichor_eco_sqlite_open_v2(uint64_t path_ptr, int64_t path_len, int64_t flags);
int64_t ichor_eco_sqlite_close(uint64_t db_handle);
int64_t ichor_eco_sqlite_exec(uint64_t db_handle, uint64_t sql_ptr, int64_t sql_len);
uint64_t ichor_eco_sqlite_prepare(uint64_t db_handle, uint64_t sql_ptr, int64_t sql_len);
int64_t ichor_eco_sqlite_bind_i64(uint64_t stmt, int64_t idx, int64_t val);
int64_t ichor_eco_sqlite_bind_f64(uint64_t stmt, int64_t idx, double val);
int64_t ichor_eco_sqlite_bind_text(uint64_t stmt, int64_t idx, uint64_t ptr, int64_t len);
int64_t ichor_eco_sqlite_bind_blob(uint64_t stmt, int64_t idx, uint64_t ptr, int64_t len);
int64_t ichor_eco_sqlite_bind_null(uint64_t stmt, int64_t idx);
int64_t ichor_eco_sqlite_step(uint64_t stmt);
int64_t ichor_eco_sqlite_reset(uint64_t stmt);
int64_t ichor_eco_sqlite_clear_bindings(uint64_t stmt);
int64_t ichor_eco_sqlite_finalize(uint64_t stmt);
int64_t ichor_eco_sqlite_col_count(uint64_t stmt);
int64_t ichor_eco_sqlite_col_type(uint64_t stmt, int64_t col);
int64_t ichor_eco_sqlite_col_i64(uint64_t stmt, int64_t col);
double ichor_eco_sqlite_col_f64(uint64_t stmt, int64_t col);
int64_t ichor_eco_sqlite_col_bytes(uint64_t stmt, int64_t col);
int64_t ichor_eco_sqlite_col_copy_text(uint64_t stmt, int64_t col, uint64_t dst_ptr, int64_t dst_cap);
int64_t ichor_eco_sqlite_col_copy_blob(uint64_t stmt, int64_t col, uint64_t dst_ptr, int64_t dst_cap);
int64_t ichor_eco_sqlite_changes(uint64_t db_handle);
int64_t ichor_eco_sqlite_last_insert_rowid(uint64_t db_handle);
int64_t ichor_eco_sqlite_errcode(uint64_t db_handle);
int64_t ichor_eco_sqlite_errmsg(uint64_t db_handle, uint64_t dst_ptr, int64_t dst_cap);
int64_t ichor_eco_sqlite_busy_timeout(uint64_t db_handle, int64_t ms);

/* ============================================================================
 * 4. Headless / Native GPU Surface & 2D Rasterizer Bridge (eco_gpu_*)
 * ============================================================================ */

int64_t ichor_eco_gpu_backend_kind(void);
uint64_t ichor_eco_gpu_surface_create(int64_t width, int64_t height);
int64_t ichor_eco_gpu_surface_resize(uint64_t handle, int64_t width, int64_t height);
int64_t ichor_eco_gpu_surface_width(uint64_t handle);
int64_t ichor_eco_gpu_surface_height(uint64_t handle);
int64_t ichor_eco_gpu_surface_destroy(uint64_t handle);
int64_t ichor_eco_gpu_clear(uint64_t handle, int64_t rgba);
int64_t ichor_eco_gpu_fill_rect(uint64_t handle, int64_t x, int64_t y, int64_t w, int64_t h, int64_t rgba);
int64_t ichor_eco_gpu_stroke_rect(uint64_t handle, int64_t x, int64_t y, int64_t w, int64_t h, int64_t thickness, int64_t rgba);
int64_t ichor_eco_gpu_fill_rounded_rect(uint64_t handle, int64_t x, int64_t y, int64_t w, int64_t h, int64_t radius, int64_t rgba);
int64_t ichor_eco_gpu_draw_line(uint64_t handle, int64_t x0, int64_t y0, int64_t x1, int64_t y1, int64_t thickness, int64_t rgba);
int64_t ichor_eco_gpu_draw_text(uint64_t handle, int64_t x, int64_t y, uint64_t ptr, int64_t len, int64_t scale, int64_t rgba);
int64_t ichor_eco_gpu_read_pixel(uint64_t handle, int64_t x, int64_t y);
int64_t ichor_eco_gpu_present(uint64_t handle);
int64_t ichor_eco_gpu_export_ppm(uint64_t handle, uint64_t path_ptr, int64_t path_len);

/* ============================================================================
 * 5. Dynamic OpenSSL 1.1 / 3.x Memory-BIO TLS Bridge (eco_tls_*)
 * ============================================================================ */

bool ichor_eco_tls_is_available(void);
uint64_t ichor_eco_tls_ctx_new(int64_t is_server);
int64_t ichor_eco_tls_ctx_free(uint64_t ctx_handle);
int64_t ichor_eco_tls_ctx_set_verify(uint64_t ctx_handle, int64_t verify_peer);
int64_t ichor_eco_tls_ctx_load_ca_file(uint64_t ctx_handle, uint64_t path_ptr, int64_t path_len);
int64_t ichor_eco_tls_ctx_load_ca_pem(uint64_t ctx_handle, uint64_t pem_ptr, int64_t pem_len);
int64_t ichor_eco_tls_ctx_load_cert_key_file(uint64_t ctx_handle, uint64_t cert_ptr, int64_t cert_len, uint64_t key_ptr, int64_t key_len);
int64_t ichor_eco_tls_ctx_load_cert_key_pem(uint64_t ctx_handle, uint64_t cert_ptr, int64_t cert_len, uint64_t key_ptr, int64_t key_len);
int64_t ichor_eco_tls_ctx_set_alpn(uint64_t ctx_handle, uint64_t protos_ptr, int64_t protos_len);
uint64_t ichor_eco_tls_session_new(uint64_t ctx_handle, int64_t is_server, uint64_t sni_ptr, int64_t sni_len);
int64_t ichor_eco_tls_session_free(uint64_t sess_handle);
int64_t ichor_eco_tls_handshake(uint64_t sess_handle);
int64_t ichor_eco_tls_read(uint64_t sess_handle, uint64_t dst_ptr, int64_t dst_cap);
int64_t ichor_eco_tls_write(uint64_t sess_handle, uint64_t src_ptr, int64_t src_len);
int64_t ichor_eco_tls_shutdown(uint64_t sess_handle);
int64_t ichor_eco_tls_feed_cipher(uint64_t sess_handle, uint64_t src_ptr, int64_t src_len);
int64_t ichor_eco_tls_drain_cipher(uint64_t sess_handle, uint64_t dst_ptr, int64_t dst_cap);
int64_t ichor_eco_tls_pending_cipher(uint64_t sess_handle);
int64_t ichor_eco_tls_alpn_selected(uint64_t sess_handle, uint64_t dst_ptr, int64_t dst_cap);
int64_t ichor_eco_tls_protocol_version(uint64_t sess_handle);
int64_t ichor_eco_tls_peer_sni(uint64_t sess_handle, uint64_t dst_ptr, int64_t dst_cap);

#ifdef __cplusplus
}
#endif

#endif /* ICHOR_ECO_RT_H */
