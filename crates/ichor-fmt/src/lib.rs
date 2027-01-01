pub mod config;
pub mod cst;
pub mod diff;
pub mod formatter;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ichor_span::{render_json_with_ok, Diagnostic, DiagnosticFix, FixApplicability, Span};

pub use config::{
    find_config_file, FormatConfig, CONFIG_FILENAME, DEFAULT_INDENT_WIDTH, DEFAULT_MAX_WIDTH,
};
pub use cst::{parse_cst, parse_cst_lossy, scan_trivia, CstElement, CstNode, CstNodeKind, CstToken, Trivia, TriviaKind};
pub use diff::unified_diff;
pub use formatter::{format_cst, format_cst_with_config, format_source, format_source_with_config};

/// Result of checking or formatting a single `.ichor` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFormatOutcome {
    pub path: String,
    pub changed: bool,
    pub original: String,
    pub formatted: String,
    pub diff: String,
}

/// Checks whether `source` is already canonically formatted using default config and returns the outcome.
pub fn check_source(path: &str, source: &str) -> Result<FileFormatOutcome, Vec<Diagnostic>> {
    check_source_with_config(path, source, &FormatConfig::default())
}

/// Checks whether `source` is already canonically formatted using `config` and returns the outcome.
pub fn check_source_with_config(
    path: &str,
    source: &str,
    config: &FormatConfig,
) -> Result<FileFormatOutcome, Vec<Diagnostic>> {
    let formatted = format_source_with_config(source, config)?;
    let changed = formatted != source;
    let diff = if changed {
        unified_diff(path, source, &formatted)
    } else {
        String::new()
    };
    Ok(FileFormatOutcome {
        path: path.to_string(),
        changed,
        original: source.to_string(),
        formatted,
        diff,
    })
}

/// Builds a shared-registry `Diagnostic` (`W0790`) for an unformatted file.
pub fn unformatted_diagnostic(outcome: &FileFormatOutcome) -> Diagnostic {
    let full_span = Span::new(0, outcome.original.len());
    Diagnostic::warning(
        "W0790",
        format!("file `{}` is not formatted according to canonical `ichor fmt` style", outcome.path),
        full_span,
    )
    .with_file(outcome.path.clone())
    .with_fix(
        DiagnosticFix::new(
            "format file with `ichor fmt`",
            full_span,
            outcome.formatted.clone(),
            FixApplicability::MachineApplicable,
        )
        .with_file(outcome.path.clone()),
    )
}

/// Renders `ichor fmt --check --format json` output in the shared v1 diagnostics JSON schema.
pub fn render_check_json(outcomes: &[FileFormatOutcome]) -> String {
    let mut sources = HashMap::with_capacity(outcomes.len());
    let mut diagnostics = Vec::new();

    for outcome in outcomes {
        if outcome.changed {
            sources.insert(outcome.path.clone(), outcome.original.clone());
            diagnostics.push(unformatted_diagnostic(outcome));
        }
    }

    let ok = diagnostics.is_empty();
    render_json_with_ok(&sources, "<input>", &diagnostics, ok)
}

/// Recursively discovers `.ichor` source files under the given paths in deterministic sorted order.
pub fn discover_ichor_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    for path in paths {
        if !path.exists() {
            return Err(format!("path does not exist: `{}`", path.display()));
        }
        if path.is_file() {
            found.push(path.clone());
        } else if path.is_dir() {
            walk_dir(path, &mut found)?;
        }
    }
    found.sort();
    found.dedup();
    Ok(found)
}

