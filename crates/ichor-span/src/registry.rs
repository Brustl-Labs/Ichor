use serde::{Deserialize, Serialize};
use std::fmt;

use crate::model::Severity;

/// Semantic version of the central diagnostic code registry.
pub const REGISTRY_VERSION: &str = "1.0.0";

/// Semantic version of the machine-readable JSON diagnostic schema.
pub const DIAGNOSTIC_SCHEMA_VERSION: &str = "1.0.0";

/// Compiler phase category for a diagnostic code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCategory {
    Lexer,
    Parser,
    Resolution,
    Type,
    Ownership,
    Effect,
    Codegen,
    Io,
    Lint,
}

impl DiagnosticCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            DiagnosticCategory::Lexer => "lexer",
            DiagnosticCategory::Parser => "parser",
            DiagnosticCategory::Resolution => "resolution",
            DiagnosticCategory::Type => "type",
            DiagnosticCategory::Ownership => "ownership",
            DiagnosticCategory::Effect => "effect",
            DiagnosticCategory::Codegen => "codegen",
            DiagnosticCategory::Io => "io",
            DiagnosticCategory::Lint => "lint",
        }
    }
}

impl fmt::Display for DiagnosticCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Metadata entry in the central diagnostic code registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiagnosticCodeInfo {
    /// Canonical string code (e.g. `"E0211"`).
    pub code: &'static str,
    /// Stable numeric identifier (e.g. `211`).
    pub numeric_id: u16,
    /// Stable `snake_case` symbolic name (e.g. `"undefined_variable"`).
    pub name: &'static str,
    /// Default severity level.
    pub default_severity: Severity,
    /// Concise human-readable summary of the diagnostic.
    pub summary: &'static str,
    /// Compiler phase category.
    pub category: DiagnosticCategory,
}

const fn err(
    code: &'static str,
    numeric_id: u16,
    name: &'static str,
    summary: &'static str,
    category: DiagnosticCategory,
) -> DiagnosticCodeInfo {
    DiagnosticCodeInfo {
        code,
        numeric_id,
        name,
        default_severity: Severity::Error,
        summary,
        category,
    }
}

const fn warn(
    code: &'static str,
    numeric_id: u16,
    name: &'static str,
    summary: &'static str,
    category: DiagnosticCategory,
) -> DiagnosticCodeInfo {
    DiagnosticCodeInfo {
        code,
        numeric_id,
        name,
        default_severity: Severity::Warning,
        summary,
        category,
    }
}

