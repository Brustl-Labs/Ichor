use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_codegen::{compile_to_executable, Backend, CodegenOptions};
use ichor_driver::{compile_source, render_diagnostics, CompileOptions, EmitKind};
use ichor_mir::{BasicBlock, MirFunction, MirProgram, Terminator};
use ichor_typeck::Type;

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

const ALL_BACKENDS: [Backend; 4] = [
    Backend::Native,
    Backend::Cranelift,
    Backend::Llvm,
    Backend::C,
];

fn temp_bin_path(prefix: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ichor_trap_sem_{}_{}_{}",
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

fn compile_and_run(source: &str, backend: Backend, opt_level: u8) -> Output {
    let bin = temp_bin_path(&format!("{:?}_o{}", backend, opt_level));
    let opts = CompileOptions {
        backend,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..Default::default()
    };
    if let Err(diags) = compile_source(source, &opts) {
        panic!(
            "compilation failed ({:?} -O{}):\n{}",
            backend,
            opt_level,
            render_diagnostics("test.ichor", source, &diags)
        );
    }
    let out = execute_compiled_binary(&bin);
    let _ = std::fs::remove_file(&bin);
    out
}

fn assert_trapped(out: &Output, label: &str, backend: Backend, opt_level: u8) {
    assert!(
        !out.status.success(),
        "{} should trap (not succeed) on {:?} -O{}, stdout={:?}, stderr={:?}",
        label,
        backend,
        opt_level,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert!(
            out.status.signal().is_some(),
            "{} should terminate via trap signal on {:?} -O{}, got exit code {:?}",
            label,
            backend,
            opt_level,
            out.status.code()
        );
    }
}

#[test]
fn div_and_rem_by_zero_trap_across_all_backends() {
    let cases = [
        (
            "i64_div_zero_dynamic",
            r#"
            fn denom() -> i64 { return 0; }
            fn main() {
                let d: i64 = denom();
                let x: i64 = 42 / d;
                println_i64(x);
            }
            "#,
        ),
        (
            "i64_rem_zero_dynamic",
            r#"
            fn denom() -> i64 { return 0; }
            fn main() {
                let d: i64 = denom();
                let x: i64 = 42 % d;
                println_i64(x);
            }
            "#,
        ),
        (
            "u64_div_zero_dynamic",
            r#"
            fn denom() -> u64 { return 0 as u64; }
            fn main() {
                let a: u64 = 42 as u64;
                let d: u64 = denom();
                let x: u64 = a / d;
                println_i64(x as i64);
            }
            "#,
        ),
        (
            "i32_div_zero_const",
            r#"
            fn main() {
                let a: i32 = 10 as i32;
                let b: i32 = 0 as i32;
                let c: i32 = a / b;
                println_i64(c as i64);
            }
            "#,
        ),
    ];

    for (label, src) in cases {
        for backend in ALL_BACKENDS {
            for opt_level in [0u8, 2u8] {
                let out = compile_and_run(src, backend, opt_level);
                assert_trapped(&out, label, backend, opt_level);
            }
        }
    }
}

#[test]
fn signed_int_min_div_and_rem_neg_one_trap_across_all_backends() {
    let cases = [
        (
            "i64_min_div_neg1",
            r#"
            fn make_min() -> i64 { return -9223372036854775807 - 1; }
            fn make_neg1() -> i64 { return -1; }
            fn main() {
                let a: i64 = make_min();
                let b: i64 = make_neg1();
                let q: i64 = a / b;
                println_i64(q);
            }
            "#,
        ),
        (
            "i64_min_rem_neg1",
            r#"
            fn make_min() -> i64 { return -9223372036854775807 - 1; }
            fn make_neg1() -> i64 { return -1; }
            fn main() {
                let a: i64 = make_min();
                let b: i64 = make_neg1();
                let r: i64 = a % b;
                println_i64(r);
            }
            "#,
        ),
        (
            "i32_min_div_neg1",
            r#"
            fn make_min32() -> i32 { return (-2147483647 - 1) as i32; }
            fn make_neg1_32() -> i32 { return (-1) as i32; }
            fn main() {
                let a: i32 = make_min32();
                let b: i32 = make_neg1_32();
                let q: i32 = a / b;
                println_i64(q as i64);
            }
            "#,
        ),
        (
            "i32_min_rem_neg1",
            r#"
            fn make_min32() -> i32 { return (-2147483647 - 1) as i32; }
            fn make_neg1_32() -> i32 { return (-1) as i32; }
            fn main() {
                let a: i32 = make_min32();
                let b: i32 = make_neg1_32();
                let r: i32 = a % b;
                println_i64(r as i64);
            }
            "#,
        ),
    ];

    for (label, src) in cases {
        for backend in ALL_BACKENDS {
            for opt_level in [0u8, 2u8] {
                let out = compile_and_run(src, backend, opt_level);
                assert_trapped(&out, label, backend, opt_level);
            }
        }
    }
}

#[test]
fn oversized_shifts_mask_modulo_bit_width_across_all_backends() {
    let src = r#"
        fn shift_i32_shl(x: i32, s: i32) -> i32 { return x << s; }
        fn shift_i32_shr(x: i32, s: i32) -> i32 { return x >> s; }
        fn shift_u32_shl(x: u32, s: u32) -> u32 { return x << s; }
        fn shift_u32_shr(x: u32, s: u32) -> u32 { return x >> s; }
        fn shift_i64_shl(x: i64, s: i64) -> i64 { return x << s; }
        fn shift_i64_shr(x: i64, s: i64) -> i64 { return x >> s; }
        fn shift_u64_shl(x: u64, s: u64) -> u64 { return x << s; }
        fn shift_u64_shr(x: u64, s: u64) -> u64 { return x >> s; }

        fn main() {
            // i32: mask & 31
            println_i64(shift_i32_shl(1 as i32, 32 as i32) as i64);      // 1 << 0 = 1
            println_i64(shift_i32_shl(1 as i32, 33 as i32) as i64);      // 1 << 1 = 2
            println_i64(shift_i32_shl(1 as i32, 31 as i32) as i64);      // -2147483648
            println_i64(shift_i32_shr((-8) as i32, 33 as i32) as i64);   // -8 >> 1 = -4
            println_i64(((1 as i32) << (32 as i32)) as i64);             // const: 1
            println_i64(((1 as i32) << (31 as i32)) as i64);             // const: -2147483648

            // u32: mask & 31
            println_i64(shift_u32_shl(1 as u32, 32 as u32) as i64);      // 1
            println_i64(shift_u32_shl(1 as u32, 33 as u32) as i64);      // 2
            println_i64(shift_u32_shl(1 as u32, 31 as u32) as i64);      // 2147483648
            let hi32: u32 = shift_u32_shl(1 as u32, 31 as u32);
            println_i64(shift_u32_shr(hi32, 33 as u32) as i64);          // 1073741824
            println_i64(shift_u32_shr(hi32, 32 as u32) as i64);          // 2147483648

            // i64: mask & 63
            println_i64(shift_i64_shl(1, 64));                           // 1
            println_i64(shift_i64_shl(1, 65));                           // 2
            println_i64(shift_i64_shr(-16, 65));                         // -8
            println_i64(1 << 64);                                        // const: 1

            // u64: mask & 63
            println_i64(shift_u64_shl(1 as u64, 64 as u64) as i64);      // 1
            println_i64(shift_u64_shl(1 as u64, 65 as u64) as i64);      // 2
            let hi64: u64 = shift_u64_shl(1 as u64, 63 as u64);
            println_i64(shift_u64_shr(hi64, 65 as u64) as i64);          // 4611686018427387904
        }
    "#;

    let expected = [
        "1",
        "2",
        "-2147483648",
        "-4",
        "1",
        "-2147483648",
        "1",
        "2",
        "2147483648",
        "1073741824",
        "2147483648",
        "1",
        "2",
        "-8",
        "1",
        "1",
        "2",
        "4611686018427387904",
    ]
    .join("\n");

    for backend in ALL_BACKENDS {
        for opt_level in [0u8, 2u8] {
            let out = compile_and_run(src, backend, opt_level);
            assert!(
                out.status.success(),
                "shift program failed on {:?} -O{}: stderr={}",
                backend,
                opt_level,
                String::from_utf8_lossy(&out.stderr)
            );
            let actual = String::from_utf8_lossy(&out.stdout).trim().to_string();
            assert_eq!(
                actual, expected,
                "shift mismatch on {:?} -O{}",
                backend, opt_level
            );
        }
    }
}

#[test]
fn non_unit_unreachable_terminator_traps_across_all_backends() {
    let mir = MirProgram {
        structs: vec![],
        layouts: HashMap::new(),
        extern_fns: vec![],
        statics: vec![],
        functions: vec![MirFunction {
            name: "main".into(),
            params: vec![],
            return_type: Type::I64,
            multiversion: None,
            fast_math: false,
            locals: vec![],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: vec![],
                terminator: Terminator::Unreachable,
                is_loop_header: false,
                loop_latch_target: None,
            }],
        }],
    };

    for backend in ALL_BACKENDS {
        for opt_level in [0u8, 2u8] {
            let bin = temp_bin_path(&format!("unreach_{:?}_o{}", backend, opt_level));
            let res = compile_to_executable(
                &mir,
                &bin,
                CodegenOptions {
                    backend,
                    opt_level,
                    ..Default::default()
                },
            );
            assert!(
                res.is_ok(),
                "compile_to_executable failed on {:?} -O{}: {:?}",
                backend,
                opt_level,
                res.err()
            );
            let out = execute_compiled_binary(&bin);
            let _ = std::fs::remove_file(&bin);
            assert_trapped(&out, "non-Unit Terminator::Unreachable", backend, opt_level);
        }
    }
}

