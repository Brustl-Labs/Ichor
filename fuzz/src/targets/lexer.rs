//! Raw-byte fuzz target for `ichor-lexer` and diagnostic rendering.

use crate::FuzzTarget;

pub struct LexerTarget;

impl FuzzTarget for LexerTarget {
    const NAME: &'static str = "fuzz_lexer";

    fn run(data: &[u8]) {
        let source = String::from_utf8_lossy(data);
        match ichor_lexer::lex(&source) {
            Ok(tokens) => {
                // Every successful lex must terminate with `Eof`.
                assert!(
                    matches!(tokens.last().map(|t| &t.kind), Some(ichor_lexer::TokenKind::Eof)),
                    "lexed token stream missing Eof sentinel"
                );
            }
            Err(diags) => {
                let _rendered = ichor_driver::render_diagnostics("fuzz.ichor", &source, &diags);
            }
        }
    }
}
