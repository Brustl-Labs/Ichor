use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    compile_file, compile_source, render_diagnostics, Backend, CompileOptions, EmitKind,
};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

const ALL_BACKENDS: [Backend; 4] = [
    Backend::C,
    Backend::Llvm,
    Backend::Cranelift,
    Backend::Native,
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn temp_bin_path(prefix: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ichor_safety_{}_{}_{}",
        prefix,
        std::process::id(),
        id
    ))
}

fn execute_compiled_binary(bin: &Path) -> Output {
    const MAX_ATTEMPTS: usize = 50;
    for attempt in 0..MAX_ATTEMPTS {
        match Command::new(bin).output() {
            Ok(output) => return output,
            Err(err)
                if (err.kind() == std::io::ErrorKind::ExecutableFileBusy
                    || err.raw_os_error() == Some(26))
                    && attempt + 1 < MAX_ATTEMPTS =>
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(err) => panic!("failed to execute compiled binary: {:?}", err),
        }
    }
    unreachable!()
}

fn compile_and_run_source(
    source: &str,
    backend: Backend,
    opt_level: u8,
    overflow_checks: Option<bool>,
) -> Output {
    let bin = temp_bin_path(&format!("{:?}_o{}", backend, opt_level));
    let opts = CompileOptions {
        backend,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        overflow_checks,
        ..Default::default()
    };
    if let Err(diags) = compile_source(source, &opts) {
        panic!(
            "compilation failed ({:?} -O{} overflow={:?}):\n{}",
            backend,
            opt_level,
            overflow_checks,
            render_diagnostics("test.ichor", source, &diags)
        );
    }
    let output = execute_compiled_binary(&bin);
    let _ = std::fs::remove_file(&bin);
    output
}

fn compile_file_temp_source(source: &str, backend: Backend, opt_level: u8) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = workspace_root().join("target").join("ichor_test_sources");
    std::fs::create_dir_all(&tmp_dir).expect("create target/ichor_test_sources");
    let src_path = tmp_dir.join(format!("test_{}_{}.ichor", std::process::id(), id));
    std::fs::write(&src_path, source).expect("write temp source");

    let bin = temp_bin_path(&format!("file_{:?}_o{}", backend, opt_level));
    let opts = CompileOptions {
        backend,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..Default::default()
    };
    let res = compile_file(&src_path, &opts);
    let _ = std::fs::remove_file(&src_path);
    if let Err(diags) = res {
        panic!(
            "compile_file failed ({:?} -O{}):\n{}",
            backend,
            opt_level,
            render_diagnostics("temp.ichor", source, &diags)
        );
    }
    bin
}

// ============================================================================
// Acceptance Criterion 1: MIR Bounds Checks Across All 4 Backends
// ============================================================================

#[test]
fn oob_array_write_traps_on_all_backends_debug_and_release() {
    let src = r#"
        fn main() {
            let mut arr: [i64; 2] = [10, 20];
            arr[2] = 99;
            println_i64(arr[0]);
        }
    "#;

    for backend in ALL_BACKENDS {
        for opt_level in [0u8, 2u8] {
            let output = compile_and_run_source(src, backend, opt_level, None);
            assert!(
                !output.status.success(),
                "expected OOB write arr[2] = 99 to trap on {:?} --opt={}, but got status {:?}",
                backend,
                opt_level,
                output.status
            );
        }
    }
}

#[test]
fn oob_array_read_and_negative_index_trap_on_all_backends() {
    let src_oob_read = r#"
        fn read_at(i: i64) -> i64 {
            let arr: [i64; 2] = [10, 20];
            return arr[i];
        }
        fn main() {
            println_i64(read_at(2));
        }
    "#;
    let src_neg_read = r#"
        fn read_at(i: i64) -> i64 {
            let arr: [i64; 2] = [10, 20];
            return arr[i];
        }
        fn main() {
            println_i64(read_at(-1));
        }
    "#;

    for src in [src_oob_read, src_neg_read] {
        for backend in ALL_BACKENDS {
            for opt_level in [0u8, 2u8] {
                let output = compile_and_run_source(src, backend, opt_level, None);
                assert!(
                    !output.status.success(),
                    "expected OOB/negative read to trap on {:?} --opt={}, got {:?}",
                    backend,
                    opt_level,
                    output.status
                );
            }
        }
    }
}

