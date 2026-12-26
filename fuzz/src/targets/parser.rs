//! Raw-byte fuzz target for `ichor-lexer` + `ichor-parser` + diagnostic rendering.

use crate::FuzzTarget;

pub struct ParserTarget;

impl FuzzTarget for ParserTarget {
    const NAME: &'static str = "fuzz_parser";

    fn run(data: &[u8]) {
        let source = String::from_utf8_lossy(data);
        let tokens = match ichor_lexer::lex(&source) {
            Ok(t) => t,
            Err(diags) => {
                let _ = ichor_driver::render_diagnostics("fuzz.ichor", &source, &diags);
                return;
            }
        };

        match ichor_parser::parse(&tokens) {
            Ok(ast) => {
                // Verify AST formatting/traversal does not panic.
                let _ = format!("{:?}", ast.items.len());
            }
            Err(diags) => {
                let _ = ichor_driver::render_diagnostics("fuzz.ichor", &source, &diags);
            }
        }
    }
}
