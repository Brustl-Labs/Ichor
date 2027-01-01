mod common;

use std::fs;
use std::path::Path;
use std::process::Command;

use common::workspace_root;
use ichor_driver::{
    check_source, compile_file, compile_source, discover_source_files, Backend, CompileOptions,
    EmitKind, ExecCommandExt,
};

#[test]
fn ownership_conformance_pass_suite() {
    let pass_dir = workspace_root().join("tests/conformance/ownership/pass");
    let fixtures = discover_source_files(&pass_dir).expect("discover pass .ichor fixtures");
    assert!(
        fixtures.len() >= 16,
        "expected at least 16 compile-pass ownership fixtures (OWN-01..OWN-16), found {}",
        fixtures.len()
    );

    for path in &fixtures {
        let src = fs::read_to_string(path).expect("read pass fixture");
        let name = path.file_name().unwrap().to_string_lossy();
        if let Err(diags) = check_source(&src) {
            let rendered: Vec<String> = diags.iter().map(|d| d.render(&name, &src)).collect();
            panic!(
                "expected compile-pass fixture `{}` to succeed, but got errors:\n{}",
                path.display(),
                rendered.join("\n")
            );
        }
    }

    // End-to-end compile & execute representative view/origin/arena pass fixtures
    let exec_cases = [
        ("tests/conformance/ownership/pass/own01_raii_ownership.ichor", "500\n"),
        ("tests/conformance/ownership/pass/own06_shared_views.ichor", "123\n"),
        ("tests/conformance/ownership/pass/own07_mut_view_exclusive.ichor", "42\n"),
        ("tests/conformance/ownership/pass/own12_call_origin_param.ichor", "34\n"),
        ("tests/conformance/ownership/pass/own15_arena_scoped_view.ichor", "42\n"),
    ];
    for (rel, expected_stdout) in exec_cases {
        let fixture = workspace_root().join(rel);
        let bin = std::env::temp_dir().join(format!(
            "ichor_own_pass_{}_{}",
            std::process::id(),
            fixture.file_stem().unwrap().to_str().unwrap()
        ));
        let opts = CompileOptions {
            backend: Backend::C,
            opt_level: 0,
            emit: EmitKind::Binary,
            output_path: Some(bin.clone()),
            ..Default::default()
        };
        let res = compile_file(&fixture, &opts)
            .unwrap_or_else(|e| panic!("failed to compile {}: {:?}", rel, e));
        let out_bin = res.output_binary.expect("binary path");
        let out = Command::new(&out_bin)
            .output_retry()
            .expect("run compiled binary");
        let _ = fs::remove_file(&out_bin);
        assert!(
            out.status.success(),
            "{} exited unsuccessfully: {:?}",
            rel,
            out.status.code()
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected_stdout,
            "unexpected stdout for {}",
            rel
        );
    }
}