#[test]
fn in_bounds_array_and_loop_succeed_on_all_backends() {
    let src = r#"
        fn main() {
            let mut arr: [i64; 4] = [10, 20, 30, 40];
            arr[3] = 42;
            let mut sum: i64 = 0;
            let mut i: i64 = 0;
            while i < 4 {
                sum = sum + arr[i];
                i = i + 1;
            }
            println_i64(sum);
        }
    "#;

    for backend in ALL_BACKENDS {
        for opt_level in [0u8, 2u8] {
            let output = compile_and_run_source(src, backend, opt_level, None);
            assert!(
                output.status.success(),
                "in-bounds array loop failed on {:?} --opt={}: {:?}",
                backend,
                opt_level,
                output.status
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                "102",
                "wrong sum on {:?} --opt={}",
                backend,
                opt_level
            );
        }
    }
}

// ============================================================================
// Acceptance Criterion 2: Debug Overflow Trapping & Release Defined Wrapping
// ============================================================================

#[test]
fn i64_max_plus_one_gt_x_traps_in_debug_and_wraps_to_zero_in_release() {
    let src = r#"
        fn check_overflow(x: i64) -> i64 {
            if (x + 1) > x {
                return 1;
            }
            return 0;
        }
        fn main() {
            let max_v: i64 = 9223372036854775807;
            println_i64(check_overflow(max_v));
        }
    "#;

    for backend in ALL_BACKENDS {
        let dbg_out = compile_and_run_source(src, backend, 0, None);
        assert!(
            !dbg_out.status.success(),
            "expected x + 1 at i64::MAX to trap at --opt=0 on {:?}, got {:?}",
            backend,
            dbg_out.status
        );

        let rel_out = compile_and_run_source(src, backend, 2, None);
        assert!(
            rel_out.status.success(),
            "expected x + 1 at i64::MAX to wrap cleanly at --opt=2 on {:?}, got {:?}",
            backend,
            rel_out.status
        );
        assert_eq!(
            String::from_utf8_lossy(&rel_out.stdout).trim(),
            "0",
            "expected (x + 1 > x) == 0 at i64::MAX on {:?} --opt=2",
            backend
        );
    }
}

#[test]
fn signed_and_unsigned_overflow_ops_trap_debug_and_wrap_release_on_all_backends() {
    let cases: [(&str, &str, &str); 6] = [
        (
            "i64_sub_underflow",
            r#"
                fn f(x: i64) -> i64 { return x - 1; }
                fn main() {
                    let min_v: i64 = (0x8000000000000000 as u64) as i64;
                    println_i64(f(min_v));
                }
            "#,
            "9223372036854775807",
        ),
        (
            "i64_mul_overflow",
            r#"
                fn f(x: i64) -> i64 { return x * 2; }
                fn main() {
                    let max_v: i64 = 9223372036854775807;
                    println_i64(f(max_v));
                }
            "#,
            "-2",
        ),
        (
            "i64_neg_min_overflow",
            r#"
                fn f(x: i64) -> i64 { return -x; }
                fn main() {
                    let min_v: i64 = (0x8000000000000000 as u64) as i64;
                    println_i64(f(min_v));
                }
            "#,
            "-9223372036854775808",
        ),
        (
            "u64_add_overflow",
            r#"
                fn f(x: u64) -> u64 { return x + (1 as u64); }
                fn main() {
                    let max_u: u64 = 0xffffffffffffffff as u64;
                    println_i64(f(max_u) as i64);
                }
            "#,
            "0",
        ),
        (
            "u64_sub_underflow",
            r#"
                fn f(x: u64) -> u64 { return x - (1 as u64); }
                fn main() {
                    println_i64(f(0 as u64) as i64);
                }
            "#,
            "-1",
        ),
        (
            "u64_mul_overflow",
            r#"
                fn f(x: u64) -> u64 { return x * (2 as u64); }
                fn main() {
                    let max_u: u64 = 0xffffffffffffffff as u64;
                    println_i64(f(max_u) as i64);
                }
            "#,
            "-2",
        ),
    ];

    for (name, src, expected_rel) in cases {
        for backend in ALL_BACKENDS {
            let dbg_out = compile_and_run_source(src, backend, 0, None);
            assert!(
                !dbg_out.status.success(),
                "[{}] expected trap at --opt=0 on {:?}, got {:?}",
                name,
                backend,
                dbg_out.status
            );

            let rel_out = compile_and_run_source(src, backend, 2, None);
            assert!(
                rel_out.status.success(),
                "[{}] expected release wrap at --opt=2 on {:?}, got {:?}",
                name,
                backend,
                rel_out.status
            );
            assert_eq!(
                String::from_utf8_lossy(&rel_out.stdout).trim(),
                expected_rel,
                "[{}] unexpected release result on {:?}",
                name,
                backend
            );
        }
    }
}

