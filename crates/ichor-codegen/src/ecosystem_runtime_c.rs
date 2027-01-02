//! Single-source-of-truth C11 ecosystem runtime (`runtime/ichor_eco_rt.h` & `runtime/ichor_eco_rt.c`)
//! compiled and cached as a static library (`libichor_eco_rt.a` on POSIX, `ichor_eco_rt.lib` on Windows)
//! for all codegen backends (`c`, `llvm`, `cranelift`, `native`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use ichor_span::{Diagnostic, Span};
use ichor_ir_types::Type;

use crate::linker::{find_c_driver, find_in_path, TargetPlatform};
use crate::{parse_target_feature, SanitizerMode, TargetConfig};

/// Public C ABI header for all `ichor_eco_*` runtime functions (`runtime/ichor_eco_rt.h`).
pub const ECO_RUNTIME_H: &str = include_str!("../../../runtime/ichor_eco_rt.h");

/// Single-source-of-truth C11 implementation for `eco_*` (`runtime/ichor_eco_rt.c`).
pub const ECO_RUNTIME_C: &str = include_str!("../../../runtime/ichor_eco_rt.c");

static ECO_BUILD_SEQ: AtomicU64 = AtomicU64::new(0);

/// Returns the canonical static library filename for `platform`.
pub fn eco_static_lib_filename(platform: TargetPlatform) -> &'static str {
    match platform {
        TargetPlatform::Windows => "ichor_eco_rt.lib",
        TargetPlatform::Linux | TargetPlatform::MacOs | TargetPlatform::Other => {
            "libichor_eco_rt.a"
        }
    }
}