fn walk_dir(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("failed to read directory `{}`: {}", dir.display(), e))?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|ent| ent.path()))
        .collect();
    paths.sort();

    for path in paths {
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "target" | ".git" | ".ichor-cache" | "node_modules") {
                continue;
            }
            walk_dir(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("ichor") {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cst_lossless_roundtrip_preserves_comments_blank_lines_and_utf8() {
        let src = r#"// Leading file comment — café naïve
/// Doc comment on struct
struct   Account {
    /* nested /* block */ comment */
    id: i64, // inline comment


    balance: Box<i64>,
}

fn greet(name: str) -> str {
    let msg = "hello {name}!"
    return msg
}
"#;
        let cst = parse_cst(src).expect("valid cst");
        assert_eq!(cst.to_source_text(), src);
        let comments = cst.all_comments();
        assert_eq!(comments.len(), 4);
        assert_eq!(comments[0].kind, TriviaKind::LineComment);
        assert_eq!(comments[1].kind, TriviaKind::DocComment);
        assert_eq!(comments[2].kind, TriviaKind::BlockComment);
        assert_eq!(comments[3].kind, TriviaKind::LineComment);
    }

    #[test]
    fn formatter_is_strictly_idempotent_and_preserves_comments_and_strings() {
        let messy = r#"// top comment
struct  Point{
    /* keep /* nested */ comment */
    x :i64,   // x coord



    y:  i64,
}

fn   add( a:i64,b : i64 )->i64{
    let   neg = -a+b*2
    let msg = "keep   spaces  {a + b}  exact!"
    return neg
}
"#;
        let once = format_source(messy).expect("format once");
        let twice = format_source(&once).expect("format twice");
        assert_eq!(once, twice, "formatter must be strictly idempotent");

        // All comments preserved verbatim
        assert!(once.contains("// top comment"));
        assert!(once.contains("/* keep /* nested */ comment */"));
        assert!(once.contains("// x coord"));
        // String literal preserved verbatim
        assert!(once.contains("\"keep   spaces  {a + b}  exact!\""));
        // Canonical spacing applied
        assert!(once.contains("struct Point {"));
        assert!(once.contains("x: i64, // x coord"));
        assert!(once.contains("fn add(a: i64, b: i64) -> i64 {"));
        assert!(once.contains("let neg = -a + b * 2"));
        // Blank lines collapsed to at most 1
        assert!(!once.contains("\n\n\n"));
        // Re-parses cleanly with compiler parser
        let tokens = ichor_lexer::lex(&once).expect("formatted output must lex");
        ichor_parser::parse(&tokens).expect("formatted output must parse");
    }

    #[test]
    fn formatter_handles_generics_references_and_closures_idempotently() {
        let src = r#"fn demo(acc: &mut Account, items: Vec<Option<i64>>) -> i64 {
    let b = &mut acc.balance;
    **b = **b + 1;
    let flag = !false;
    let ok = a < b && c > d;
    let mapped = items.iter().map { |x| x + 1 }.collect();
    return 0;
}
"#;
        let once = format_source(src).expect("format once");
        let twice = format_source(&once).expect("format twice");
        assert_eq!(once, twice);
        assert!(once.contains("acc: &mut Account, items: Vec<Option<i64>>"));
        assert!(once.contains("**b = **b + 1;"));
        assert!(once.contains("let flag = !false;"));
        assert!(once.contains("let ok = a < b && c > d;"));
        assert!(once.contains("{ |x| x + 1 }"));
    }

    #[test]
    fn unified_diff_and_json_check_report() {
        let orig = "fn main(){\n    let x=1;\n}\n";
        let outcome = check_source("demo.ichor", orig).expect("check");
        assert!(outcome.changed);
        assert!(outcome.diff.contains("--- a/demo.ichor"));
        assert!(outcome.diff.contains("+++ b/demo.ichor"));
        assert!(outcome.diff.contains("-fn main(){"));
        assert!(outcome.diff.contains("+fn main() {"));

        let json_str = render_check_json(&[outcome]);
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["schema_version"], ichor_span::DIAGNOSTIC_SCHEMA_VERSION);
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["diagnostics"][0]["code"], "W0790");
        assert_eq!(parsed["diagnostics"][0]["code_name"], "unformatted_file");
        assert_eq!(parsed["diagnostics"][0]["code_id"], 790);
        assert_eq!(parsed["diagnostics"][0]["category"], "lint");
        assert_eq!(parsed["diagnostics"][0]["spans"][0]["file"], "demo.ichor");
        assert_eq!(parsed["diagnostics"][0]["spans"][0]["is_primary"], true);
        assert!(parsed["diagnostics"][0]["notes"].is_array());
        assert!(parsed["diagnostics"][0]["fixes"][0]["replacement"].is_string());
    }

    #[test]
    fn formatter_preserves_screaming_snake_comparisons_nested_generics_raw_ptrs_and_multiline_closures() {
        let src = r#"const MAX_SIZE: i64 = 100;
const MIN_SIZE: i64 = 0;

fn check_bounds(p: *const *mut i64, nested: Vec<Option<Box<i64>>>) -> bool {
    let _ = p;
    let _ = nested;
    let in_range = MAX_SIZE < 10 && MIN_SIZE > 0;
    let f = {
        |x|
        x + 1
    };
    let _ = f;
    return in_range;
}
"#;
        let once = format_source(src).expect("format once");
        let twice = format_source(&once).expect("format twice");
        assert_eq!(once, twice, "must be strictly idempotent");
        assert!(
            once.contains("MAX_SIZE < 10 && MIN_SIZE > 0"),
            "SCREAMING_SNAKE_CASE comparison corrupted:\n{}",
            once
        );
        assert!(
            once.contains("Vec<Option<Box<i64>>>"),
            "3-level nested generic corrupted:\n{}",
            once
        );
        assert!(
            once.contains("p: *const *mut i64"),
            "*const *mut pointer spacing corrupted:\n{}",
            once
        );
        assert!(
            once.contains("        |x|\n"),
            "multiline closure parameter spacing corrupted:\n{}",
            once
        );
    }

    #[test]
    fn preserves_multiline_raw_strings_char_literals_trailing_backslash_and_block_comments() {
        let raw_literal = "r\"line 1\n        indented line 2\n\n    keeps blank line and spaces\n    ends with backslash \\\"";
        let src = format!(
            "/* top\n   multiline /* nested */ block comment */\nfn demo() -> i64 {{\n    let s = {};\n    let open_brace = '{{';\n    let close_brace = '}}';\n    let quote = '\"';\n    let bs = r\"C:\\dir\\\";\n    return 0;\n}}\n",
            raw_literal
        );
        let once = format_source(&src).expect("format once");
        let twice = format_source(&once).expect("format twice");
        assert_eq!(once, twice, "must be idempotent");
        assert!(once.contains(raw_literal), "multiline raw string bytes mutated:\n{}", once);
        assert!(once.contains("let open_brace = '{';"), "char literal mutated:\n{}", once);
        assert!(once.contains("let close_brace = '}';"), "char literal mutated:\n{}", once);
        assert!(once.contains("let quote = '\"';"), "quote char literal mutated:\n{}", once);
        assert!(once.contains("let bs = r\"C:\\dir\\\";"), "raw string ending in \\ mutated:\n{}", once);
        assert!(
            once.contains("/* top\n   multiline /* nested */ block comment */"),
            "block comment mutated:\n{}",
            once
        );
        assert!(once.contains("    return 0;\n}\n"), "indentation broken:\n{}", once);
    }

    #[test]
    fn formats_multiline_paren_and_bracket_groups_and_respects_config() {
        let src = "fn compute(alpha: i64, beta: i64, gamma: i64) -> i64 {\n    let xs = [\n        1,\n        2,\n        3,\n    ];\n    return alpha + beta + gamma;\n}\n";
        let cfg = FormatConfig {
            indent_width: 2,
            max_width: 32,
        };
        let once = format_source_with_config(src, &cfg).expect("format with config");
        let twice = format_source_with_config(&once, &cfg).expect("format twice");
        assert_eq!(once, twice, "config formatting must be strictly idempotent");
        assert!(
            once.contains("fn compute(\n  alpha: i64,\n  beta: i64,\n  gamma: i64\n) -> i64 {"),
            "expected wrapped signature with 2-space indent, got:\n{}",
            once
        );
        assert!(
            once.contains("  let xs = [\n    1,\n    2,\n    3,\n  ];"),
            "expected 2-space multiline bracket group, got:\n{}",
            once
        );
    }

    #[test]
    fn config_toml_parses_defaults_and_custom_values() {
        assert_eq!(FormatConfig::default(), FormatConfig { indent_width: 4, max_width: 100 });
        let parsed = FormatConfig::from_toml_str(
            "# comment\nindent_width = 2\nmax_width = 80 # inline\n",
        )
        .expect("valid config");
        assert_eq!(parsed.indent_width, 2);
        assert_eq!(parsed.max_width, 80);

        let sectioned = FormatConfig::from_toml_str("[fmt]\nindent_width = 8\n").unwrap();
        assert_eq!(sectioned.indent_width, 8);
        assert_eq!(sectioned.max_width, 100);

        assert!(FormatConfig::from_toml_str("indent_width = 0\n").is_err());
        assert!(FormatConfig::from_toml_str("unknown_key = 4\n").is_err());
    }

    #[test]
    fn rejects_lex_and_parse_errors_with_compiler_diagnostics() {
        let lex_err = format_source("fn main() { $ }").expect_err("should reject lex error");
        assert!(!lex_err.is_empty());
        assert_eq!(lex_err[0].code, "E0104");

        let parse_err = format_source("fn main( { }").expect_err("should reject parse error");
        assert!(!parse_err.is_empty());
    }
}
