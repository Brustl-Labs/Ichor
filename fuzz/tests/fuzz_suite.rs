use std::fs;
use std::path::PathBuf;

use ichor_fuzz::mutator::grammar::{generate_ast, generate_source, generate_tokens, GeneratorMode};
use ichor_fuzz::mutator::mutate_ichor_bytes;
use ichor_fuzz::{run_target_by_name, ALL_TARGETS};

#[test]
fn all_targets_handle_empty_and_adversarial_bytes() {
    let inputs: &[&[u8]] = &[
        b"",
        b"\x00\xFF\xFE\xED\xA0\x80",
        b"fn main() { let x = 1; }",
        b"{{{[[[((()))]]]}}}",
        b"999999999999999999999999999999999999999999",
    ];
    for target in ALL_TARGETS {
        for input in inputs {
            run_target_by_name(target.name, input).unwrap();
        }
    }
}

#[test]
fn grammar_mutator_produces_valid_tokens_and_asts() {
    for mode in [
        GeneratorMode::TypeCheck,
        GeneratorMode::BorrowStress,
        GeneratorMode::CodegenValid,
    ] {
        for seed in 0u8..16 {
            let raw = [seed, seed.wrapping_mul(3), seed.wrapping_add(7), 0x5A, 0xA5, seed ^ 0xFF];
            let src = generate_source(&raw, mode);
            assert!(src.contains("fn main("), "generated source missing main: {}", src);
            let tokens = generate_tokens(&raw, mode);
            assert!(!tokens.is_empty(), "generated source failed to lex: {}", src);
            let ast = generate_ast(&raw, mode);
            assert!(ast.is_some(), "generated source failed to parse: {}", src);
        }
    }
}

#[test]
fn custom_mutator_respects_max_size_and_mutates_ichor_source() {
    let seed_src = b"fn main() {\n    let mut x: i64 = 10;\n    let r = &mut x;\n    *r = *r + 1;\n}\n";
    for seed in 1u64..20 {
        let mutated = mutate_ichor_bytes(seed_src, 512, seed);
        assert!(mutated.len() <= 512);
        assert!(!mutated.is_empty());
    }
}

#[test]
fn replay_all_checked_in_corpora_and_regressions() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for target in ALL_TARGETS {
        let corpus_dir = manifest_dir.join("corpus").join(target.name);
        let reg_dir = manifest_dir.join("regressions").join(target.name);
        assert!(
            corpus_dir.is_dir(),
            "missing seed corpus directory: {}",
            corpus_dir.display()
        );
        assert!(
            reg_dir.is_dir(),
            "missing regression directory: {}",
            reg_dir.display()
        );

        let mut seed_count = 0usize;
        for dir in [&corpus_dir, &reg_dir] {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_file() {
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if name == ".gitkeep" || name == "README.md" {
                        continue;
                    }
                    let bytes = fs::read(&path).unwrap();
                    (target.run)(&bytes);
                    seed_count += 1;
                }
            }
        }
        assert!(
            seed_count > 0,
            "target `{}` must have at least one seed in {}",
            target.name,
            corpus_dir.display()
        );
    }
}
