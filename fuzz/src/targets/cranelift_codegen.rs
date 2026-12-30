//! Structure-aware `.ichor` grammar fuzz target for the Cranelift codegen backend
//! (`emit_clif_ir_with_options` and in-memory `compile_to_object`, 100% in-process).

use crate::mutator::grammar::{generate_source, GeneratorMode};
use crate::FuzzTarget;

pub struct CraneliftCodegenTarget;

fn run_cranelift_on_source(source: &str, opt_level: u8, overflow_checks: bool) {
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

    if !ichor_codegen::cranelift_supports_mir(&mir) {
        return;
    }

    // 1. In-process Cranelift CLIF IR emission.
    if let Ok(clif) = ichor_codegen::emit_clif_ir_with_options(&mir, opt_level, overflow_checks) {
        assert!(!clif.is_empty(), "emitted CLIF IR must not be empty");
    }

    // 2. In-process Cranelift object code emission (zero disk writes, zero linker calls).
    if let Ok(obj_bytes) =
        ichor_codegen::cranelift_backend::compile_to_object(&mir, opt_level, overflow_checks)
    {
        assert!(!obj_bytes.is_empty(), "emitted Cranelift object must not be empty");
    }
}

impl FuzzTarget for CraneliftCodegenTarget {
    const NAME: &'static str = "fuzz_cranelift_codegen";
    const STRUCTURE_AWARE: bool = true;

    fn run(data: &[u8]) {
        let opt_level = data.first().copied().unwrap_or(0) % 3;
        let overflow_checks = data.get(1).copied().unwrap_or(1) & 1 == 1;

        if let Ok(src) = std::str::from_utf8(data) {
            if src.contains("fn ") || src.contains("struct ") {
                run_cranelift_on_source(src, opt_level, overflow_checks);
            }
        }

        let generated = generate_source(data, GeneratorMode::CodegenValid);
        run_cranelift_on_source(&generated, opt_level, overflow_checks);
    }
}