#[test]
fn explicit_overflow_checks_option_overrides_opt_level() {
    let src = r#"
        fn main() {
            let x: i64 = 9223372036854775807;
            let y: i64 = x + 1;
            println_i64(y);
        }
    "#;

    // Explicit overflow_checks=true traps even at --opt=2 (and optimizer must not constant-fold it away)
    for backend in ALL_BACKENDS {
        let out = compile_and_run_source(src, backend, 2, Some(true));
        assert!(
            !out.status.success(),
            "expected overflow_checks=Some(true) to trap at --opt=2 on {:?}",
            backend
        );
    }

    // Explicit overflow_checks=false wraps even at --opt=0
    for backend in ALL_BACKENDS {
        let out = compile_and_run_source(src, backend, 0, Some(false));
        assert!(
            out.status.success(),
            "expected overflow_checks=Some(false) to wrap at --opt=0 on {:?}",
            backend
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "-9223372036854775808"
        );
    }
}

// ============================================================================
// Acceptance Criterion 3: MIR RCE Inspection
// ============================================================================

#[test]
fn mir_rce_eliminates_constant_and_bounded_loop_checks_but_keeps_dynamic_and_oob() {
    let src = r#"
        fn const_in_bounds() -> i64 {
            let arr: [i64; 4] = [1, 2, 3, 4];
            return arr[0] + arr[3];
        }

        fn bounded_loop() -> i64 {
            let arr: [i64; 4] = [1, 2, 3, 4];
            let mut sum: i64 = 0;
            let mut i: i64 = 0;
            while i < 4 {
                sum = sum + arr[i];
                i = i + 1;
            }
            return sum;
        }

        fn dynamic_index(idx: i64) -> i64 {
            let arr: [i64; 4] = [1, 2, 3, 4];
            return arr[idx];
        }

        fn oob_const() -> i64 {
            let arr: [i64; 4] = [1, 2, 3, 4];
            return arr[4];
        }

        fn main() {
            println_i64(const_in_bounds() + bounded_loop() + dynamic_index(1));
        }
    "#;

    let tokens = ichor_lexer::lex(src).unwrap();
    let ast = ichor_parser::parse(&tokens).unwrap();
    let typed = ichor_typeck::check_program(&ast).unwrap();
    let mut mir = ichor_mir::lower_program(&ast, &typed);

    let count_bounds_checks = |prog: &ichor_mir::MirProgram, fn_name: &str| -> usize {
        let f = prog
            .functions
            .iter()
            .find(|f| f.name == fn_name)
            .unwrap_or_else(|| panic!("missing MIR function {}", fn_name));
        f.blocks
            .iter()
            .flat_map(|b| b.stmts.iter())
            .filter(|s| matches!(s, ichor_mir::MirStmt::BoundsCheck { .. }))
            .count()
    };

    // Before optimization: every indexing site has a BoundsCheck.
    assert_eq!(count_bounds_checks(&mir, "const_in_bounds"), 2);
    assert_eq!(count_bounds_checks(&mir, "bounded_loop"), 1);
    assert_eq!(count_bounds_checks(&mir, "dynamic_index"), 1);
    assert_eq!(count_bounds_checks(&mir, "oob_const"), 1);

    ichor_mir::optimize_mir(&mut mir);

    // After optimization: constant in-bounds and bounded 0..N loop checks are eliminated,
    // while dynamic and OOB constant checks are strictly preserved.
    assert_eq!(
        count_bounds_checks(&mir, "const_in_bounds"),
        0,
        "RCE should eliminate constant in-bounds checks"
    );
    assert_eq!(
        count_bounds_checks(&mir, "bounded_loop"),
        0,
        "RCE should eliminate bounded 0..N loop checks"
    );
    assert_eq!(
        count_bounds_checks(&mir, "dynamic_index"),
        1,
        "RCE must retain checks for dynamic indices"
    );
    assert_eq!(
        count_bounds_checks(&mir, "oob_const"),
        1,
        "RCE must retain checks for out-of-bounds constants"
    );
}

// ============================================================================
// Acceptance Criterion 4: std::num Arithmetic Helpers
// ============================================================================