#[test]
fn unit_unreachable_terminator_returns_cleanly_across_all_backends() {
    let mir = MirProgram {
        structs: vec![],
        layouts: HashMap::new(),
        extern_fns: vec![],
        statics: vec![],
        functions: vec![MirFunction {
            name: "main".into(),
            params: vec![],
            return_type: Type::Unit,
            multiversion: None,
            fast_math: false,
            locals: vec![],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: vec![],
                terminator: Terminator::Unreachable,
                is_loop_header: false,
                loop_latch_target: None,
            }],
        }],
    };

    for backend in ALL_BACKENDS {
        let bin = temp_bin_path(&format!("unit_unreach_{:?}", backend));
        compile_to_executable(
            &mir,
            &bin,
            CodegenOptions {
                backend,
                opt_level: 0,
                ..Default::default()
            },
        )
        .expect("compile unit unreachable");
        let out = execute_compiled_binary(&bin);
        let _ = std::fs::remove_file(&bin);
        assert!(
            out.status.success(),
            "Unit Terminator::Unreachable should return cleanly on {:?}",
            backend
        );
    }
}

#[test]
fn assert_eq_prints_runtime_operands_and_exits_101_across_all_backends() {
    let cases = [
        (
            "positive_values",
            r#"
            fn main() {
                assert_eq(42, 99);
            }
            "#,
            "assertion failed: 42 != 99\n",
        ),
        (
            "negative_and_zero",
            r#"
            fn main() {
                assert_eq(-123456789, 0);
            }
            "#,
            "assertion failed: -123456789 != 0\n",
        ),
        (
            "i64_min_value",
            r#"
            fn main() {
                let min_v: i64 = -9223372036854775807 - 1;
                assert_eq(min_v, 7);
            }
            "#,
            "assertion failed: -9223372036854775808 != 7\n",
        ),
    ];

    for (label, src, expected_stderr) in cases {
        for backend in ALL_BACKENDS {
            for opt_level in [0u8, 2u8] {
                let out = compile_and_run(src, backend, opt_level);
                assert_eq!(
                    out.status.code(),
                    Some(101),
                    "{}: expected exit code 101 on {:?} -O{}, got {:?}",
                    label,
                    backend,
                    opt_level,
                    out.status
                );
                assert_eq!(
                    String::from_utf8_lossy(&out.stderr),
                    expected_stderr,
                    "{}: stderr mismatch on {:?} -O{}",
                    label,
                    backend,
                    opt_level
                );
            }
        }
    }
}