/// Emits `extern` C declarations for all `ichor_eco_*` functions from `runtime/ichor_eco_rt.h`.
pub fn emit_eco_extern_decls(out: &mut String) {
    for line in ECO_RUNTIME_H.lines() {
        let trimmed = line.trim();
        if trimmed.contains("ichor_eco_") && trimmed.ends_with(';') {
            out.push_str("extern ");
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out.push('\n');
}

/// Returns the exact C ABI signature `(param_types, return_type)` for an `eco_*` intrinsic.
/// Must stay in sync with `crates/ichor-typeck/src/eco_builtins.rs` and `runtime/ichor_eco_rt.h`.
pub fn eco_intrinsic_signature(callee: &str) -> Option<(&'static [Type], Type)> {
    use Type::{Bool, F64, I64, U64};
    match callee {
        // TCP Socket Intrinsics (eco_tcp_*)
        "eco_tcp_listen" => Some((&[U64, I64, I64], I64)),
        "eco_tcp_connect" => Some((&[U64, I64, I64], I64)),
        "eco_tcp_connect_timeout_ms" => Some((&[U64, I64, I64, I64], I64)),
        "eco_tcp_listen_loopback" => Some((&[I64], I64)),
        "eco_tcp_local_port" => Some((&[I64], I64)),
        "eco_tcp_accept" => Some((&[I64], I64)),
        "eco_tcp_connect_loopback" => Some((&[I64], I64)),
        "eco_tcp_send" => Some((&[I64, U64, I64], I64)),
        "eco_tcp_recv" => Some((&[I64, U64, I64], I64)),
        "eco_tcp_set_timeout_ms" => Some((&[I64, I64], I64)),
        "eco_tcp_close" => Some((&[I64], I64)),

        // SQLite3 C ABI Bridge Intrinsics (eco_sqlite_*)
        "eco_sqlite_is_available" => Some((&[], Bool)),
        "eco_sqlite_open" => Some((&[U64, I64], U64)),
        "eco_sqlite_open_v2" => Some((&[U64, I64, I64], U64)),
        "eco_sqlite_close" => Some((&[U64], I64)),
        "eco_sqlite_exec" => Some((&[U64, U64, I64], I64)),
        "eco_sqlite_prepare" => Some((&[U64, U64, I64], U64)),
        "eco_sqlite_bind_i64" => Some((&[U64, I64, I64], I64)),
        "eco_sqlite_bind_f64" => Some((&[U64, I64, F64], I64)),
        "eco_sqlite_bind_text" => Some((&[U64, I64, U64, I64], I64)),
        "eco_sqlite_bind_blob" => Some((&[U64, I64, U64, I64], I64)),
        "eco_sqlite_bind_null" => Some((&[U64, I64], I64)),
        "eco_sqlite_step" => Some((&[U64], I64)),
        "eco_sqlite_reset" => Some((&[U64], I64)),
        "eco_sqlite_clear_bindings" => Some((&[U64], I64)),
        "eco_sqlite_finalize" => Some((&[U64], I64)),
        "eco_sqlite_col_count" => Some((&[U64], I64)),
        "eco_sqlite_col_type" => Some((&[U64, I64], I64)),
        "eco_sqlite_col_i64" => Some((&[U64, I64], I64)),
        "eco_sqlite_col_f64" => Some((&[U64, I64], F64)),
        "eco_sqlite_col_bytes" => Some((&[U64, I64], I64)),
        "eco_sqlite_col_copy_text" => Some((&[U64, I64, U64, I64], I64)),
        "eco_sqlite_col_copy_blob" => Some((&[U64, I64, U64, I64], I64)),
        "eco_sqlite_changes" => Some((&[U64], I64)),
        "eco_sqlite_last_insert_rowid" => Some((&[U64], I64)),
        "eco_sqlite_errcode" => Some((&[U64], I64)),
        "eco_sqlite_errmsg" => Some((&[U64, U64, I64], I64)),
        "eco_sqlite_busy_timeout" => Some((&[U64, I64], I64)),

        // GPU / Windowing C ABI Bridge Intrinsics (eco_gpu_*)
        "eco_gpu_backend_kind" => Some((&[], I64)),
        "eco_gpu_surface_create" => Some((&[I64, I64], U64)),
        "eco_gpu_surface_resize" => Some((&[U64, I64, I64], I64)),
        "eco_gpu_surface_width" => Some((&[U64], I64)),
        "eco_gpu_surface_height" => Some((&[U64], I64)),
        "eco_gpu_surface_destroy" => Some((&[U64], I64)),
        "eco_gpu_clear" => Some((&[U64, I64], I64)),
        "eco_gpu_fill_rect" => Some((&[U64, I64, I64, I64, I64, I64], I64)),
        "eco_gpu_stroke_rect" => Some((&[U64, I64, I64, I64, I64, I64, I64], I64)),
        "eco_gpu_fill_rounded_rect" => Some((&[U64, I64, I64, I64, I64, I64, I64], I64)),
        "eco_gpu_draw_line" => Some((&[U64, I64, I64, I64, I64, I64, I64], I64)),
        "eco_gpu_draw_text" => Some((&[U64, I64, I64, U64, I64, I64, I64], I64)),
        "eco_gpu_read_pixel" => Some((&[U64, I64, I64], I64)),
        "eco_gpu_present" => Some((&[U64], I64)),
        "eco_gpu_export_ppm" => Some((&[U64, U64, I64], I64)),

        // Byte/Text Output Helper (eco_io_*)
        "eco_io_write_stdout" => Some((&[U64, I64], I64)),

        // Dynamic OpenSSL Memory-BIO TLS Bridge (eco_tls_*)
        "eco_tls_is_available" => Some((&[], Bool)),
        "eco_tls_ctx_new" => Some((&[I64], U64)),
        "eco_tls_ctx_free" => Some((&[U64], I64)),
        "eco_tls_ctx_set_verify" => Some((&[U64, I64], I64)),
        "eco_tls_ctx_load_ca_file" => Some((&[U64, U64, I64], I64)),
        "eco_tls_ctx_load_ca_pem" => Some((&[U64, U64, I64], I64)),
        "eco_tls_ctx_load_cert_key_file" => Some((&[U64, U64, I64, U64, I64], I64)),
        "eco_tls_ctx_load_cert_key_pem" => Some((&[U64, U64, I64, U64, I64], I64)),
        "eco_tls_ctx_set_alpn" => Some((&[U64, U64, I64], I64)),
        "eco_tls_session_new" => Some((&[U64, I64, U64, I64], U64)),
        "eco_tls_session_free" => Some((&[U64], I64)),
        "eco_tls_handshake" => Some((&[U64], I64)),
        "eco_tls_read" => Some((&[U64, U64, I64], I64)),
        "eco_tls_write" => Some((&[U64, U64, I64], I64)),
        "eco_tls_shutdown" => Some((&[U64], I64)),
        "eco_tls_feed_cipher" => Some((&[U64, U64, I64], I64)),
        "eco_tls_drain_cipher" => Some((&[U64, U64, I64], I64)),
        "eco_tls_pending_cipher" => Some((&[U64], I64)),
        "eco_tls_alpn_selected" => Some((&[U64, U64, I64], I64)),
        "eco_tls_protocol_version" => Some((&[U64], I64)),
        "eco_tls_peer_sni" => Some((&[U64, U64, I64], I64)),

        _ => None,
    }
}

fn fnv1a_64(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn compute_eco_cache_key(
    compiler: &str,
    opt_level: u8,
    target: &TargetConfig,
    sanitizer: SanitizerMode,
    platform: TargetPlatform,
) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    let mut feed = |bytes: &[u8]| {
        h1 = fnv1a_64(h1, bytes);
        h1 = fnv1a_64(h1, &[0xff]);
        h2 = fnv1a_64(h2, bytes);
        h2 = fnv1a_64(h2, &[0x5a]);
    };
    feed(b"ichor-eco-rt-static-lib-v3");
    feed(std::env::consts::ARCH.as_bytes());
    feed(std::env::consts::OS.as_bytes());
    feed(compiler.as_bytes());
    feed(&[opt_level]);
    feed(eco_static_lib_filename(platform).as_bytes());
    if let Some(cpu) = &target.target_cpu {
        feed(cpu.as_bytes());
    } else {
        feed(b"<default-cpu>");
    }
    for feat in &target.target_features {
        feed(feat.as_bytes());
    }
    feed(&[if target.fast_math { 1 } else { 0 }]);
    feed(sanitizer.as_str().as_bytes());
    feed(ECO_RUNTIME_H.as_bytes());
    feed(ECO_RUNTIME_C.as_bytes());
    format!("{:016x}{:016x}", h1, h2)
}

fn find_archiver(platform: TargetPlatform) -> &'static str {
    if platform == TargetPlatform::Windows {
        for tool in ["llvm-lib.exe", "llvm-lib", "lib.exe", "llvm-ar", "ar"] {
            if find_in_path(tool).is_some() {
                return tool;
            }
        }
        return "ar";
    }
    for tool in ["ar", "llvm-ar"] {
        if find_in_path(tool).is_some() {
            return tool;
        }
    }
    "ar"
}

/// Compiles and caches `libichor_eco_rt.a` (`ichor_eco_rt.lib` on Windows) in the default
/// system temp cache directory. Returns the path to the cached static library archive.
pub fn ensure_eco_runtime_static_lib(
    compiler: Option<&str>,
    opt_level: u8,
    target: &TargetConfig,
    sanitizer: SanitizerMode,
    platform: TargetPlatform,
) -> Result<PathBuf, Diagnostic> {
    let cache_dir = std::env::temp_dir().join("ichor-eco-rt-cache");
    ensure_eco_runtime_static_lib_in_dir(
        compiler, opt_level, target, sanitizer, platform, &cache_dir,
    )
}

/// Builds the C compiler flags used to compile `runtime/ichor_eco_rt.c`.
pub fn build_eco_compile_args(
    opt_level: u8,
    target: &TargetConfig,
    sanitizer: SanitizerMode,
    platform: TargetPlatform,
) -> Vec<String> {
    let opt_flag = match opt_level {
        0 => "-O0",
        1 => "-O1",
        2 => "-O2",
        _ => "-O3",
    };

    let mut args = vec!["-std=c11".to_string(), opt_flag.to_string()];
    if platform != TargetPlatform::Windows {
        args.push("-fPIC".to_string());
        args.push("-pthread".to_string());
    }
    if let Some(cpu) = &target.target_cpu {
        args.push(crate::host_target_cpu_flag(cpu));
    }
    for feat in &target.target_features {
        if let Ok((enabled, _, clang_name)) = parse_target_feature(feat) {
            if !clang_name.is_empty() {
                if enabled {
                    args.push(format!("-m{}", clang_name));
                } else {
                    args.push(format!("-mno-{}", clang_name));
                }
            }
        }
    }
    if target.fast_math {
        args.push("-ffast-math".to_string());
    } else {
        args.push("-ffp-contract=off".to_string());
    }
    if sanitizer == SanitizerMode::Thread && platform == TargetPlatform::Windows {
        args.push("-pthread".to_string());
    }
    for flag in sanitizer.compiler_flags() {
        args.push(flag.to_string());
    }
    args
}

/// Compiles and caches `libichor_eco_rt.a` (`ichor_eco_rt.lib` on Windows) in `cache_dir`,
/// keyed by a 128-bit content hash of the runtime C sources and compilation flags.
pub fn ensure_eco_runtime_static_lib_in_dir(
    compiler: Option<&str>,
    opt_level: u8,
    target: &TargetConfig,
    sanitizer: SanitizerMode,
    platform: TargetPlatform,
    cache_dir: &Path,
) -> Result<PathBuf, Diagnostic> {
    let cc: &str = match compiler {
        Some(c) => c,
        None => find_c_driver(),
    };
    let key = compute_eco_cache_key(cc, opt_level, target, sanitizer, platform);
    let entry_dir = cache_dir.join(&key);
    let lib_name = eco_static_lib_filename(platform);
    let final_lib = entry_dir.join(lib_name);
    if final_lib.is_file() {
        return Ok(final_lib);
    }

    std::fs::create_dir_all(&entry_dir).map_err(|e| {
        Diagnostic::error(
            "E0430",
            format!("failed to create eco runtime cache directory: {}", e),
            Span::dummy(),
        )
    })?;

    let pid = std::process::id();
    let seq = ECO_BUILD_SEQ.fetch_add(1, Ordering::Relaxed);
    let work_dir = cache_dir.join(format!(".tmp_eco_{}_{}", pid, seq));
    std::fs::create_dir_all(&work_dir).map_err(|e| {
        Diagnostic::error(
            "E0430",
            format!("failed to create eco runtime build dir: {}", e),
            Span::dummy(),
        )
    })?;

    let h_path = work_dir.join("ichor_eco_rt.h");
    let c_path = work_dir.join("ichor_eco_rt.c");
    let o_path = work_dir.join("ichor_eco_rt.o");
    let tmp_lib = entry_dir.join(format!(".{}.{}.{}.tmp", lib_name, pid, seq));

    let cleanup = || {
        let _ = std::fs::remove_dir_all(&work_dir);
    };

    if let Err(e) = std::fs::write(&h_path, ECO_RUNTIME_H)
        .and_then(|_| std::fs::write(&c_path, ECO_RUNTIME_C))
    {
        cleanup();
        return Err(Diagnostic::error(
            "E0430",
            format!("failed to write eco runtime C sources: {}", e),
            Span::dummy(),
        ));
    }

    let mut compile_cmd = Command::new(cc);
    for arg in build_eco_compile_args(opt_level, target, sanitizer, platform) {
        compile_cmd.arg(arg);
    }

    let compile_out = compile_cmd
        .arg("-I")
        .arg(&work_dir)
        .arg("-c")
        .arg(&c_path)
        .arg("-o")
        .arg(&o_path)
        .output();

    match compile_out {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            cleanup();
            return Err(Diagnostic::error(
                "E0431",
                format!(
                    "failed to compile ecosystem runtime ({}): {}",
                    cc,
                    String::from_utf8_lossy(&out.stderr)
                ),
                Span::dummy(),
            ));
        }
        Err(e) => {
            cleanup();
            return Err(Diagnostic::error(
                "E0432",
                format!("failed to invoke `{}` for ecosystem runtime: {}", cc, e),
                Span::dummy(),
            ));
        }
    }

    let archiver = find_archiver(platform);
    let mut ar_cmd = Command::new(archiver);
    if archiver.contains("lib") {
        ar_cmd
            .arg(format!("/OUT:{}", tmp_lib.display()))
            .arg(&o_path);
    } else {
        ar_cmd.arg("rcs").arg(&tmp_lib).arg(&o_path);
    }
    let ar_out = ar_cmd.output();
    cleanup();

    match ar_out {
        Ok(out) if out.status.success() => {
            if std::fs::rename(&tmp_lib, &final_lib).is_err() {
                let _ = std::fs::remove_file(&tmp_lib);
            }
            if final_lib.is_file() {
                Ok(final_lib)
            } else {
                Err(Diagnostic::error(
                    "E0431",
                    format!(
                        "ecosystem runtime static library was not created at {}",
                        final_lib.display()
                    ),
                    Span::dummy(),
                ))
            }
        }
        Ok(out) => {
            let _ = std::fs::remove_file(&tmp_lib);
            Err(Diagnostic::error(
                "E0431",
                format!(
                    "failed to archive ecosystem runtime ({}): {}",
                    archiver,
                    String::from_utf8_lossy(&out.stderr)
                ),
                Span::dummy(),
            ))
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_lib);
            Err(Diagnostic::error(
                "E0432",
                format!(
                    "failed to invoke archiver `{}` for ecosystem runtime: {}",
                    archiver, e
                ),
                Span::dummy(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_lib_filename_matches_platform() {
        assert_eq!(
            eco_static_lib_filename(TargetPlatform::Linux),
            "libichor_eco_rt.a"
        );
        assert_eq!(
            eco_static_lib_filename(TargetPlatform::MacOs),
            "libichor_eco_rt.a"
        );
        assert_eq!(
            eco_static_lib_filename(TargetPlatform::Windows),
            "ichor_eco_rt.lib"
        );
    }

    #[test]
    fn header_and_signature_table_cover_all_50_eco_intrinsics() {
        let mut header_count = 0usize;
        for line in ECO_RUNTIME_H.lines() {
            let trimmed = line.trim();
            if let Some(pos) = trimmed.find("ichor_eco_") {
                if let Some(paren) = trimmed[pos..].find('(') {
                    let sym = &trimmed[pos..pos + paren];
                    let intrinsic = sym.strip_prefix("ichor_").unwrap();
                    assert!(
                        eco_intrinsic_signature(intrinsic).is_some(),
                        "missing eco_intrinsic_signature entry for `{}`",
                        intrinsic
                    );
                    header_count += 1;
                }
            }
        }
        assert_eq!(header_count, 75, "expected 75 ichor_eco_* declarations");
    }

    #[test]
    fn cached_eco_static_lib_builds_reuses_and_keys_by_opt_level() {
        let cache_dir = std::env::temp_dir().join(format!(
            "ichor_eco_rt_unit_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&cache_dir);

        let target = TargetConfig::default();
        let platform = TargetPlatform::host();

        let lib_o2_first = ensure_eco_runtime_static_lib_in_dir(
            None,
            2,
            &target,
            SanitizerMode::None,
            platform,
            &cache_dir,
        )
        .expect("initial build of libichor_eco_rt.a should succeed");
        assert!(lib_o2_first.is_file());
        assert_eq!(
            lib_o2_first.file_name().and_then(|s| s.to_str()),
            Some(eco_static_lib_filename(platform))
        );

        let lib_o2_second = ensure_eco_runtime_static_lib_in_dir(
            None,
            2,
            &target,
            SanitizerMode::None,
            platform,
            &cache_dir,
        )
        .expect("cached lookup should succeed");
        assert_eq!(lib_o2_first, lib_o2_second);

        let lib_o0 = ensure_eco_runtime_static_lib_in_dir(
            None,
            0,
            &target,
            SanitizerMode::None,
            platform,
            &cache_dir,
        )
        .expect("distinct opt_level build should succeed");
        assert_ne!(lib_o2_first, lib_o0);
        assert!(lib_o0.is_file());

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn eco_compile_args_omit_fwrapv_and_enable_pthread_on_posix() {
        let target = TargetConfig::default();
        for platform in [TargetPlatform::Linux, TargetPlatform::MacOs] {
            for san in [
                SanitizerMode::None,
                SanitizerMode::Undefined,
                SanitizerMode::AddressAndUndefined,
            ] {
                let args = build_eco_compile_args(2, &target, san, platform);
                assert!(
                    !args.iter().any(|a| a == "-fwrapv"),
                    "eco runtime compile args must omit -fwrapv on {:?} for {:?}",
                    platform,
                    san
                );
                assert!(
                    args.iter().any(|a| a == "-pthread"),
                    "eco runtime compile args must include -pthread on {:?}",
                    platform
                );
            }
        }
        let win_args = build_eco_compile_args(
            2,
            &target,
            SanitizerMode::Undefined,
            TargetPlatform::Windows,
        );
        assert!(!win_args.iter().any(|a| a == "-fwrapv"));
        assert!(!win_args.iter().any(|a| a == "-pthread"));
    }
}