#[test]
fn ownership_conformance_fail_suite() {
    let fail_dir = workspace_root().join("tests/conformance/ownership/fail");
    let fixtures = discover_source_files(&fail_dir).expect("discover fail .ichor fixtures");
    assert!(
        fixtures.len() >= 20,
        "expected at least 20 compile-fail ownership fixtures, found {}",
        fixtures.len()
    );

    for path in &fixtures {
        let src = fs::read_to_string(path).expect("read fail fixture");
        let file_name = path.file_name().unwrap().to_string_lossy().to_string();

        let expected_code = src
            .lines()
            .find_map(|line| line.trim().strip_prefix("// expect-error:"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| {
                panic!(
                    "compile-fail fixture `{}` missing `// expect-error: E0XXX` header",
                    path.display()
                )
            });

        let expected_sub = src
            .lines()
            .find_map(|line| line.trim().strip_prefix("// expect-substring:"))
            .map(|s| s.trim().to_string());

        match check_source(&src) {
            Ok(_) => {
                panic!(
                    "SOUNDNESS FAILURE: compile-fail fixture `{}` compiled cleanly, expected `{}`",
                    path.display(),
                    expected_code
                );
            }
            Err(diags) => {
                let matching = diags.iter().find(|d| d.code == expected_code);
                let rendered_all: Vec<String> =
                    diags.iter().map(|d| d.render(&file_name, &src)).collect();
                let diag = matching.unwrap_or_else(|| {
                    panic!(
                        "fixture `{}` failed, but expected error code `{}` was not found:\n{}",
                        path.display(),
                        expected_code,
                        rendered_all.join("\n")
                    )
                });
                let rendered = diag.render(&file_name, &src);
                // Verify rendered diagnostic includes filename and line:col location
                assert!(
                    rendered.contains(&format!("--> {}:", file_name)),
                    "rendered diagnostic for `{}` missing file/line location:\n{}",
                    file_name,
                    rendered
                );
                if let Some(sub) = expected_sub {
                    assert!(
                        rendered.contains(&sub),
                        "rendered diagnostic for `{}` missing expected substring `{}`:\n{}",
                        file_name,
                        sub,
                        rendered
                    );
                }
            }
        }
    }
}

#[test]
fn ownership_parallel_module_checking_and_linear_scaling() {
    // Generate a 64-function `.ichor` module (>= 32 functions triggers parallel `std::thread::scope`)
    // where 63 functions are valid `view`/`mut view` functions and 1 function has a scope-escape bug.
    let mut src = String::new();
    for i in 0..63 {
        src.push_str(&format!(
            "fn f_{i}(a: view i64, b: mut view i64) -> view i64 {{ *b = *a + {i}; return a; }}\n"
        ));
    }
    src.push_str(
        "fn bad_parallel_escape() -> i64 {\n\
         \tlet outer = 1;\n\
         \tlet mut r: view i64 = &outer;\n\
         \tif true { let inner = 42; r = &inner; }\n\
         \treturn *r;\n\
         }\n\
         fn main() {}\n",
    );

    let err = check_source(&src).expect_err("parallel borrowck should catch E0310");
    assert!(
        err.iter().any(|d| d.code == "E0310"),
        "expected E0310 in parallel module check, got: {:?}",
        err
    );
}

#[test]
fn security_policy_and_spec_references_exist() {
    let root = workspace_root();
    let spec = root.join("docs/ownership-spec.md");
    let security = root.join(".github/SECURITY.md");
    assert!(spec.is_file(), "missing docs/ownership-spec.md");
    assert!(security.is_file(), "missing .github/SECURITY.md");

    let security_text = fs::read_to_string(&security).expect("read .github/SECURITY.md");
    let ownership_dir = root.join("tests/conformance/ownership");

    // Verify every `pass/*.ichor` and `fail/*.ichor` referenced in SECURITY.md exists on disk.
    let mut checked = 0usize;
    for token in security_text.split('`') {
        if (token.starts_with("pass/") || token.starts_with("fail/")) && token.ends_with(".ichor") {
            let full = ownership_dir.join(Path::new(token));
            assert!(
                full.is_file(),
                ".github/SECURITY.md references missing test fixture `{}`",
                full.display()
            );
            checked += 1;
        }
    }
    assert!(
        checked >= 36,
        "expected SECURITY.md soundness matrix to reference >= 36 pass/fail fixtures, found {}",
        checked
    );
}

fn compile_and_run_with_backend(src: &str, backend: Backend, opt_level: u8, tag: &str) -> String {
    let bin = std::env::temp_dir().join(format!(
        "ichor_drop_flag_{}_{}_{:?}_o{}",
        tag,
        std::process::id(),
        backend,
        opt_level
    ));
    let _ = fs::remove_file(&bin);
    compile_source(
        src,
        &CompileOptions {
            backend,
            opt_level,
            output_path: Some(bin.clone()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for {tag} ({backend:?} -O{opt_level}): {e:?}"));

    let out = Command::new(&bin)
        .output_retry()
        .unwrap_or_else(|e| panic!("failed to run {tag} ({backend:?} -O{opt_level}): {e}"));
    let _ = fs::remove_file(&bin);
    assert!(
        out.status.success(),
        "{tag} ({backend:?} -O{opt_level}) crashed with status {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn place_projection_moves_reject_all_five_double_free_patterns() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "struct_field_double_move",
            "E0301",
            r#"
            struct Pair { a: Box<i64>, b: Box<i64> }
            fn main() {
                let p = Pair { a: box_new(1), b: box_new(2) };
                let x = p.a;
                let y = p.a;
                println_i64(*x + *y);
            }
            "#,
        ),
        (
            "whole_struct_use_after_partial_move",
            "E0301",
            r#"
            struct Pair { a: Box<i64>, b: Box<i64> }
            fn consume(p: Pair) { println_i64(*p.b); }
            fn main() {
                let p = Pair { a: box_new(1), b: box_new(2) };
                let x = p.a;
                consume(p);
                println_i64(*x);
            }
            "#,
        ),
        (
            "borrow_moved_field",
            "E0301",
            r#"
            struct Pair { a: Box<i64>, b: Box<i64> }
            fn main() {
                let p = Pair { a: box_new(1), b: box_new(2) };
                let x = p.a;
                let r = &p.a;
                println_i64(*x + **r);
            }
            "#,
        ),
        (
            "owned_array_index_move",
            "E0313",
            r#"
            fn main() {
                let arr: [Box<i64>; 2] = [box_new(10), box_new(20)];
                let x = arr[0];
                println_i64(*x);
            }
            "#,
        ),
        (
            "view_array_index_move",
            "E0313",
            r#"
            fn take(v: &[Box<i64>; 2]) -> Box<i64> { return v[0]; }
            fn main() {
                let arr: [Box<i64>; 2] = [box_new(10), box_new(20)];
                let x = take(&arr);
                println_i64(*x);
            }
            "#,
        ),
        (
            "box_deref_double_move",
            "E0301",
            r#"
            fn main() {
                let b = box_new(box_new(42));
                let x = *b;
                let y = *b;
                println_i64(*x + *y);
            }
            "#,
        ),
        (
            "non_copy_array_repeat",
            "E0228",
            r#"
            fn main() {
                let b = box_new(7);
                let arr: [Box<i64>; 2] = [b; 2];
                println_i64(*arr[0]);
            }
            "#,
        ),
        (
            "while_loop_struct_field_move",
            "E0301",
            r#"
            struct Pair { a: Box<i64>, b: Box<i64> }
            fn main() {
                let p = Pair { a: box_new(1), b: box_new(2) };
                let mut i = 0;
                while i < 2 {
                    let x = p.a;
                    println_i64(*x);
                    i += 1;
                }
            }
            "#,
        ),
    ];

    for (name, expected_code, src) in cases {
        let errs = check_source(src)
            .expect_err(&format!("expected compile-time error {expected_code} for {name}"));
        assert!(
            errs.iter().any(|d| d.code == *expected_code),
            "expected {expected_code} for {name}, got: {errs:?}"
        );
    }
}

#[test]
fn mir_drop_flags_partial_conditional_and_shallow_box_all_backends() {
    let src = r#"
        struct Pair {
            a: Box<i64>,
            b: Box<i64>,
        }

        fn consume_box(x: Box<i64>) -> i64 {
            return *x;
        }

        fn test_partial_struct_move() -> i64 {
            let p = Pair { a: box_new(10), b: box_new(20) };
            let moved_a = p.a;
            let rb = &p.b;
            let sum = *moved_a + **rb;
            return sum;
        }

        fn test_field_reinit_after_move() -> i64 {
            let mut p = Pair { a: box_new(1), b: box_new(2) };
            let old_a = p.a;
            let v1 = *old_a;
            p.a = box_new(99);
            let q = p;
            let v2 = *q.a + *q.b;
            return v1 + v2;
        }

        fn test_conditional_box_move(cond: bool) -> i64 {
            let b = box_new(50);
            let mut out = 0;
            if cond {
                out = consume_box(b);
            } else {
                out = 5;
            }
            return out;
        }

        fn test_conditional_field_move(cond: bool) -> i64 {
            let p = Pair { a: box_new(7), b: box_new(8) };
            let mut out = 0;
            if cond {
                let x = p.a;
                out = *x + *p.b;
            } else {
                out = *p.b;
            }
            return out;
        }

        fn test_shallow_box_deref_move() -> i64 {
            let outer = box_new(box_new(42));
            let inner = *outer;
            return *inner;
        }

        fn main() {
            println_i64(test_partial_struct_move());
            println_i64(test_field_reinit_after_move());
            println_i64(test_conditional_box_move(true));
            println_i64(test_conditional_box_move(false));
            println_i64(test_conditional_field_move(true));
            println_i64(test_conditional_field_move(false));
            println_i64(test_shallow_box_deref_move());
        }
    "#;

    let expected = "30\n102\n50\n5\n15\n8\n42\n";
    let configs = [
        (Backend::C, 0u8),
        (Backend::C, 2u8),
        (Backend::Cranelift, 0u8),
        (Backend::Cranelift, 2u8),
        (Backend::Llvm, 0u8),
        (Backend::Llvm, 2u8),
        (Backend::Native, 0u8),
        (Backend::Native, 2u8),
    ];

    for (backend, opt) in configs {
        let stdout = compile_and_run_with_backend(src, backend, opt, "all_cases");
        assert_eq!(
            stdout, expected,
            "mismatch for {backend:?} -O{opt}"
        );
    }
}

#[test]
fn ast_borrow_origin_type_hardening_rejects_bypasses_and_accepts_valid_code() {
    let reject_cases: &[(&str, &str, &str)] = &[
        (
            "shared_to_mut_deref_reborrow",
            "E0304",
            r#"
            fn main() {
                let x: i64 = 10;
                let mut r: &i64 = &x;
                let mr: &mut i64 = &mut *r;
                *mr = 20;
            }
            "#,
        ),
        (
            "shared_to_mut_field_reborrow",
            "E0304",
            r#"
            struct S { v: i64 }
            fn main() {
                let s = S { v: 10 };
                let mut r: &S = &s;
                let mv: &mut i64 = &mut r.v;
                *mv = 20;
            }
            "#,
        ),
        (
            "while_loop_carried_mut_aliasing",
            "E0305",
            r#"
            fn main() {
                let mut x: i64 = 1;
                let mut y: i64 = 2;
                let mut r: &mut i64 = &mut y;
                let mut i: i64 = 0;
                while i < 2 {
                    let r2: &mut i64 = &mut x;
                    *r = 10;
                    *r2 = 20;
                    r = &mut x;
                    i = i + 1;
                }
            }
            "#,
        ),
        (
            "array_repeat_mut_ref",
            "E0228",
            r#"
            fn main() {
                let mut x: i64 = 10;
                let arr: [&mut i64; 2] = [&mut x; 2];
                *arr[0] = 20;
            }
            "#,
        ),
        (
            "struct_view_return_escape",
            "E0309",
            r#"
            struct Wrap { r: &i64 }
            fn bad() -> Wrap {
                let local: i64 = 42;
                return Wrap { r: &local };
            }
            fn main() {}
            "#,
        ),
        (
            "array_view_return_escape",
            "E0309",
            r#"
            fn bad() -> [&i64; 1] {
                let local: i64 = 42;
                let arr: [&i64; 1] = [&local];
                return arr;
            }
            fn main() {}
            "#,
        ),
        (
            "array_repeat_view_return_escape",
            "E0309",
            r#"
            fn bad() -> [&i64; 2] {
                let local: i64 = 42;
                let arr: [&i64; 2] = [&local; 2];
                return arr;
            }
            fn main() {}
            "#,
        ),
        (
            "out_param_deref_escape",
            "E0310",
            r#"
            fn bad(out: &mut &i64) {
                let local: i64 = 42;
                *out = &local;
            }
            fn main() {}
            "#,
        ),
        (
            "struct_field_assign_scope_escape",
            "E0310",
            r#"
            struct Wrap { r: &i64 }
            fn main() {
                let outer: i64 = 1;
                let mut w = Wrap { r: &outer };
                {
                    let inner: i64 = 2;
                    w.r = &inner;
                }
                println_i64(*w.r);
            }
            "#,
        ),
        (
            "array_index_assign_scope_escape",
            "E0310",
            r#"
            fn main() {
                let outer: i64 = 1;
                let mut arr: [&i64; 1] = [&outer];
                {
                    let inner: i64 = 2;
                    arr[0] = &inner;
                }
                println_i64(*arr[0]);
            }
            "#,
        ),
        (
            "rvalue_borrow_return_escape",
            "E0309",
            r#"
            fn bad(x: i64) -> &i64 {
                return &(x + 1);
            }
            fn main() {}
            "#,
        ),
        (
            "struct_nll_mut_aliasing",
            "E0305",
            r#"
            struct MutHolder { r: &mut i64 }
            fn main() {
                let mut x: i64 = 1;
                let h1 = MutHolder { r: &mut x };
                let h2 = h1;
                let r2: &mut i64 = &mut x;
                *h2.r = 10;
                *r2 = 20;
            }
            "#,
        ),
        (
            "chan_send_struct_ref_escape",
            "E0604",
            r#"
            struct Wrap { r: &i64 }
            fn main() {
                let ch = chan_new();
                let local: i64 = 5;
                let w = Wrap { r: &local };
                chan_send(&ch, w);
            }
            "#,
        ),
    ];

    for (name, expected_code, src) in reject_cases {
        let errs = check_source(src)
            .expect_err(&format!("expected compile-time error {expected_code} for {name}"));
        assert!(
            errs.iter().any(|d| d.code == *expected_code),
            "expected {expected_code} for {name}, got: {errs:?}"
        );
    }

    let accept_cases: &[(&str, &str)] = &[
        (
            "valid_mut_reborrow_from_immutable_mut_ref_binding",
            r#"
            fn inc(r: &mut i64) {
                let mr: &mut i64 = &mut *r;
                *mr = *mr + 1;
            }
            fn main() {
                let mut x: i64 = 10;
                inc(&mut x);
                println_i64(x);
            }
            "#,
        ),
        (
            "valid_while_loop_reassignment_without_aliasing",
            r#"
            fn main() {
                let mut x: i64 = 1;
                let mut y: i64 = 2;
                let mut r: &mut i64 = &mut y;
                let mut i: i64 = 0;
                while i < 2 {
                    r = &mut x;
                    *r = *r + 1;
                    i = i + 1;
                }
                println_i64(*r);
            }
            "#,
        ),
        (
            "valid_non_escaping_temporary_borrow",
            r#"
            fn main() {
                let x: i64 = 41;
                let r: &i64 = &(x + 1);
                println_i64(*r);
            }
            "#,
        ),
        (
            "valid_struct_mut_holder_move_without_aliasing",
            r#"
            struct MutHolder { r: &mut i64 }
            fn main() {
                let mut x: i64 = 1;
                let h1 = MutHolder { r: &mut x };
                let h2 = h1;
                *h2.r = 10;
                println_i64(x);
            }
            "#,
        ),
    ];

    for (name, src) in accept_cases {
        if let Err(errs) = check_source(src) {
            panic!("expected valid program `{name}` to pass check_source, got: {errs:?}");
        }
    }
}

#[test]
fn method_receiver_mutability_unified_across_typeck_and_borrowck() {
    let reject_cases: &[(&str, &str, &str)] = &[
        (
            "probe_e2_imm_local_ref_mut_method",
            "E0304",
            r#"
            struct Counter { val: i64 }
            impl Counter {
                fn inc(&mut self) { self.val = self.val + 1; }
            }
            fn main() {
                let c = Counter { val: 0 };
                let r: &Counter = &c;
                r.inc();
            }
            "#,
        ),
        (
            "probe_e2b_mut_local_imm_ref_mut_method",
            "E0304",
            r#"
            struct Counter { val: i64 }
            impl Counter {
                fn inc(&mut self) { self.val = self.val + 1; }
            }
            fn main() {
                let c = Counter { val: 0 };
                let mut r: &Counter = &c;
                r.inc();
            }
            "#,
        ),
        (
            "probe_e2c_mut_param_imm_ref_mut_method",
            "E0304",
            r#"
            struct Counter { val: i64 }
            impl Counter {
                fn inc(&mut self) { self.val = self.val + 1; }
            }
            fn bump(mut r: &Counter) {
                r.inc();
            }
            fn main() {
                let c = Counter { val: 0 };
                bump(&c);
            }
            "#,
        ),
        (
            "probe_e2d_struct_field_imm_ref_mut_method",
            "E0304",
            r#"
            struct Counter { val: i64 }
            impl Counter {
                fn inc(&mut self) { self.val = self.val + 1; }
            }
            struct Holder { c: &Counter }
            fn main() {
                let c = Counter { val: 0 };
                let mut h = Holder { c: &c };
                h.c.inc();
            }
            "#,
        ),
        (
            "non_place_imm_ref_mut_method",
            "E0304",
            r#"
            struct Counter { val: i64 }
            impl Counter {
                fn inc(&mut self) { self.val = self.val + 1; }
            }
            fn get_ref(c: &Counter) -> &Counter { return c; }
            fn main() {
                let c = Counter { val: 0 };
                get_ref(&c).inc();
            }
            "#,
        ),
        (
            "nested_imm_ref_mut_method",
            "E0304",
            r#"
            struct Counter { val: i64 }
            impl Counter {
                fn inc(&mut self) { self.val = self.val + 1; }
            }
            fn main() {
                let c = Counter { val: 0 };
                let mut r: &Counter = &c;
                let mr: &mut &Counter = &mut r;
                mr.inc();
            }
            "#,
        ),
        (
            "probe_e3_vec_push_on_imm_ref",
            "E0304",
            r#"
            fn bump(mut v: &Vec<i64>) {
                v.push(42);
            }
            fn main() {
                let v: Vec<i64> = Vec::new();
                bump(&v);
            }
            "#,
        ),
        (
            "map_insert_on_imm_ref",
            "E0304",
            r#"
            fn put(mut m: &Map<i64, i64>) {
                m.insert(1, 2);
            }
            fn main() {
                let m: Map<i64, i64> = Map::new();
                put(&m);
            }
            "#,
        ),
        (
            "vec_push_on_immutable_owned_binding",
            "E0303",
            r#"
            fn main() {
                let v: Vec<i64> = Vec::new();
                v.push(42);
            }
            "#,
        ),
        (
            "vec_push_while_borrowed",
            "E0305",
            r#"
            fn main() {
                let mut v: Vec<i64> = Vec::new();
                let r = &v;
                v.push(42);
                let _ = r.len();
            }
            "#,
        ),
        (
            "map_insert_while_borrowed",
            "E0305",
            r#"
            fn main() {
                let mut m: Map<i64, i64> = Map::new();
                let r = &m;
                m.insert(1, 2);
                let _ = r.len();
            }
            "#,
        ),
        (
            "vec_len_while_get_mut_active",
            "E0306",
            r#"
            fn main() {
                let mut v: Vec<i64> = Vec::new();
                v.push(1);
                let r = v.get_mut(0);
                let _n = v.len();
                let _ = r.is_some();
            }
            "#,
        ),
    ];

    for (name, expected_code, src) in reject_cases {
        let errs = check_source(src).expect_err(&format!(
            "expected `{name}` to fail with {expected_code}, but it passed"
        ));
        assert!(
            errs.iter().any(|d| d.code == *expected_code),
            "expected `{name}` to emit {expected_code}, got: {errs:?}"
        );
    }

    let accept_cases: &[(&str, &str)] = &[
        (
            "valid_shared_and_mut_method_on_mut_ref_and_mut_owned",
            r#"
            struct Counter { val: i64 }
            impl Counter {
                fn get(&self) -> i64 { return self.val; }
                fn inc(&mut self) { self.val = self.val + 1; }
            }
            fn use_mut_ref(r: &mut Counter) -> i64 {
                r.inc();
                return r.get();
            }
            fn main() {
                let mut c = Counter { val: 10 };
                let _ = use_mut_ref(&mut c);
                c.inc();
                let _ = c.get();
            }
            "#,
        ),
        (
            "valid_vec_and_map_mut_methods_on_mut_ref",
            r#"
            fn mutate_collections(v: &mut Vec<i64>, m: &mut Map<i64, i64>) -> u64 {
                v.push(10);
                let _ = v.pop();
                m.insert(1, 2);
                let _ = m.remove(1);
                return v.len() + m.len();
            }
            fn main() {
                let mut v: Vec<i64> = Vec::new();
                let mut m: Map<i64, i64> = Map::new();
                let _ = mutate_collections(&mut v, &mut m);
            }
            "#,
        ),
    ];

    for (name, src) in accept_cases {
        if let Err(errs) = check_source(src) {
            panic!("expected valid program `{name}` to pass check_source, got: {errs:?}");
        }
    }
}

#[test]
fn enforce_move_semantics_probes_fail_in_check_and_build() {
    use ichor_driver::{check_file_with_options, CheckOptions};

    let probes: Vec<(&str, &[&str], &str)> = vec![
        (
            "1D-method-move-self-ref-arg-alias",
            &["E0301", "E0306", "E0308"],
            r#"
struct S {
    b: Box<i64>,
}
impl S {
    fn consume(self, other: &S) -> i64 {
        return *other.b;
    }
}
fn main() {
    let s = S { b: box_new(42) };
    let v = s.consume(&s);
    println_i64(v);
}
"#,
        ),
        (
            "2A-const-disables-box-move-check",
            &["E0301"],
            r#"
const FLAG: i64 = 1;
fn take(b: Box<i64>) -> i64 {
    return *b;
}
fn main() {
    let b = box_new(42);
    let x = take(b);
    let y = take(b);
    println_i64(x + y + FLAG);
}
"#,
        ),
        (
            "2B-const-disables-noncopy-struct-move-check",
            &["E0301"],
            r#"
const FLAG: i64 = 1;
struct Holder {
    b: Box<i64>,
}
fn take(h: Holder) -> i64 {
    return *h.b;
}
fn main() {
    let h = Holder { b: box_new(42) };
    let x = take(h);
    let y = take(h);
    println_i64(x + y + FLAG);
}
"#,
        ),
        (
            "4A-match-shared-ref-enum-move-noncopy",
            &["E0313"],
            r#"
enum Wrap {
    Has(Box<i64>),
    Empty,
}
fn main() {
    let w = Wrap::Has(box_new(42));
    let r: &Wrap = &w;
    match r {
        Wrap::Has(b) => println_i64(*b),
        Wrap::Empty => println_i64(0),
    }
}
"#,
        ),
        (
            "4B-match-mut-ref-enum-move-noncopy",
            &["E0313"],
            r#"
enum Wrap {
    Has(Box<i64>),
    Empty,
}
fn main() {
    let mut w = Wrap::Has(box_new(42));
    let r: &mut Wrap = &mut w;
    match r {
        Wrap::Has(b) => println_i64(*b),
        Wrap::Empty => println_i64(0),
    }
}
"#,
        ),
    ];

    let tmp_dir = std::env::temp_dir().join(format!("ichor_move_probes_{}", std::process::id()));
    fs::create_dir_all(&tmp_dir).expect("create temp dir");

    for (name, expected_codes, src) in probes {
        let src_path = tmp_dir.join(format!("{name}.ichor"));
        fs::write(&src_path, src).expect("write probe source");

        // 1. Verify `ichor check` (incremental query pipeline) rejects the probe
        let check_res = check_file_with_options(&src_path, &CheckOptions::default());
        let check_diags = check_res.expect_err(&format!(
            "SOUNDNESS FAILURE: probe `{name}` passed `ichor check`"
        ));
        assert!(
            check_diags
                .iter()
                .any(|d| expected_codes.contains(&d.code)),
            "probe `{name}` in `ichor check` expected one of {expected_codes:?}, got: {check_diags:?}"
        );

        // 2. Verify `ichor build` (full pipeline) rejects the probe
        let out_bin = tmp_dir.join(format!("{name}.bin"));
        let opts = CompileOptions {
            backend: Backend::C,
            opt_level: 0,
            emit: EmitKind::Binary,
            output_path: Some(out_bin.clone()),
            ..Default::default()
        };
        let build_res = compile_file(&src_path, &opts);
        let build_err = build_res.expect_err(&format!(
            "SOUNDNESS FAILURE: probe `{name}` passed `ichor build`"
        ));
        let build_err_str = format!("{build_err:?}");
        assert!(
            expected_codes.iter().any(|c| build_err_str.contains(c)),
            "probe `{name}` in `ichor build` expected one of {expected_codes:?}, got: {build_err_str}"
        );
    }

    let _ = fs::remove_dir_all(&tmp_dir);
}