/// Central, versioned registry of every diagnostic code emitted by the Ichor compiler.
pub const DIAGNOSTIC_REGISTRY: &[DiagnosticCodeInfo] = &[
    // --- Lexer (E0101..E0109) ---
    err("E0101", 101, "unterminated_block_comment", "Unterminated block comment", DiagnosticCategory::Lexer),
    err("E0102", 102, "invalid_float_literal", "Invalid floating-point literal", DiagnosticCategory::Lexer),
    err("E0103", 103, "invalid_integer_literal", "Invalid integer literal", DiagnosticCategory::Lexer),
    err("E0104", 104, "unexpected_character", "Unexpected character in source input", DiagnosticCategory::Lexer),
    err("E0105", 105, "unterminated_string_literal", "Unterminated string literal", DiagnosticCategory::Lexer),
    err("E0106", 106, "invalid_char_literal", "Invalid or unterminated character literal", DiagnosticCategory::Lexer),
    err("E0107", 107, "invalid_string_interpolation", "Invalid string interpolation syntax", DiagnosticCategory::Lexer),
    err("E0108", 108, "lexer_recursion_limit_exceeded", "Maximum string interpolation nesting depth exceeded", DiagnosticCategory::Lexer),

    // --- Parser (E0110..E0119) ---
    err("E0110", 110, "unexpected_token", "Expected a specific token during parsing", DiagnosticCategory::Parser),
    err("E0111", 111, "expected_identifier", "Expected an identifier", DiagnosticCategory::Parser),
    err("E0112", 112, "invalid_top_level_item", "Expected a top-level item (`fn`, `struct`, or `import`)", DiagnosticCategory::Parser),
    err("E0113", 113, "invalid_array_length", "Array length must be a non-negative integer literal", DiagnosticCategory::Parser),
    err("E0114", 114, "expected_type", "Expected a type expression", DiagnosticCategory::Parser),
    err("E0115", 115, "missing_semicolon_or_invalid_attribute", "Expected `;` after expression or encountered invalid struct attribute", DiagnosticCategory::Parser),
    err("E0116", 116, "invalid_array_repeat_count", "Array repeat count must be a non-negative integer literal", DiagnosticCategory::Parser),
    err("E0117", 117, "expected_expression", "Expected an expression or valid numeric literal argument", DiagnosticCategory::Parser),
    err("E0118", 118, "invalid_layout_argument", "Invalid `@layout(...)` attribute argument", DiagnosticCategory::Parser),
    err("E0119", 119, "recursion_limit_exceeded", "Maximum parser recursion depth exceeded", DiagnosticCategory::Parser),

    // --- Module Resolution & IO (E0120..E0129) ---
    err("E0120", 120, "empty_import_path", "Empty module import path", DiagnosticCategory::Resolution),
    err("E0121", 121, "unresolved_module", "Cannot resolve imported module path", DiagnosticCategory::Resolution),
    err("E0122", 122, "circular_module_import", "Circular module import detected", DiagnosticCategory::Resolution),
    err("E0123", 123, "source_file_read_error", "Failed to read or validate `.ichor` source file", DiagnosticCategory::Io),

    // --- Resolution & Type Checking (E0200..E0249) ---
    err("E0200", 200, "duplicate_struct_definition", "Duplicate struct definition in module", DiagnosticCategory::Resolution),
    err("E0201", 201, "duplicate_function_definition", "Duplicate function definition in module", DiagnosticCategory::Resolution),
    err("E0202", 202, "unknown_type", "Unknown or unresolved type name", DiagnosticCategory::Resolution),
    err("E0203", 203, "mismatched_return_type", "Return expression type does not match function signature", DiagnosticCategory::Type),
    err("E0204", 204, "missing_return_value", "Function may exit without returning declared value", DiagnosticCategory::Type),
    err("E0205", 205, "let_type_mismatch", "Initializer type does not match `let` binding type annotation", DiagnosticCategory::Type),
    err("E0206", 206, "assignment_type_mismatch", "Assigned value type does not match target variable type", DiagnosticCategory::Type),
    err("E0207", 207, "non_bool_if_condition", "`if` condition must have type `bool`", DiagnosticCategory::Type),
    err("E0208", 208, "non_bool_while_condition", "`while` condition must have type `bool`", DiagnosticCategory::Type),
    err("E0209", 209, "missing_return_expression", "`return` statement requires a value for non-unit function", DiagnosticCategory::Type),
    err("E0210", 210, "loop_control_outside_loop", "`break` or `continue` used outside of a loop", DiagnosticCategory::Type),
    err("E0211", 211, "undefined_variable", "Reference to an undefined variable in current scope", DiagnosticCategory::Resolution),
    err("E0212", 212, "invalid_unary_operand", "Unary operator cannot be applied to operand type", DiagnosticCategory::Type),
    err("E0213", 213, "binary_operand_type_mismatch", "Mismatched operand types for binary operator", DiagnosticCategory::Type),
    err("E0214", 214, "invalid_binary_operand_type", "Binary operator requires a different operand type category", DiagnosticCategory::Type),
    err("E0215", 215, "cannot_dereference_type", "Cannot dereference non-reference/non-box type", DiagnosticCategory::Type),
    err("E0216", 216, "unknown_struct", "Unknown struct type in struct literal", DiagnosticCategory::Resolution),
    err("E0217", 217, "struct_field_count_mismatch", "Struct literal field count does not match definition", DiagnosticCategory::Type),
    err("E0218", 218, "struct_field_type_mismatch", "Struct literal field value type does not match definition", DiagnosticCategory::Type),
    err("E0219", 219, "unknown_struct_field", "Struct has no field with the given name", DiagnosticCategory::Resolution),
    err("E0220", 220, "field_access_on_non_struct", "Cannot access a named field on a non-struct type", DiagnosticCategory::Type),
    err("E0221", 221, "array_element_type_mismatch", "Array literal elements must all have the same type", DiagnosticCategory::Type),
    err("E0222", 222, "non_integer_array_index", "Array index expression must have an integer type", DiagnosticCategory::Type),
    err("E0223", 223, "cannot_index_type", "Cannot index into a non-array type", DiagnosticCategory::Type),
    err("E0224", 224, "invalid_type_cast", "Invalid type cast between incompatible types", DiagnosticCategory::Type),
    err("E0225", 225, "argument_count_mismatch", "Function called with wrong number of arguments", DiagnosticCategory::Type),
    err("E0226", 226, "argument_type_mismatch", "Function argument type does not match parameter type", DiagnosticCategory::Type),
    err("E0227", 227, "undefined_function", "Call to an undefined function or intrinsic", DiagnosticCategory::Resolution),
    err("E0228", 228, "non_copy_array_repeat", "Array repeat expression requires a `Copy` element type", DiagnosticCategory::Type),
    err("E0229", 229, "duplicate_struct_field", "Duplicate field in struct or enum variant literal", DiagnosticCategory::Type),
    err("E0230", 230, "unsupported_simd_lane_type", "Unsupported SIMD vector lane element type", DiagnosticCategory::Type),
    err("E0231", 231, "unsupported_simd_lane_count", "Unsupported SIMD vector lane count (must be power of two in 2..=64)", DiagnosticCategory::Type),
    err("E0232", 232, "invalid_simd_shuffle_mask", "SIMD shuffle mask must be a constant integer array literal", DiagnosticCategory::Type),
    err("E0233", 233, "simd_lane_out_of_bounds", "SIMD lane or memory access index is out of bounds", DiagnosticCategory::Type),
    err("E0234", 234, "unsupported_multiversion_target", "Unsupported CPU target in `#[multiversion(...)]` attribute", DiagnosticCategory::Type),
    err("E0235", 235, "unknown_function_attribute", "Unknown function attribute", DiagnosticCategory::Resolution),
    err("E0236", 236, "invalid_test_signature", "`#[test]` function must take zero arguments and return `()` or `i64`", DiagnosticCategory::Type),
    // SAFETY-REVIEW: diagnostic registry description referencing the Ichor attribute, not a skipped Rust test
    err("E0237", 237, "invalid_test_attribute", "Invalid test attribute usage (`#[should_panic]` or `#[ignore]`)", DiagnosticCategory::Type),
    err("E0240", 240, "incompatible_soa_repr", "`@layout(SoA)` cannot be combined with explicit `@repr(...)`", DiagnosticCategory::Type),
    err("E0241", 241, "invalid_soa_field", "`@layout(SoA)` struct cannot contain reference or self-referential fields", DiagnosticCategory::Type),
    err("E0242", 242, "invalid_struct_alignment", "`@align(...)` requires a positive power-of-two alignment", DiagnosticCategory::Type),
    err("E0243", 243, "circular_type_dependency", "Circular by-value struct type dependency has infinite size", DiagnosticCategory::Type),
    err("E0244", 244, "non_exhaustive_match", "Non-exhaustive `match` expression does not cover all possible values", DiagnosticCategory::Type),
    err("E0245", 245, "invalid_try_operator", "`?` operator used outside a compatible `Option`/`Result`/`fails` function or `try` block", DiagnosticCategory::Type),
    err("E0246", 246, "invalid_trait_impl", "Trait implementation does not match trait definition", DiagnosticCategory::Type),
    err("E0250", 250, "non_exhaustive_enum_match", "Non-exhaustive `match` expression does not cover all enum variants", DiagnosticCategory::Type),
    err("E0251", 251, "unknown_enum_variant", "Unknown enum variant in pattern or constructor", DiagnosticCategory::Resolution),
    err("E0252", 252, "invalid_enum_pattern", "Invalid enum variant pattern or arity mismatch", DiagnosticCategory::Type),
    err("E0260", 260, "await_outside_async_fn", "`await` is only allowed inside an `async fn`", DiagnosticCategory::Type),
    err("E0261", 261, "await_non_future", "Cannot `await` a value of non-Future type", DiagnosticCategory::Type),
    err("E0262", 262, "block_on_non_future", "`block_on` expects an async Future value", DiagnosticCategory::Type),
    err("E0263", 263, "async_frame_size_non_async", "`async_frame_size` requires an `async fn` target", DiagnosticCategory::Type),
    err("E0264", 264, "fn_addr_async_fn", "Cannot take raw `fn_addr` of an `async fn` directly", DiagnosticCategory::Type),
    err("E0265", 265, "private_item_access", "Item is private and cannot be accessed outside its defining module", DiagnosticCategory::Resolution),
    err("E0266", 266, "invalid_const_initializer", "Invalid or unsupported compile-time constant initializer", DiagnosticCategory::Type),

    // --- Ownership & Borrow Checking (E0301..E0313) ---
    err("E0301", 301, "use_after_move", "Use or borrow of a moved value", DiagnosticCategory::Ownership),
    err("E0302", 302, "assign_to_immutable", "Cannot assign to or mutate an immutable variable", DiagnosticCategory::Ownership),
    err("E0303", 303, "mutable_borrow_of_immutable", "Cannot mutably borrow a variable not declared `mut`", DiagnosticCategory::Ownership),
    err("E0304", 304, "mutate_through_immutable_ref", "Cannot mutate through an immutable reference `&T`", DiagnosticCategory::Ownership),
    err("E0305", 305, "conflicting_mutable_borrow", "Cannot borrow variable as mutable because it is already borrowed", DiagnosticCategory::Ownership),
    err("E0306", 306, "conflicting_immutable_borrow", "Cannot use or borrow variable as immutable while mutably borrowed", DiagnosticCategory::Ownership),
    err("E0307", 307, "assign_while_borrowed", "Cannot assign to or mutate a variable while it is borrowed", DiagnosticCategory::Ownership),
    err("E0308", 308, "move_while_borrowed", "Cannot move out of a variable while it is borrowed", DiagnosticCategory::Ownership),
    err("E0309", 309, "escaping_local_reference", "Cannot return a reference to a local variable", DiagnosticCategory::Ownership),
    err("E0310", 310, "escaping_scope_view", "Borrowed view escapes its owning lexical scope", DiagnosticCategory::Ownership),
    err("E0311", 311, "escaping_arena_view", "Arena-derived view escapes its owning arena scope or function", DiagnosticCategory::Ownership),
    err("E0313", 313, "move_out_of_borrowed_view", "Cannot move a non-Copy value or field out of a borrowed view", DiagnosticCategory::Ownership),

    // --- Unsafe Boundary & Safety (E0401..E0405) ---
    // SAFETY-REVIEW: diagnostic registry descriptions referencing unsafe language constructs.
    err("E0401", 401, "unsafe_raw_ptr_deref", "Dereferencing a raw pointer requires an `unsafe` block or `unsafe fn`", DiagnosticCategory::Type),
    // SAFETY-REVIEW: diagnostic registry descriptions referencing unsafe language constructs.
    err("E0402", 402, "unsafe_fn_call", "Calling an `unsafe` function, method, or operation requires an `unsafe` block or `unsafe fn`", DiagnosticCategory::Type),
    // SAFETY-REVIEW: diagnostic registry descriptions referencing unsafe language constructs.
    err("E0403", 403, "unsafe_extern_ffi_call", "Calling an `extern` FFI function requires an `unsafe` block or `unsafe fn`", DiagnosticCategory::Type),
    // SAFETY-REVIEW: diagnostic registry descriptions referencing unsafe language constructs.
    err("E0404", 404, "unsafe_static_mut_access", "Accessing a `static mut` item requires an `unsafe` block or `unsafe fn`", DiagnosticCategory::Type),
    err("E0405", 405, "unchecked_pointer_cast", "Unchecked raw pointer or reference cast requires an `unsafe` block", DiagnosticCategory::Type),

    // --- Codegen & Linking (E0400, E0410..E0443) ---
    err("E0400", 400, "codegen_unsupported_backend", "Selected codegen backend is unavailable or unsupported", DiagnosticCategory::Codegen),
    err("E0410", 410, "native_codegen_error", "Native/LLVM backend code generation error", DiagnosticCategory::Codegen),
    err("E0411", 411, "native_object_write_error", "Failed to write native/LLVM object or IR file", DiagnosticCategory::Codegen),
    err("E0412", 412, "native_linker_failed", "Native/LLVM linker or toolchain invocation failed", DiagnosticCategory::Codegen),
    err("E0413", 413, "native_io_error", "Native/LLVM backend I/O or verification error", DiagnosticCategory::Codegen),
    err("E0414", 414, "native_unsupported_sanitizer", "Native backend does not support sanitizer instrumentation", DiagnosticCategory::Codegen),
    err("E0415", 415, "native_unsupported_link_options", "Native backend does not support external linker flags", DiagnosticCategory::Codegen),
    err("E0416", 416, "native_missing_entry_point", "Native x86_64 backend requires a `main` entry function", DiagnosticCategory::Codegen),
    err("E0417", 417, "native_unresolved_symbol", "Unresolved function symbol during native x86_64 code generation", DiagnosticCategory::Codegen),
    err("E0420", 420, "cranelift_flag_error", "Cranelift settings flag configuration error", DiagnosticCategory::Codegen),
    err("E0421", 421, "cranelift_target_error", "Cranelift host target ISA selection error", DiagnosticCategory::Codegen),
    err("E0422", 422, "cranelift_isa_error", "Cranelift ISA builder error", DiagnosticCategory::Codegen),
    err("E0423", 423, "cranelift_object_builder_error", "Cranelift object module builder error", DiagnosticCategory::Codegen),
    err("E0424", 424, "cranelift_extern_decl_error", "Cranelift external runtime function declaration error", DiagnosticCategory::Codegen),
    err("E0425", 425, "cranelift_fn_decl_error", "Cranelift function declaration error", DiagnosticCategory::Codegen),
    err("E0426", 426, "cranelift_fn_define_error", "Cranelift function definition error", DiagnosticCategory::Codegen),
    err("E0427", 427, "cranelift_main_decl_error", "Cranelift `main` entry declaration error", DiagnosticCategory::Codegen),
    err("E0428", 428, "cranelift_main_define_error", "Cranelift `main` entry definition error", DiagnosticCategory::Codegen),
    err("E0429", 429, "cranelift_emit_error", "Cranelift unsupported feature or object emission error", DiagnosticCategory::Codegen),
    err("E0430", 430, "cranelift_shim_write_error", "Failed to write Cranelift runtime shim source", DiagnosticCategory::Codegen),
    err("E0431", 431, "cranelift_shim_compile_failed", "Failed to compile Cranelift runtime shim", DiagnosticCategory::Codegen),
    err("E0432", 432, "cranelift_shim_invoke_error", "Failed to invoke C compiler for Cranelift runtime shim", DiagnosticCategory::Codegen),
    err("E0433", 433, "cranelift_obj_write_error", "Failed to write Cranelift object file", DiagnosticCategory::Codegen),
    err("E0434", 434, "cranelift_link_failed", "Failed to link Cranelift object file", DiagnosticCategory::Codegen),
    err("E0435", 435, "cranelift_link_invoke_error", "Failed to invoke linker for Cranelift object file", DiagnosticCategory::Codegen),
    err("E0436", 436, "invalid_linker_override", "Specified linker override was not found or is not executable", DiagnosticCategory::Codegen),
    err("E0440", 440, "c_backend_write_error", "Failed to write generated C source file", DiagnosticCategory::Codegen),
    err("E0441", 441, "c_compiler_failed", "External C compiler failed to compile generated C code", DiagnosticCategory::Codegen),
    err("E0442", 442, "c_compiler_invoke_error", "Failed to invoke external C compiler", DiagnosticCategory::Codegen),
    err("E0443", 443, "c_backend_missing_compiler", "No suitable C compiler found for C backend", DiagnosticCategory::Codegen),

    // --- Effect System (E0500..E0509) ---
    err("E0500", 500, "unhandled_effect", "Effect performed without a matching handler in scope", DiagnosticCategory::Effect),
    err("E0501", 501, "effect_signature_mismatch", "Effect operation arguments or return type do not match declaration", DiagnosticCategory::Effect),
    err("E0502", 502, "unknown_effect", "Reference to an undeclared effect", DiagnosticCategory::Effect),
    err("E0503", 503, "missing_host_capability", "Package uses a host capability not granted in root `ichor.toml`", DiagnosticCategory::Effect),
    err("E0504", 504, "invalid_capability_manifest", "Invalid or malformed `ichor.toml` capability manifest", DiagnosticCategory::Io),
    err("E0505", 505, "package_test_failed", "Package or workspace test execution failed", DiagnosticCategory::Io),
    // SAFETY-REVIEW: diagnostic registry description referencing unsafe language capability.
    err("E0506", 506, "missing_unsafe_capability", "Package uses `unsafe` capability not granted in root `ichor.toml`", DiagnosticCategory::Effect),
    err("E0507", 507, "missing_ffi_capability", "Package uses `allow_ffi` capability not granted in root `ichor.toml`", DiagnosticCategory::Effect),
    err("E0508", 508, "missing_capability_summary", "Missing capability summary for module under default-deny policy", DiagnosticCategory::Effect),

    // --- Concurrency & Thread Safety (E0601..E0606) ---
    err("E0601", 601, "non_send_across_thread_boundary", "Value does not implement `Send` and cannot be transferred across a thread boundary", DiagnosticCategory::Type),
    err("E0602", 602, "non_sync_across_thread_boundary", "Type does not implement `Sync` and cannot be shared by reference across a thread boundary", DiagnosticCategory::Type),
    err("E0603", 603, "spawn_scoped_outside_scope", "`spawn_scoped` can only be called inside a structured `scope { ... }` block", DiagnosticCategory::Type),
    err("E0604", 604, "reference_escapes_concurrency_scope", "Borrowed reference cannot escape its concurrency scope into a detached task, channel, or global static", DiagnosticCategory::Ownership),
    err("E0605", 605, "safe_manual_send_sync_impl", "Manual implementation of `Send` or `Sync` requires `unsafe impl`", DiagnosticCategory::Type),
    err("E0606", 606, "concurrent_mutable_reference_aliasing", "Cannot share a plain `&mut` reference across multiple concurrent tasks", DiagnosticCategory::Ownership),

    // --- Linter: Idiom (W0701..W0709) ---
    warn("W0701", 701, "redundant_return", "Unnecessary explicit `return` on the final statement of a function", DiagnosticCategory::Lint),
    warn("W0702", 702, "redundant_parens", "Unnecessary parentheses around control-flow condition", DiagnosticCategory::Lint),
    warn("W0703", 703, "empty_block", "Empty control-flow block", DiagnosticCategory::Lint),
    warn("W0704", 704, "bool_comparison", "Redundant comparison with a boolean literal", DiagnosticCategory::Lint),
    warn("W0705", 705, "self_assignment", "Variable is assigned to itself", DiagnosticCategory::Lint),
    warn("W0706", 706, "double_negation", "Redundant double boolean negation (`!!x`)", DiagnosticCategory::Lint),

    // --- Linter: Naming & Lexicon (W0710..W0719) ---
    warn("W0710", 710, "non_snake_case_fn", "Function or method name should use `snake_case`", DiagnosticCategory::Lint),
    warn("W0711", 711, "non_snake_case_var", "Variable or parameter name should use `snake_case`", DiagnosticCategory::Lint),
    warn("W0712", 712, "non_pascal_case_type", "Type, trait, enum, variant, or effect name should use `PascalCase`", DiagnosticCategory::Lint),
    warn("W0713", 713, "non_screaming_snake_const", "Constant or static name should use `SCREAMING_SNAKE_CASE`", DiagnosticCategory::Lint),
    warn("W0714", 714, "ownership_verb_mismatch", "Borrowing verb performs a hidden `.clone()`; use an explicit cloning verb", DiagnosticCategory::Lint),

    // --- Linter: Performance (W0720..W0729) ---
    warn("W0720", 720, "clone_in_loop", "Calling `.clone()` inside a loop may cause repeated heap allocations", DiagnosticCategory::Lint),
    warn("W0721", 721, "redundant_clone", "Redundant `.clone()` on a `Copy` literal value", DiagnosticCategory::Lint),
    warn("W0722", 722, "needless_collect", "Collecting into a temporary container before calling `.len()`, `.is_empty()`, or `.iter()`", DiagnosticCategory::Lint),

    // --- Linter: Dead Code (W0730..W0739) ---
    warn("W0730", 730, "unused_variable", "Local variable is never read", DiagnosticCategory::Lint),
    warn("W0731", 731, "unused_mut", "Variable is declared `mut` but never mutated", DiagnosticCategory::Lint),
    warn("W0732", 732, "unreachable_code", "Unreachable statement following `return`, `break`, or `continue`", DiagnosticCategory::Lint),
    warn("W0733", 733, "unused_function", "Private function is never called", DiagnosticCategory::Lint),
    warn("W0734", 734, "unused_import", "Imported module or symbol is never referenced", DiagnosticCategory::Lint),

    // --- Formatter (W0790) ---
    warn("W0790", 790, "unformatted_file", "File does not match canonical `ichor fmt` style", DiagnosticCategory::Lint),
];

/// Looks up a diagnostic code in the central registry by its canonical string code (e.g. `"E0211"`).
pub fn lookup_code(code: &str) -> Option<&'static DiagnosticCodeInfo> {
    DIAGNOSTIC_REGISTRY.iter().find(|entry| entry.code == code)
}

/// Looks up a diagnostic code in the central registry by its `snake_case` name.
pub fn lookup_by_name(name: &str) -> Option<&'static DiagnosticCodeInfo> {
    DIAGNOSTIC_REGISTRY.iter().find(|entry| entry.name == name)
}

/// Returns `true` if `name` is valid `snake_case` (non-empty, lowercase ASCII letters, digits, underscores).
pub fn is_valid_snake_case(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let bytes = name.as_bytes();
    if bytes[0] == b'_' || bytes[bytes.len() - 1] == b'_' {
        return false;
    }
    let mut prev_underscore = false;
    for &b in bytes {
        if b == b'_' {
            if prev_underscore {
                return false;
            }
            prev_underscore = true;
        } else if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_underscore = false;
        } else {
            return false;
        }
    }
    true
}
