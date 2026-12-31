use ichor_ast::Expr;
use ichor_span::Span;

use crate::{FnChecker, Type};

impl<'a> FnChecker<'a> {
    /// Type-checks isolated ecosystem C ABI bridge intrinsics (`eco_*`).
    /// Used exclusively by `std/net/tcp`, `std/db/sqlite`, and `std/ui/gpu`.
    pub(crate) fn check_eco_builtin(
        &mut self,
        callee: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<Type> {
        match callee {
            // ================================================================
            // TCP Socket Intrinsics (eco_tcp_*)
            // ================================================================
            "eco_tcp_listen" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tcp_connect" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tcp_connect_timeout_ms" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::I64, Type::I64],
                    span,
                );
                Some(Type::I64)
            }
            "eco_tcp_listen_loopback" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                Some(Type::I64)
            }
            "eco_tcp_local_port" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                Some(Type::I64)
            }
            "eco_tcp_accept" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                Some(Type::I64)
            }
            "eco_tcp_connect_loopback" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                Some(Type::I64)
            }
            "eco_tcp_send" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tcp_recv" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tcp_set_timeout_ms" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tcp_close" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                Some(Type::I64)
            }

            // ================================================================
            // SQLite3 C ABI Bridge Intrinsics (eco_sqlite_*)
            // ================================================================
            "eco_sqlite_is_available" => {
                self.check_builtin_args(callee, args, &[], span);
                Some(Type::Bool)
            }
            "eco_sqlite_open" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                Some(Type::U64)
            }
            "eco_sqlite_open_v2" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                Some(Type::U64)
            }
            "eco_sqlite_close" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_sqlite_exec" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_sqlite_prepare" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::U64)
            }
            "eco_sqlite_bind_i64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_sqlite_bind_f64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::F64], span);
                Some(Type::I64)
            }
            "eco_sqlite_bind_text" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::U64, Type::I64],
                    span,
                );
                Some(Type::I64)
            }
            "eco_sqlite_bind_blob" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::U64, Type::I64],
                    span,
                );
                Some(Type::I64)
            }
            "eco_sqlite_bind_null" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_sqlite_step" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_sqlite_reset" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_sqlite_clear_bindings" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_sqlite_finalize" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_sqlite_col_count" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_sqlite_col_type" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_sqlite_col_i64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_sqlite_col_f64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                Some(Type::F64)
            }
            "eco_sqlite_col_bytes" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_sqlite_col_copy_text" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::U64, Type::I64],
                    span,
                );
                Some(Type::I64)
            }
            "eco_sqlite_col_copy_blob" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::U64, Type::I64],
                    span,
                );
                Some(Type::I64)
            }
            "eco_sqlite_changes" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_sqlite_last_insert_rowid" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_sqlite_errcode" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_sqlite_errmsg" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_sqlite_busy_timeout" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                Some(Type::I64)
            }

            // ================================================================
            // GPU / Windowing C ABI Bridge Intrinsics (eco_gpu_*)
            // ================================================================
            "eco_gpu_backend_kind" => {
                self.check_builtin_args(callee, args, &[], span);
                Some(Type::I64)
            }
            "eco_gpu_surface_create" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64], span);
                Some(Type::U64)
            }
            "eco_gpu_surface_resize" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_gpu_surface_width" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_gpu_surface_height" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_gpu_surface_destroy" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_gpu_clear" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_gpu_fill_rect" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                    ],
                    span,
                );
                Some(Type::I64)
            }
            "eco_gpu_stroke_rect" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                    ],
                    span,
                );
                Some(Type::I64)
            }
            "eco_gpu_fill_rounded_rect" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                    ],
                    span,
                );
                Some(Type::I64)
            }
            "eco_gpu_draw_line" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                    ],
                    span,
                );
                Some(Type::I64)
            }
            "eco_gpu_draw_text" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                    ],
                    span,
                );
                Some(Type::I64)
            }
            "eco_gpu_read_pixel" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_gpu_present" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_gpu_export_ppm" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }

            // ================================================================
            // Byte/Text Output Helper (eco_io_*)
            // ================================================================
            "eco_io_write_stdout" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                Some(Type::I64)
            }

            // ================================================================
            // Dynamic OpenSSL Memory-BIO TLS Bridge (eco_tls_*)
            // ================================================================
            "eco_tls_is_available" => {
                self.check_builtin_args(callee, args, &[], span);
                Some(Type::Bool)
            }
            "eco_tls_ctx_new" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                Some(Type::U64)
            }
            "eco_tls_ctx_free" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_tls_ctx_set_verify" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tls_ctx_load_ca_file" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tls_ctx_load_ca_pem" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tls_ctx_load_cert_key_file" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::U64, Type::I64, Type::U64, Type::I64],
                    span,
                );
                Some(Type::I64)
            }
            "eco_tls_ctx_load_cert_key_pem" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::U64, Type::I64, Type::U64, Type::I64],
                    span,
                );
                Some(Type::I64)
            }
            "eco_tls_ctx_set_alpn" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tls_session_new" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::U64, Type::I64],
                    span,
                );
                Some(Type::U64)
            }
            "eco_tls_session_free" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_tls_handshake" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_tls_read" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tls_write" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tls_shutdown" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_tls_feed_cipher" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tls_drain_cipher" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tls_pending_cipher" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_tls_alpn_selected" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }
            "eco_tls_protocol_version" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                Some(Type::I64)
            }
            "eco_tls_peer_sni" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                Some(Type::I64)
            }

            _ => None,
        }
    }
}
