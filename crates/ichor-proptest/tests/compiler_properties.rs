//! Compiler property-based test suites:
//! 1. Lexer token stream round-trip & determinism
//! 2. Lexer crash-freedom on invalid inputs
//! 3. Parser AST pretty-print round-trip
//! 4. AST parse determinism (identical AST, spans, and expression IDs)
//! 5. Parser crash-freedom on invalid syntax
//! 6. Type-checker & borrow-checker soundness on generated well-typed programs
//! 7. Ownership/borrow-checker negative invariants (E0301, E0302-E0304, E0305-E0306, E0309)

use ichor_lexer::{lex, TokenKind};
use ichor_parser::parse;
use ichor_proptest::generators::ast::{AstGenConfig, InvalidSyntaxStrategy, ProgramAstStrategy};
use ichor_proptest::generators::tokens::{
    format_token_stream, token_stream_strategy, InvalidLexInputStrategy,
};
use ichor_proptest::generators::typed::{BorrowViolationStrategy, WellTypedProgramStrategy};
use ichor_proptest::{ast_structurally_eq, check_property, pretty_print_program};

#[test]
fn prop_lexer_token_stream_roundtrip() {
    let strategy = token_stream_strategy(64);
    check_property("prop_lexer_token_stream_roundtrip", &strategy, |expected| {
        let src = format_token_stream(expected);
        let lexed = lex(&src).map_err(|diags| {
            format!(
                "lex failed on formatted token stream `{}`: {:?}",
                src, diags
            )
        })?;

        if lexed.last().map(|t| &t.kind) != Some(&TokenKind::Eof) {
            return Err("lexed token stream did not end with TokenKind::Eof".into());
        }

        let actual: Vec<TokenKind> = lexed[..lexed.len() - 1]
            .iter()
            .map(|t| t.kind.clone())
            .collect();

        if actual.len() != expected.len() {
            return Err(format!(
                "token count mismatch: expected {}, got {} for source `{}`",
                expected.len(),
                actual.len(),
                src
            ));
        }

        for (i, (e, a)) in expected.iter().zip(&actual).enumerate() {
            let eq = match (e, a) {
                (TokenKind::FloatLit(x), TokenKind::FloatLit(y)) => x.to_bits() == y.to_bits(),
                _ => e == a,
            };
            if !eq {
                return Err(format!(
                    "token mismatch at index {}: expected {:?}, got {:?} in `{}`",
                    i, e, a, src
                ));
            }
        }
        Ok(())
    });
}

#[test]
fn prop_lexer_rejects_invalid_inputs_without_panicking() {
    let strategy = InvalidLexInputStrategy;
    check_property(
        "prop_lexer_rejects_invalid_inputs_without_panicking",
        &strategy,
        |bad_src| match lex(bad_src) {
            Ok(tokens) => Err(format!(
                "expected lex error on invalid input `{}` but got {} tokens",
                bad_src,
                tokens.len()
            )),
            Err(diags) => {
                if diags.is_empty() {
                    Err(format!("lex returned Err with empty diagnostics for `{}`", bad_src))
                } else {
                    Ok(())
                }
            }
        },
    );
}

#[test]
fn prop_parser_ast_pretty_print_roundtrip() {
    let strategy = ProgramAstStrategy {
        config: AstGenConfig::default(),
    };
    check_property("prop_parser_ast_pretty_print_roundtrip", &strategy, |ast| {
        let src1 = pretty_print_program(ast);
        let tokens1 = lex(&src1)
            .map_err(|d| format!("lex failed on pretty-printed AST:\n{}\nerrors: {:?}", src1, d))?;
        let parsed1 = parse(&tokens1).map_err(|d| {
            format!(
                "parse failed on pretty-printed AST:\n{}\nerrors: {:?}",
                src1, d
            )
        })?;

        if !ast_structurally_eq(ast, &parsed1) {
            return Err(format!(
                "AST structure changed after pretty-print + parse:\nSource:\n{}\nExpected: {:?}\nActual:   {:?}",
                src1, ast, parsed1
            ));
        }

        // Second round-trip (idempotence): pretty(parse(pretty(ast))) == pretty(ast)
        let src2 = pretty_print_program(&parsed1);
        if src1 != src2 {
            return Err(format!(
                "pretty-printer not idempotent:\n--- Pass 1 ---\n{}\n--- Pass 2 ---\n{}",
                src1, src2
            ));
        }
        Ok(())
    });
}

