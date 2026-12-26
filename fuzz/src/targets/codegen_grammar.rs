//! Structure-aware `.ichor` grammar fuzz target for MIR lowering, MIR optimization,
//! C11 code generation, and direct x86_64 ELF64 machine code emission (100% in-process).

use crate::mutator::grammar::{generate_source, GeneratorMode};
use crate::FuzzTarget;

pub struct CodegenGrammarTarget;

fn run_codegen_on_source(source: &str) {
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

    // 1. In-process C11 code generation (zero disk writes, zero external cc invocations).
    let c_source = ichor_codegen::emit_c_source(&mir);
    assert!(
        c_source.contains("#include <stdint.h>"),
        "generated C11 source missing standard header"
    );

    // 2. In-process direct x86_64 ELF64 machine code generation when supported.
    if ichor_codegen::x86_64_backend::supports_program(&mir) {
        if let Ok(elf_bytes) = ichor_codegen::x86_64_backend::emit_elf64_bytes(&mir) {
            assert!(
                elf_bytes.starts_with(&[0x7F, b'E', b'L', b'F']),
                "emitted ELF64 binary missing magic header"
            );
        }
    }
}

impl FuzzTarget for CodegenGrammarTarget {
    const NAME: &'static str = "fuzz_codegen_grammar";
    const STRUCTURE_AWARE: bool = true;

    fn run(data: &[u8]) {
        if let Ok(src) = std::str::from_utf8(data) {
            if src.contains("fn ") || src.contains("struct ") {
                run_codegen_on_source(src);
            }
        }

        let generated = generate_source(data, GeneratorMode::CodegenValid);
        run_codegen_on_source(&generated);
    }
}
