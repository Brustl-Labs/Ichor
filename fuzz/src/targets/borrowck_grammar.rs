//! Structure-aware `.ichor` grammar fuzz target for `ichor-borrowck`.

use crate::mutator::grammar::{generate_source, GeneratorMode};
use crate::FuzzTarget;

pub struct BorrowckGrammarTarget;

fn run_borrowck_on_source(source: &str) {
    let Ok(tokens) = ichor_lexer::lex(source) else {
        return;
    };
    let Ok(ast) = ichor_parser::parse(&tokens) else {
        return;
    };
    let Ok(typed) = ichor_typeck::check_program(&ast) else {
        return;
    };
    if let Err(diags) = ichor_borrowck::check_borrows(&ast, &typed) {
        let _ = ichor_driver::render_diagnostics("borrowck_fuzz.ichor", source, &diags);
    }
}

impl FuzzTarget for BorrowckGrammarTarget {
    const NAME: &'static str = "fuzz_borrowck_grammar";
    const STRUCTURE_AWARE: bool = true;

    fn run(data: &[u8]) {
        if let Ok(src) = std::str::from_utf8(data) {
            if src.contains("fn ") || src.contains("struct ") {
                run_borrowck_on_source(src);
            }
        }

        let generated = generate_source(data, GeneratorMode::BorrowStress);
        run_borrowck_on_source(&generated);
    }
}