#[test]
fn prop_parser_ast_determinism() {
    let strategy = ProgramAstStrategy {
        config: AstGenConfig::default(),
    };
    check_property("prop_parser_ast_determinism", &strategy, |ast| {
        let src = pretty_print_program(ast);

        let tokens_a = lex(&src).map_err(|d| format!("lex pass A failed: {:?}", d))?;
        let tokens_b = lex(&src).map_err(|d| format!("lex pass B failed: {:?}", d))?;
        if tokens_a != tokens_b {
            return Err("lexer output was non-deterministic for identical source".into());
        }

        let ast_a = parse(&tokens_a).map_err(|d| format!("parse pass A failed: {:?}", d))?;
        let ast_b = parse(&tokens_b).map_err(|d| format!("parse pass B failed: {:?}", d))?;
        if ast_a != ast_b {
            return Err(
                "parser AST (including spans and expr IDs) was non-deterministic".into(),
            );
        }
        Ok(())
    });
}

#[test]
fn prop_parser_rejects_invalid_syntax_without_panicking() {
    let strategy = InvalidSyntaxStrategy;
    check_property(
        "prop_parser_rejects_invalid_syntax_without_panicking",
        &strategy,
        |bad_src| {
            let Ok(tokens) = lex(bad_src) else {
                // Lexical rejection is also acceptable as long as no panic occurred.
                return Ok(());
            };
            match parse(&tokens) {
                Ok(_) => Err(format!(
                    "expected parse error on invalid syntax `{}` but parse succeeded",
                    bad_src
                )),
                Err(diags) => {
                    if diags.is_empty() {
                        Err("parse returned Err with empty diagnostics".into())
                    } else {
                        Ok(())
                    }
                }
            }
        },
    );
}

#[test]
fn prop_well_typed_programs_pass_typeck_and_borrowck() {
    let strategy = WellTypedProgramStrategy;
    check_property(
        "prop_well_typed_programs_pass_typeck_and_borrowck",
        &strategy,
        |prog| {
            let tokens = lex(&prog.source)
                .map_err(|d| format!("lex failed:\n{}\n{:?}", prog.source, d))?;
            let ast = parse(&tokens)
                .map_err(|d| format!("parse failed:\n{}\n{:?}", prog.source, d))?;
            let typed = ichor_typeck::check_program(&ast)
                .map_err(|d| format!("typeck failed:\n{}\n{:?}", prog.source, d))?;
            ichor_borrowck::check_borrows(&ast, &typed)
                .map_err(|d| format!("borrowck failed:\n{}\n{:?}", prog.source, d))?;
            Ok(())
        },
    );
}

#[test]
fn prop_ownership_checker_rejects_safety_violations() {
    let strategy = BorrowViolationStrategy;
    check_property(
        "prop_ownership_checker_rejects_safety_violations",
        &strategy,
        |case| {
            let tokens = lex(&case.source)
                .map_err(|d| format!("lex failed on violation case:\n{}\n{:?}", case.source, d))?;
            let ast = parse(&tokens)
                .map_err(|d| format!("parse failed on violation case:\n{}\n{:?}", case.source, d))?;
            let typed = ichor_typeck::check_program(&ast)
                .map_err(|d| format!("typeck failed on violation case:\n{}\n{:?}", case.source, d))?;

            match ichor_borrowck::check_borrows(&ast, &typed) {
                Ok(()) => Err(format!(
                    "borrowck SOUNDNESS FAILURE: accepted {:?} violation:\n{}",
                    case.kind, case.source
                )),
                Err(diags) => {
                    let expected = case.kind.expected_codes();
                    if diags.iter().any(|d| expected.contains(&d.code)) {
                        Ok(())
                    } else {
                        Err(format!(
                            "borrowck rejected {:?} with unexpected codes {:?} (expected one of {:?})",
                            case.kind,
                            diags.iter().map(|d| d.code).collect::<Vec<_>>(),
                            expected
                        ))
                    }
                }
            }
        },
    );
}
