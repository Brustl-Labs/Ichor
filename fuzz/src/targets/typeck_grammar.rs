//! Structure-aware `.ichor` grammar fuzz target for `ichor-typeck`.

use crate::mutator::grammar::{generate_source, GeneratorMode};
use crate::FuzzTarget;

pub struct TypeckGrammarTarget;

fn run_typeck_on_source(source: &str) {
    let tokens = match ichor_lexer::lex(source) {
        Ok(t) => t,
        Err(diags) => {
            let _ = ichor_driver::render_diagnostics("typeck_fuzz.ichor", source, &diags);
            return;
        }
    };
    let ast = match ichor_parser::parse(&tokens) {
        Ok(a) => a,
        Err(diags) => {
            let _ = ichor_driver::render_diagnostics("typeck_fuzz.ichor", source, &diags);
            return;
        }
    };
    if let Err(diags) = ichor_typeck::check_program(&ast) {
        let _ = ichor_driver::render_diagnostics("typeck_fuzz.ichor", source, &diags);
    }
}

impl FuzzTarget for TypeckGrammarTarget {
    const NAME: &'static str = "fuzz_typeck_grammar";
    const STRUCTURE_AWARE: bool = true;

    fn run(data: &[u8]) {
        // 1. If the input is already `.ichor` source (e.g. seed corpus or custom mutator output),
        //    run it directly through lex -> parse -> typeck.
        if let Ok(src) = std::str::from_utf8(data) {
            if src.contains("fn ") || src.contains("struct ") {
                run_typeck_on_source(src);
            }
        }

        // 2. Always also synthesize a syntactically valid `.ichor` program from raw bytes
        //    so even pure byte mutations exercise deep type-checker paths.
        let generated = generate_source(data, GeneratorMode::TypeCheck);
        run_typeck_on_source(&generated);
    }
}
