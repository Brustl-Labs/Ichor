//! Structure-aware `.ichor` grammar fuzz target for the textual LLVM IR codegen backend
//! (`emit_llvm_ir_with_options` across default and SIMD target configs, 100% in-process).

use ichor_codegen::TargetConfig;

use crate::mutator::grammar::{generate_source, GeneratorMode};
use crate::FuzzTarget;

pub struct LlvmCodegenTarget;

fn run_llvm_on_source(source: &str, fast_math: bool, overflow_checks: bool, with_avx2: bool) {
    let Ok(tokens) = ichor_lexer::lex(source) else {
        return;
    };
    let Ok(ast) = ichor_parser::parse(&tokens) else {
        return;
    };
    let Ok(typed) = ichor_typeck::check_program(&ast) else {
        return;
    };
    if ichor_borrowck::check_borrows(&ast, &typed).is_err() {
        return;
    }

    let mut mir = ichor_mir::lower_program(&ast, &typed);
    ichor_mir::optimize_mir(&mut mir);

    let target = TargetConfig {
        target_cpu: if with_avx2 {
            Some("x86-64-v3".to_string())
        } else {
            None
        },
        target_features: if with_avx2 {
            vec!["+avx2".to_string(), "+fma".to_string()]
        } else {
            Vec::new()
        },
        fast_math,
    };

    let llvm_ir = ichor_codegen::emit_llvm_ir_with_options(&mir, &target, overflow_checks);
    assert!(
        llvm_ir.contains("target datalayout") || llvm_ir.contains("define "),
        "emitted LLVM IR missing module/function declarations"
    );
}

impl FuzzTarget for LlvmCodegenTarget {
    const NAME: &'static str = "fuzz_llvm_codegen";
    const STRUCTURE_AWARE: bool = true;

    fn run(data: &[u8]) {
        let flags = data.first().copied().unwrap_or(0);
        let fast_math = (flags & 1) != 0;
        let overflow_checks = (flags & 2) != 0;
        let with_avx2 = (flags & 4) != 0;

        if let Ok(src) = std::str::from_utf8(data) {
            if src.contains("fn ") || src.contains("struct ") {
                run_llvm_on_source(src, fast_math, overflow_checks, with_avx2);
            }
        }

        let generated = generate_source(data, GeneratorMode::CodegenValid);
        run_llvm_on_source(&generated, fast_math, overflow_checks, with_avx2);
    }
}
