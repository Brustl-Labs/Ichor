pub mod collector;
pub mod model;
pub mod registry;
pub mod render;
pub mod suggest;

pub use collector::{collect_and_sort, DiagnosticCollector, DEFAULT_MAX_ERRORS_PER_FILE};
pub use model::{
    clamp_char_boundary, line_col_info, span_to_source_pos, Diagnostic, DiagnosticFix,
    DiagnosticInner, DiagnosticNote, FixApplicability, LabeledSpan, Severity, SourcePos, Span,
};
pub use registry::{
    is_valid_snake_case, lookup_by_name, lookup_code, DiagnosticCategory, DiagnosticCodeInfo,
    DIAGNOSTIC_REGISTRY, DIAGNOSTIC_SCHEMA_VERSION, REGISTRY_VERSION,
};
pub use render::{
    render_compact, render_diagnostics_with_format, render_json, render_json_with_ok, render_sarif,
    render_single_tty, ColorMode, OutputFormat, RenderOptions,
};
pub use suggest::{damerau_levenshtein, format_suggestion_note, suggest_near_names};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn diagnostic_is_pointer_sized() {
        assert!(
            std::mem::size_of::<Diagnostic>() <= 16,
            "Diagnostic should stay pointer-sized, got {} bytes",
            std::mem::size_of::<Diagnostic>()
        );
    }

    #[test]
    fn renders_diagnostic_with_location() {
        let src = "fn main() {\n    let x = y;\n}\n";
        let start = src.find('y').unwrap();
        let diag = Diagnostic::error("E0211", "undefined variable `y`", Span::new(start, start + 1));
        let rendered = diag.render("test.ichor", src);
        assert!(rendered.contains("error[E0211]: undefined variable `y`"));
        assert!(rendered.contains("test.ichor:2:13"));
        assert!(rendered.contains("^"));
    }

    #[test]
    fn registry_invariants_hold() {
        let mut codes = HashSet::new();
        let mut ids = HashSet::new();
        let mut names = HashSet::new();

        for entry in DIAGNOSTIC_REGISTRY {
            assert!(codes.insert(entry.code), "duplicate code: {}", entry.code);
            assert!(
                ids.insert(entry.numeric_id),
                "duplicate numeric_id: {}",
                entry.numeric_id
            );
            assert!(
                names.insert(entry.name),
                "duplicate name: {}",
                entry.name
            );
            assert!(
                is_valid_snake_case(entry.name),
                "code {} name `{}` is not valid snake_case",
                entry.code,
                entry.name
            );
            assert!(
                !entry.summary.trim().is_empty(),
                "code {} has empty summary",
                entry.code
            );
            assert_eq!(lookup_code(entry.code), Some(entry));
            assert_eq!(lookup_by_name(entry.name), Some(entry));
        }
    }

    #[test]
    fn utf8_multibyte_line_col_and_byte_offsets() {
        let src = "fn main() {\n    // café naïve\n    let x = y;\n}\n";
        let y_start = src.rfind('y').unwrap();
        let pos = span_to_source_pos(src, Span::new(y_start, y_start + 1));
        assert_eq!(pos.start_byte, y_start);
        assert_eq!(pos.end_byte, y_start + 1);
        assert_eq!(pos.start_line, 3);
        assert_eq!(pos.start_col, 13);

        // Now test multibyte characters on the SAME line as the diagnostic
        let src2 = "/* αβγ */ let z = 1;";
        let z_start = src2.find('z').unwrap();
        // 'α', 'β', 'γ' are 2 bytes each (6 bytes total, 3 chars), so byte offset > char col
        assert!(z_start > 14);
        let pos2 = span_to_source_pos(src2, Span::new(z_start, z_start + 1));
        assert_eq!(pos2.start_byte, z_start);
        assert_eq!(pos2.start_line, 1);
        assert_eq!(pos2.start_col, 15); // "/* αβγ */ let " is 14 chars -> col 15
    }

    #[test]
    fn near_name_suggestions_rank_top_three() {
        let candidates = [
            "counter",
            "count",
            "counts",
            "country",
            "completely_unrelated",
            "conut_extra",
        ];
        let sug = suggest_near_names("conut", candidates.iter().copied(), 3);
        assert!(!sug.is_empty());
        assert!(sug.len() <= 3);
        assert_eq!(sug[0], "count");
    }

    #[test]
    fn collector_sorts_dedups_and_caps_per_file() {
        let mut collector = DiagnosticCollector::with_max_errors_per_file(2);
        collector.push(Diagnostic::error("E0211", "err b", Span::new(20, 21)).with_file("b.ichor"));
        collector.push(Diagnostic::error("E0211", "err a3", Span::new(30, 31)).with_file("a.ichor"));
        collector.push(Diagnostic::error("E0211", "err a1", Span::new(10, 11)).with_file("a.ichor"));
        collector.push(Diagnostic::error("E0211", "err a1", Span::new(10, 11)).with_file("a.ichor")); // dup
        collector.push(Diagnostic::error("E0211", "err a2", Span::new(15, 16)).with_file("a.ichor"));

        let out = collector.finalize();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].file.as_deref(), Some("a.ichor"));
        assert_eq!(out[0].span.start, 10);
        assert_eq!(out[1].file.as_deref(), Some("a.ichor"));
        assert_eq!(out[1].span.start, 15);
        assert_eq!(out[2].file.as_deref(), Some("b.ichor"));
        assert_eq!(collector.truncated_counts().get("a.ichor"), Some(&1));
    }

    #[test]
    fn renders_all_four_formats() {
        let src = "fn main() {\n    let count = 1;\n    let x = conut;\n}\n";
        let start = src.find("conut").unwrap();
        let diag = Diagnostic::error("E0211", "undefined variable `conut`", Span::new(start, start + 5))
            .with_file("demo.ichor")
            .with_primary_label("not found in this scope")
            .with_note("did you mean `count`?", None)
            .with_fix(DiagnosticFix::new(
                "replace with `count`",
                Span::new(start, start + 5),
                "count",
                FixApplicability::MaybeIncorrect,
            ));

        let mut sources = HashMap::new();
        sources.insert("demo.ichor".to_string(), src.to_string());

        let tty_plain = render_diagnostics_with_format(
            &sources,
            "demo.ichor",
            std::slice::from_ref(&diag),
            &RenderOptions {
                format: OutputFormat::Tty,
                color: ColorMode::Never,
                is_tty_override: Some(false),
            },
        );
        assert!(tty_plain.contains("error[E0211]: undefined variable `conut`"));
        assert!(tty_plain.contains("not found in this scope"));
        assert!(tty_plain.contains("did you mean `count`?"));
        assert!(!tty_plain.contains("\x1b["));

        let tty_color = render_diagnostics_with_format(
            &sources,
            "demo.ichor",
            std::slice::from_ref(&diag),
            &RenderOptions {
                format: OutputFormat::Tty,
                color: ColorMode::Always,
                is_tty_override: Some(true),
            },
        );
        assert!(tty_color.contains("\x1b["));

        let compact = render_diagnostics_with_format(
            &sources,
            "demo.ichor",
            std::slice::from_ref(&diag),
            &RenderOptions {
                format: OutputFormat::Compact,
                ..Default::default()
            },
        );
        assert!(compact.contains("demo.ichor:3:13: error[E0211/undefined_variable]: undefined variable `conut`"));

        let json_str = render_diagnostics_with_format(
            &sources,
            "demo.ichor",
            std::slice::from_ref(&diag),
            &RenderOptions {
                format: OutputFormat::Json,
                ..Default::default()
            },
        );
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["schema_version"], DIAGNOSTIC_SCHEMA_VERSION);
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["diagnostics"][0]["code"], "E0211");
        assert_eq!(parsed["diagnostics"][0]["fixes"][0]["replacement"], "count");

        let sarif_str = render_diagnostics_with_format(
            &sources,
            "demo.ichor",
            std::slice::from_ref(&diag),
            &RenderOptions {
                format: OutputFormat::Sarif,
                ..Default::default()
            },
        );
        let sarif: serde_json::Value = serde_json::from_str(&sarif_str).unwrap();
        assert_eq!(sarif["version"], "2.1.0");
        assert_eq!(sarif["runs"][0]["results"][0]["ruleId"], "E0211");
        assert_eq!(sarif["runs"][0]["tool"]["driver"]["rules"][0]["id"], "E0211");
    }

    #[test]
    fn unsafe_boundary_codes_do_not_collide_with_c_backend_codes() {
        let safety_cases = [
            ("E0401", "unsafe_raw_ptr_deref"),
            ("E0402", "unsafe_fn_call"),
            ("E0403", "unsafe_extern_ffi_call"),
            ("E0404", "unsafe_static_mut_access"),
            ("E0405", "unchecked_pointer_cast"),
        ];
        for (code, expected_name) in safety_cases {
            let info = lookup_code(code).unwrap_or_else(|| panic!("missing {}", code));
            assert_eq!(info.name, expected_name);
            assert_eq!(info.category, DiagnosticCategory::Type);
            assert!(!info.name.starts_with("c_backend_"));
            assert!(!info.name.starts_with("c_compiler_"));
        }

        let codegen_cases = [
            ("E0440", "c_backend_write_error"),
            ("E0441", "c_compiler_failed"),
            ("E0442", "c_compiler_invoke_error"),
            ("E0443", "c_backend_missing_compiler"),
        ];
        for (code, expected_name) in codegen_cases {
            let info = lookup_code(code).unwrap_or_else(|| panic!("missing {}", code));
            assert_eq!(info.name, expected_name);
            assert_eq!(info.category, DiagnosticCategory::Codegen);
        }
    }

    #[test]
    fn semantic_codes_do_not_collide_across_crates() {
        let expected = [
            ("E0218", "struct_field_type_mismatch", DiagnosticCategory::Type),
            ("E0219", "unknown_struct_field", DiagnosticCategory::Resolution),
            ("E0220", "field_access_on_non_struct", DiagnosticCategory::Type),
            ("E0229", "duplicate_struct_field", DiagnosticCategory::Type),
            ("E0405", "unchecked_pointer_cast", DiagnosticCategory::Type),
            ("E0411", "native_object_write_error", DiagnosticCategory::Codegen),
            ("E0412", "native_linker_failed", DiagnosticCategory::Codegen),
            ("E0414", "native_unsupported_sanitizer", DiagnosticCategory::Codegen),
            ("E0415", "native_unsupported_link_options", DiagnosticCategory::Codegen),
            ("E0416", "native_missing_entry_point", DiagnosticCategory::Codegen),
            ("E0417", "native_unresolved_symbol", DiagnosticCategory::Codegen),
            ("E0501", "effect_signature_mismatch", DiagnosticCategory::Effect),
            ("E0502", "unknown_effect", DiagnosticCategory::Effect),
            ("E0506", "missing_unsafe_capability", DiagnosticCategory::Effect),
            ("E0507", "missing_ffi_capability", DiagnosticCategory::Effect),
            ("E0508", "missing_capability_summary", DiagnosticCategory::Effect),
        ];
        for (code, name, category) in expected {
            let info = lookup_code(code).unwrap_or_else(|| panic!("missing {}", code));
            assert_eq!(info.name, name, "code {} name mismatch", code);
            assert_eq!(info.category, category, "code {} category mismatch", code);
        }
    }
}