#[test]
fn std_num_arithmetic_helpers_work_at_debug_and_release() {
    let src = r#"
        import std::num;

        fn main() {
            let max_i = i64_max();
            let min_i = i64_min();
            let max_u = u64_max();

            // checked_* i64
            let ca_ov = checked_add(max_i, 1);
            let ca_ok = checked_add(10, 32);
            let cs_ov = checked_sub(min_i, 1);
            let cm_ov1 = checked_mul(max_i, 2);
            let cm_ov2 = checked_mul(min_i, -1);
            let cm_ok = checked_mul(6, 7);

            // wrapping_* i64
            let wa = wrapping_add(max_i, 1);
            let ws = wrapping_sub(min_i, 1);
            let wm = wrapping_mul(max_i, 2);

            // saturating_* i64
            let sa_hi = saturating_add(max_i, 1);
            let sa_lo = saturating_add(min_i, -1);
            let ss_lo = saturating_sub(min_i, 1);
            let sm_hi = saturating_mul(min_i, -1);
            let sm_lo = saturating_mul(max_i, -2);

            // u64 variants
            let cau_ov = checked_add_u64(max_u, 1 as u64);
            let csu_ov = checked_sub_u64(0 as u64, 1 as u64);
            let cmu_ov = checked_mul_u64(max_u, 2 as u64);
            let wau = wrapping_add_u64(max_u, 1 as u64);
            let wsu = wrapping_sub_u64(0 as u64, 1 as u64);
            let wmu = wrapping_mul_u64(max_u, 2 as u64);
            let sau = saturating_add_u64(max_u, 1 as u64);
            let ssu = saturating_sub_u64(0 as u64, 1 as u64);
            let smu = saturating_mul_u64(max_u, 2 as u64);

            let mut ok: i64 = 1;
            if ca_ov.valid { ok = 0; }
            if !ca_ok.valid { ok = 0; }
            if ca_ok.value != 42 { ok = 0; }
            if cs_ov.valid { ok = 0; }
            if cm_ov1.valid { ok = 0; }
            if cm_ov2.valid { ok = 0; }
            if !cm_ok.valid { ok = 0; }
            if cm_ok.value != 42 { ok = 0; }

            if wa != min_i { ok = 0; }
            if ws != max_i { ok = 0; }
            if wm != -2 { ok = 0; }

            if sa_hi != max_i { ok = 0; }
            if sa_lo != min_i { ok = 0; }
            if ss_lo != min_i { ok = 0; }
            if sm_hi != max_i { ok = 0; }
            if sm_lo != min_i { ok = 0; }

            if cau_ov.valid { ok = 0; }
            if csu_ov.valid { ok = 0; }
            if cmu_ov.valid { ok = 0; }
            if wau != (0 as u64) { ok = 0; }
            if wsu != max_u { ok = 0; }
            if wmu != (max_u - (1 as u64)) { ok = 0; }
            if sau != max_u { ok = 0; }
            if ssu != (0 as u64) { ok = 0; }
            if smu != max_u { ok = 0; }

            println_i64(ok);
        }
    "#;

    for opt_level in [0u8, 2u8] {
        let bin = compile_file_temp_source(src, Backend::Auto, opt_level);
        let out = execute_compiled_binary(&bin);
        let _ = std::fs::remove_file(&bin);
        assert!(
            out.status.success(),
            "std::num test failed at --opt={}: {:?}",
            opt_level,
            out.status
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "1",
            "std::num assertions failed at --opt={}",
            opt_level
        );
    }
}

// ============================================================================
// Acceptance Criterion 5: OS CSPRNG-Seeded Default Hashing
// ============================================================================

#[test]
fn hasher_default_secure_produces_distinct_keys_across_processes() {
    let src = r#"
        import std::collections::hash_map;

        fn main() {
            let sec = hasher_default_secure();
            let fast = hasher_fast();
            println_i64(sec.k0 as i64);
            println_i64(sec.k1 as i64);
            println_i64(fast.k0 as i64);
            println_i64(fast.k1 as i64);
        }
    "#;

    let bin = compile_file_temp_source(src, Backend::Auto, 0);
    let out1 = execute_compiled_binary(&bin);
    let out2 = execute_compiled_binary(&bin);
    let _ = std::fs::remove_file(&bin);

    assert!(out1.status.success(), "process 1 failed: {:?}", out1.status);
    assert!(out2.status.success(), "process 2 failed: {:?}", out2.status);

    let lines1: Vec<String> = String::from_utf8_lossy(&out1.stdout)
        .lines()
        .map(|s| s.trim().to_string())
        .collect();
    let lines2: Vec<String> = String::from_utf8_lossy(&out2.stdout)
        .lines()
        .map(|s| s.trim().to_string())
        .collect();

    assert_eq!(lines1.len(), 4);
    assert_eq!(lines2.len(), 4);

    // Secure hasher keys must differ across separate process invocations.
    let sec1 = (&lines1[0], &lines1[1]);
    let sec2 = (&lines2[0], &lines2[1]);
    assert_ne!(
        sec1, sec2,
        "hasher_default_secure() returned identical (k0, k1) across two separate processes: {:?}",
        sec1
    );

    // Fast hasher remains deterministic across processes.
    assert_eq!(lines1[2], lines2[2]);
    assert_eq!(lines1[3], lines2[3]);
}
