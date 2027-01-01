use std::path::{Path, PathBuf};
use std::process::Command;

use ichor_mir::MirProgram;
use ichor_span::{Diagnostic, Span};

use crate::{parse_target_feature, LtoMode, SanitizerMode, TargetConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeSlices {
    pub needs_sys: bool,
    pub needs_sync: bool,
    pub needs_eco: bool,
    pub needs_rt: bool,
}

impl RuntimeSlices {
    /// Selects required C11 runtime slices for the C backend.
    pub fn from_mir_for_c(mir: &MirProgram) -> Self {
        let needs_sys = crate::c_backend::program_uses_sys_intrinsics(mir);
        let needs_rt = crate::c_backend::program_uses_rt_bridge(mir)
            || crate::c_backend::program_uses_mem_intrinsics(mir)
            || needs_sys;
        Self {
            needs_sys,
            needs_sync: crate::c_backend::program_uses_sync_intrinsics(mir),
            needs_eco: crate::c_backend::program_uses_eco_intrinsics(mir),
            needs_rt,
        }
    }

    /// Selects required C11 runtime slices for the LLVM backend.
    pub fn from_mir_for_llvm(mir: &MirProgram) -> Self {
        let needs_sys = crate::c_backend::program_uses_sys_intrinsics(mir);
        let needs_rt = crate::c_backend::program_uses_rt_bridge(mir) || needs_sys;
        Self {
            needs_sys,
            needs_sync: crate::c_backend::program_uses_sync_intrinsics(mir),
            needs_eco: crate::c_backend::program_uses_eco_intrinsics(mir),
            needs_rt,
        }
    }

    /// Returns `true` if any C11 runtime bridge slice needs to be compiled and linked.
    pub fn any(self) -> bool {
        self.needs_sys || self.needs_sync || self.needs_rt
    }

    /// Builds the combined C11 translation unit for the selected runtime slices.
    pub fn build_runtime_source(self) -> String {
        let mut rt_src = String::with_capacity(32768);
        if self.needs_sys {
            rt_src.push_str(crate::sys_runtime_c::SYS_RUNTIME_HEADERS);
        } else if self.needs_sync {
            rt_src.push_str(crate::sync_runtime_c::SYNC_RUNTIME_HEADERS);
        } else if self.needs_rt {
            rt_src.push_str("#if defined(__APPLE__) && !defined(_DARWIN_C_SOURCE)\n#define _DARWIN_C_SOURCE\n#endif\n#if !defined(__APPLE__) && !defined(_POSIX_C_SOURCE) && !defined(_GNU_SOURCE)\n#define _POSIX_C_SOURCE 200809L\n#endif\n");
        }
        rt_src.push_str("#include <stdint.h>\n");
        rt_src.push_str("#include <stdbool.h>\n");
        rt_src.push_str("#include <stdio.h>\n");
        rt_src.push_str("#include <stdlib.h>\n");
        rt_src.push_str("#include <string.h>\n\n");
        rt_src.push_str("#define ICHOR_RT_API\n\n");
        if self.needs_rt {
            rt_src.push_str(crate::rt_bridge_c::RT_BRIDGE_C);
            rt_src.push('\n');
        }
        if self.needs_sys {
            rt_src.push_str(crate::sys_runtime_c::SYS_RUNTIME_BODY);
            rt_src.push('\n');
        }
        if self.needs_sync {
            rt_src.push_str(crate::sync_runtime_c::SYNC_RUNTIME_BODY);
            rt_src.push('\n');
        }
        rt_src
    }
}

/// Returns the default on-disk cache directory for precompiled C11 runtime objects.
pub fn default_c_runtime_cache_dir() -> PathBuf {
    std::env::temp_dir().join("ichor-c-rt-cache")
}

fn fnv1a_64(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Computes a 128-bit content-addressed cache key for the compiled C11 runtime object.
pub fn compute_runtime_cache_key(
    rt_src: &str,
    compiler: &str,
    opt_level: u8,
    lto: LtoMode,
    target: &TargetConfig,
    sanitizer: SanitizerMode,
    uses_pthread: bool,
) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    let mut feed = |bytes: &[u8]| {
        h1 = fnv1a_64(h1, bytes);
        h1 = fnv1a_64(h1, &[0xff]);
        h2 = fnv1a_64(h2, bytes);
        h2 = fnv1a_64(h2, &[0x5a]);
    };
    feed(b"ichor-c-rt-cache-v4");
    feed(std::env::consts::ARCH.as_bytes());
    feed(std::env::consts::OS.as_bytes());
    feed(compiler.as_bytes());
    feed(&[opt_level]);
    let lto_tag: &[u8] = match lto {
        LtoMode::None => b"lto-none",
        LtoMode::Thin => b"lto-thin",
    };
    feed(lto_tag);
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
    feed(&[if uses_pthread { 1 } else { 0 }]);
    feed(rt_src.as_bytes());
    format!("{:016x}{:016x}", h1, h2)
}

/// Builds the C compiler flags used to compile cached C11 runtime objects.
pub fn build_runtime_compile_args(
    opt_level: u8,
    lto: LtoMode,
    target: &TargetConfig,
    sanitizer: SanitizerMode,
    uses_pthread: bool,
) -> Vec<String> {
    let opt_flag = match opt_level {
        0 => "-O0",
        1 => "-O1",
        2 => "-O2",
        _ => "-O3",
    };

    let mut args = vec!["-std=c11".to_string(), opt_flag.to_string()];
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
    if lto == LtoMode::Thin {
        args.push("-flto=thin".to_string());
    }
    if uses_pthread {
        args.push("-pthread".to_string());
    }
    for flag in sanitizer.compiler_flags() {
        args.push(flag.to_string());
    }
    args
}

/// Compiles (or reuses from `cache_dir`) the C11 runtime object file for the given slices and flags.
/// Uses a temporary output file and atomic `std::fs::rename` so concurrent builds never observe a
/// partially written object file.
pub fn ensure_cached_c_runtime_in_dir(
    slices: RuntimeSlices,
    compiler: &str,
    opt_level: u8,
    lto: LtoMode,
    target: &TargetConfig,
    sanitizer: SanitizerMode,
    cache_dir: &Path,
) -> Result<PathBuf, Diagnostic> {
    let rt_src = slices.build_runtime_source();
    let uses_pthread = !cfg!(target_os = "windows")
        && (slices.needs_sync || slices.needs_rt || sanitizer == SanitizerMode::Thread);
    let key = compute_runtime_cache_key(
        &rt_src,
        compiler,
        opt_level,
        lto,
        target,
        sanitizer,
        uses_pthread,
    );
    let cache_obj_path = cache_dir.join(format!("ichor_rt_{}.o", key));

    if cache_obj_path
        .metadata()
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
    {
        return Ok(cache_obj_path);
    }

    std::fs::create_dir_all(cache_dir).map_err(|e| {
        Diagnostic::error(
            "E0440",
            format!("failed to create C runtime cache directory: {}", e),
            Span::dummy(),
        )
    })?;

    let mut tmp_guard = crate::cgu::TempFileGuard::new();
    let tmp_c = tmp_guard.track(crate::cgu::unique_temp_path(&cache_obj_path, "rt.c"));
    let tmp_o = tmp_guard.track(crate::cgu::unique_temp_path(&cache_obj_path, "rt.tmp.o"));

    std::fs::write(&tmp_c, &rt_src).map_err(|e| {
        Diagnostic::error(
            "E0440",
            format!("failed to write temporary C runtime source: {}", e),
            Span::dummy(),
        )
    })?;

    let mut cmd = Command::new(compiler);
    for arg in build_runtime_compile_args(opt_level, lto, target, sanitizer, uses_pthread) {
        cmd.arg(arg);
    }

    let status = cmd.arg("-c").arg("-o").arg(&tmp_o).arg(&tmp_c).output();
    let _ = std::fs::remove_file(&tmp_c);

    match status {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            return Err(Diagnostic::error(
                "E0441",
                format!(
                    "cached C runtime compilation failed ({}): {}",
                    compiler,
                    String::from_utf8_lossy(&out.stderr)
                ),
                Span::dummy(),
            ));
        }
        Err(e) => {
            return Err(Diagnostic::error(
                "E0442",
                format!(
                    "failed to invoke C compiler `{}` for cached C runtime: {}",
                    compiler, e
                ),
                Span::dummy(),
            ));
        }
    }

    // Atomically publish the compiled runtime object so concurrent processes never observe a
    // partially written file.
    if let Err(rename_err) = std::fs::rename(&tmp_o, &cache_obj_path) {
        if !cache_obj_path
            .metadata()
            .map(|m| m.is_file() && m.len() > 0)
            .unwrap_or(false)
        {
            return Err(Diagnostic::error(
                "E0440",
                format!(
                    "failed to atomically store cached C runtime object: {}",
                    rename_err
                ),
                Span::dummy(),
            ));
        }
    }

    Ok(cache_obj_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_cache_key_differentiates_all_relevant_parameters() {
        let target = TargetConfig::default();
        let base_slices = RuntimeSlices {
            needs_sys: true,
            needs_sync: false,
            needs_eco: false,
            needs_rt: true,
        };
        let sync_slices = RuntimeSlices {
            needs_sys: true,
            needs_sync: true,
            needs_eco: false,
            needs_rt: true,
        };
        let base_src = base_slices.build_runtime_source();
        let sync_src = sync_slices.build_runtime_source();

        let k_base = compute_runtime_cache_key(
            &base_src,
            "clang",
            3,
            LtoMode::None,
            &target,
            SanitizerMode::None,
            false,
        );
        let k_opt = compute_runtime_cache_key(
            &base_src,
            "clang",
            2,
            LtoMode::None,
            &target,
            SanitizerMode::None,
            false,
        );
        let k_lto = compute_runtime_cache_key(
            &base_src,
            "clang",
            3,
            LtoMode::Thin,
            &target,
            SanitizerMode::None,
            false,
        );
        let mut target_cpu = target.clone();
        target_cpu.target_cpu = Some("x86-64".to_string());
        let k_cpu = compute_runtime_cache_key(
            &base_src,
            "clang",
            3,
            LtoMode::None,
            &target_cpu,
            SanitizerMode::None,
            false,
        );
        let mut target_feat = target.clone();
        target_feat.target_features.push("+avx2".to_string());
        let k_feat = compute_runtime_cache_key(
            &base_src,
            "clang",
            3,
            LtoMode::None,
            &target_feat,
            SanitizerMode::None,
            false,
        );
        let mut target_fm = target.clone();
        target_fm.fast_math = true;
        let k_fm = compute_runtime_cache_key(
            &base_src,
            "clang",
            3,
            LtoMode::None,
            &target_fm,
            SanitizerMode::None,
            false,
        );
        let k_san = compute_runtime_cache_key(
            &base_src,
            "clang",
            3,
            LtoMode::None,
            &target,
            SanitizerMode::Address,
            false,
        );
        let k_pthread = compute_runtime_cache_key(
            &base_src,
            "clang",
            3,
            LtoMode::None,
            &target,
            SanitizerMode::None,
            true,
        );
        let k_slices = compute_runtime_cache_key(
            &sync_src,
            "clang",
            3,
            LtoMode::None,
            &target,
            SanitizerMode::None,
            true,
        );

        assert_ne!(k_base, k_opt);
        assert_ne!(k_base, k_lto);
        assert_ne!(k_base, k_cpu);
        assert_ne!(k_base, k_feat);
        assert_ne!(k_base, k_fm);
        assert_ne!(k_base, k_san);
        assert_ne!(k_base, k_pthread);
        assert_ne!(k_base, k_slices);
        assert_ne!(k_pthread, k_slices);
    }

    #[test]
    fn ensure_cached_c_runtime_separates_thinlto_and_reuses_hits() {
        let cache_dir = crate::cgu::unique_temp_path(
            &std::env::temp_dir().join("ichor_shared_c_rt_cache_lto_test"),
            "dir",
        );
        let slices = RuntimeSlices {
            needs_sys: false,
            needs_sync: false,
            needs_eco: false,
            needs_rt: true,
        };
        let target = TargetConfig::default();

        let obj_none_1 = ensure_cached_c_runtime_in_dir(
            slices,
            "clang",
            3,
            LtoMode::None,
            &target,
            SanitizerMode::None,
            &cache_dir,
        )
        .expect("LtoMode::None runtime build should succeed");
        assert!(obj_none_1.exists());
        let mtime_none_1 = std::fs::metadata(&obj_none_1).unwrap().modified().unwrap();

        let obj_none_2 = ensure_cached_c_runtime_in_dir(
            slices,
            "clang",
            3,
            LtoMode::None,
            &target,
            SanitizerMode::None,
            &cache_dir,
        )
        .expect("LtoMode::None second lookup should hit cache");
        assert_eq!(obj_none_1, obj_none_2);
        let mtime_none_2 = std::fs::metadata(&obj_none_2).unwrap().modified().unwrap();
        assert_eq!(mtime_none_1, mtime_none_2);

        let obj_thin_1 = ensure_cached_c_runtime_in_dir(
            slices,
            "clang",
            3,
            LtoMode::Thin,
            &target,
            SanitizerMode::None,
            &cache_dir,
        )
        .expect("LtoMode::Thin runtime build should succeed");
        assert!(obj_thin_1.exists());
        assert_ne!(
            obj_none_1, obj_thin_1,
            "ThinLTO and non-LTO runtime objects must have distinct cache paths"
        );
        let mtime_thin_1 = std::fs::metadata(&obj_thin_1).unwrap().modified().unwrap();

        let obj_thin_2 = ensure_cached_c_runtime_in_dir(
            slices,
            "clang",
            3,
            LtoMode::Thin,
            &target,
            SanitizerMode::None,
            &cache_dir,
        )
        .expect("LtoMode::Thin second lookup should hit cache");
        assert_eq!(obj_thin_1, obj_thin_2);
        let mtime_thin_2 = std::fs::metadata(&obj_thin_2).unwrap().modified().unwrap();
        assert_eq!(mtime_thin_1, mtime_thin_2);

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn runtime_compile_args_omit_fwrapv_and_detect_signed_overflow_under_ubsan() {
        let target = TargetConfig::default();
        for san in [
            SanitizerMode::None,
            SanitizerMode::Undefined,
            SanitizerMode::AddressAndUndefined,
        ] {
            let args = build_runtime_compile_args(1, LtoMode::None, &target, san, true);
            assert!(
                !args.iter().any(|a| a == "-fwrapv"),
                "runtime compile args must omit -fwrapv for {:?}",
                san
            );
            assert!(
                args.iter().any(|a| a == "-pthread"),
                "runtime compile args must include -pthread when uses_pthread is true"
            );
        }

        // Verify that an intentional signed overflow aborts when compiled with runtime UBSan flags.
        let cc = if crate::linker::find_in_path("gcc").is_some() {
            "gcc"
        } else {
            crate::linker::find_c_driver()
        };
        let work_dir = crate::cgu::unique_temp_path(
            &std::env::temp_dir().join("ichor_rt_ubsan_overflow_test"),
            "dir",
        );
        std::fs::create_dir_all(&work_dir).unwrap();
        let src_path = work_dir.join("overflow.c");
        let bin_path = work_dir.join("overflow_bin");
        std::fs::write(
            &src_path,
            "#include <limits.h>\n#include <stdint.h>\nint main(void) {\n    volatile int64_t x = INT64_MAX;\n    volatile int64_t y = x + 10;\n    return (int)(y == 0);\n}\n",
        )
        .unwrap();

        let args = build_runtime_compile_args(
            1,
            LtoMode::None,
            &target,
            SanitizerMode::Undefined,
            !cfg!(target_os = "windows"),
        );
        let mut cmd = Command::new(cc);
        for arg in &args {
            cmd.arg(arg);
        }
        for flag in SanitizerMode::Undefined.link_flags() {
            cmd.arg(flag);
        }
        let build_out = cmd.arg(&src_path).arg("-o").arg(&bin_path).output().unwrap();
        if build_out.status.success() {
            let run_out = Command::new(&bin_path)
                .env("UBSAN_OPTIONS", "halt_on_error=1")
                .output()
                .unwrap();
            assert!(
                !run_out.status.success(),
                "signed integer overflow must abort under UBSan when -fwrapv is omitted"
            );
        }
        let _ = std::fs::remove_dir_all(&work_dir);
    }
}
