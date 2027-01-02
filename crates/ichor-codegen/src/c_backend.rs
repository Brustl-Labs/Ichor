use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ichor_ast::{BinaryOp, UnaryOp};
use ichor_mir::*;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{StructInfo, Type};

use crate::c_runtime_cache::{
    default_c_runtime_cache_dir, ensure_cached_c_runtime_in_dir, RuntimeSlices,
};
use crate::{parse_target_feature, LtoMode, SanitizerMode, TargetConfig};

pub(crate) fn program_uses_sys_intrinsics(mir: &MirProgram) -> bool {
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    if callee.starts_with("sys_") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub(crate) fn program_uses_sync_intrinsics(mir: &MirProgram) -> bool {
    for func in &mir.functions {
        for l in &func.locals {
            if matches!(&l.ty, Type::Struct(n) if Type::is_lock_guard_struct(n)) {
                return true;
            }
        }
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    if callee.starts_with("sync_") || callee.starts_with("task_rt_") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub(crate) fn program_uses_mem_intrinsics(mir: &MirProgram) -> bool {
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    if callee.starts_with("mem_") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub(crate) fn program_uses_rt_bridge(mir: &MirProgram) -> bool {
    mir.extern_fns.iter().any(|e| e.name.starts_with("ichor_rt_"))
}

pub(crate) fn program_uses_eco_intrinsics(mir: &MirProgram) -> bool {
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    if callee.starts_with("eco_") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Output of multi-CGU C11 code generation: a shared header plus one `.c` translation unit per CGU.
#[derive(Debug, Clone)]
pub struct CCguOutput {
    pub common_header: String,
    pub cgu_sources: Vec<String>,
}

/// Returns `true` if `name` is a standard C library function already declared by
/// the C standard headers (`<stdio.h>`, `<stdlib.h>`, `<string.h>`, `<math.h>`)
/// unconditionally `#include`d at the top of generated C units.
///
/// Re-emitting `extern <c_type> <name>(...);` for these symbols causes hard C
/// compilation errors when Ichor's fixed-width integer/pointer C types differ
/// in C type identity from the platform header's typedefs (for example, on
/// macOS/Darwin `int64_t` is `long long` while `<stdlib.h>` declares
/// `long labs(long)`, and on Linux LP64 `int64_t` is `long` while `<stdlib.h>`
/// declares `long long llabs(long long)`).
fn is_included_c_stdlib_fn(name: &str) -> bool {
    matches!(
        name,
        // <stdlib.h>
        "abs"
            | "labs"
            | "llabs"
            | "div"
            | "ldiv"
            | "lldiv"
            | "atoi"
            | "atol"
            | "atoll"
            | "atof"
            | "strtol"
            | "strtoll"
            | "strtoul"
            | "strtoull"
            | "strtod"
            | "strtof"
            | "strtold"
            | "malloc"
            | "calloc"
            | "realloc"
            | "free"
            | "abort"
            | "exit"
            | "_Exit"
            | "quick_exit"
            | "atexit"
            | "getenv"
            | "system"
            | "rand"
            | "srand"
            | "qsort"
            | "bsearch"
            // <string.h>
            | "memcpy"
            | "memmove"
            | "memset"
            | "memcmp"
            | "memchr"
            | "strlen"
            | "strcmp"
            | "strncmp"
            | "strcpy"
            | "strncpy"
            | "strcat"
            | "strncat"
            | "strchr"
            | "strrchr"
            | "strstr"
            | "strspn"
            | "strcspn"
            | "strpbrk"
            | "strtok"
            | "strerror"
            // <stdio.h>
            | "printf"
            | "fprintf"
            | "sprintf"
            | "snprintf"
            | "puts"
            | "fputs"
            | "putchar"
            | "fputc"
            | "putc"
            | "getchar"
            | "fgetc"
            | "getc"
            | "ungetc"
            | "fgets"
            | "fopen"
            | "freopen"
            | "fclose"
            | "fflush"
            | "fread"
            | "fwrite"
            | "fseek"
            | "ftell"
            | "rewind"
            | "feof"
            | "ferror"
            | "clearerr"
            | "remove"
            | "rename"
            | "perror"
            // <math.h>
            | "sin"
            | "cos"
            | "tan"
            | "asin"
            | "acos"
            | "atan"
            | "atan2"
            | "sinh"
            | "cosh"
            | "tanh"
            | "exp"
            | "exp2"
            | "log"
            | "log2"
            | "log10"
            | "pow"
            | "sqrt"
            | "cbrt"
            | "hypot"
            | "ceil"
            | "floor"
            | "trunc"
            | "round"
            | "fabs"
            | "fmod"
            | "fma"
            | "fmin"
            | "fmax"
            | "sinf"
            | "cosf"
            | "tanf"
            | "asinf"
            | "acosf"
            | "atanf"
            | "atan2f"
            | "expf"
            | "exp2f"
            | "logf"
            | "log2f"
            | "log10f"
            | "powf"
            | "sqrtf"
            | "cbrtf"
            | "hypotf"
            | "ceilf"
            | "floorf"
            | "truncf"
            | "roundf"
            | "fabsf"
            | "fmodf"
            | "fmaf"
            | "fminf"
            | "fmaxf"
    )
}

fn emit_extern_fn_decls(out: &mut String, extern_fns: &[MirExternFn], skip_ichor_rt: bool) {
    let mut emitted_any = false;
    for ef in extern_fns {
        if skip_ichor_rt && ef.name.starts_with("ichor_rt_") {
            continue;
        }
        if is_included_c_stdlib_fn(&ef.name) {
            continue;
        }
        let ret = if ef.return_type == Type::Unit {
            "void".to_string()
        } else {
            c_type(&ef.return_type)
        };
        let params = if ef.params.is_empty() {
            "void".to_string()
        } else {
            ef.params.iter().map(c_type).collect::<Vec<_>>().join(", ")
        };
        let _ = writeln!(out, "extern {} {}({});", ret, ef.name, params);
        emitted_any = true;
    }
    if emitted_any {
        out.push('\n');
    }
}

fn emit_runtime_extern_decls(
    slices: RuntimeSlices,
    out: &mut String,
    mir_externs: &HashSet<String>,
) {
    let mut seen: HashSet<String> = HashSet::new();
    let mut emit_from = |src: &str| {
        for line in src.lines() {
            if let Some(rest) = line.strip_prefix("ICHOR_RT_API ") {
                if let Some(brace_idx) = rest.find('{') {
                    let sig = rest[..brace_idx].trim();
                    if !sig.is_empty() && seen.insert(sig.to_string()) {
                        let _ = writeln!(out, "extern {};", sig);
                    }
                }
            }
        }
    };
    if slices.needs_sys {
        emit_from(crate::sys_runtime_c::SYS_RUNTIME_BODY);
    }
    if slices.needs_sync {
        emit_from(crate::sync_runtime_c::SYNC_RUNTIME_BODY);
    }
    if slices.needs_eco {
        crate::ecosystem_runtime_c::emit_eco_extern_decls(out);
    }
    if slices.needs_rt {
        const RT_PROTOS: &[(&str, &str)] = &[
            ("ichor_rt_init_args", "void ichor_rt_init_args(int argc, char** argv)"),
            ("ichor_rt_alloc", "uint64_t ichor_rt_alloc(int64_t size)"),
            ("ichor_rt_realloc", "uint64_t ichor_rt_realloc(uint64_t ptr, int64_t new_size)"),
            ("ichor_rt_free", "void ichor_rt_free(uint64_t ptr)"),
            ("ichor_rt_read_u8", "int64_t ichor_rt_read_u8(uint64_t ptr, int64_t idx)"),
            ("ichor_rt_write_u8", "void ichor_rt_write_u8(uint64_t ptr, int64_t idx, int64_t val)"),
            ("ichor_rt_read_i64", "int64_t ichor_rt_read_i64(uint64_t ptr, int64_t idx)"),
            ("ichor_rt_write_i64", "void ichor_rt_write_i64(uint64_t ptr, int64_t idx, int64_t val)"),
            ("ichor_rt_read_u64", "uint64_t ichor_rt_read_u64(uint64_t ptr, int64_t idx)"),
            ("ichor_rt_write_u64", "void ichor_rt_write_u64(uint64_t ptr, int64_t idx, uint64_t val)"),
            ("ichor_rt_memcpy", "void ichor_rt_memcpy(uint64_t dst, uint64_t src, int64_t len)"),
            ("ichor_rt_memset", "void ichor_rt_memset(uint64_t dst, int64_t val, int64_t len)"),
            ("ichor_rt_argc", "int64_t ichor_rt_argc(void)"),
            ("ichor_rt_argv_ptr", "uint64_t ichor_rt_argv_ptr(int64_t idx)"),
            ("ichor_rt_argv_len", "int64_t ichor_rt_argv_len(int64_t idx)"),
            ("ichor_rt_last_errno", "int64_t ichor_rt_last_errno(void)"),
            ("ichor_rt_set_last_errno", "void ichor_rt_set_last_errno(int64_t err)"),
            ("ichor_rt_open", "int64_t ichor_rt_open(uint64_t path_ptr, int64_t path_len, int64_t flags, int64_t mode)"),
            ("ichor_rt_unlink", "int64_t ichor_rt_unlink(uint64_t path_ptr, int64_t path_len)"),
            ("ichor_rt_close", "int64_t ichor_rt_close(int64_t fd)"),
            ("ichor_rt_file_size", "int64_t ichor_rt_file_size(int64_t fd)"),
            ("ichor_rt_read", "int64_t ichor_rt_read(int64_t fd, uint64_t buf_ptr, int64_t len)"),
            ("ichor_rt_write", "int64_t ichor_rt_write(int64_t fd, uint64_t buf_ptr, int64_t len)"),
            ("ichor_rt_clock_monotonic", "int64_t ichor_rt_clock_monotonic(uint64_t secs_out, uint64_t nanos_out)"),
            ("ichor_rt_parse_f64", "int64_t ichor_rt_parse_f64(uint64_t ptr, int64_t len, uint64_t out_val)"),
            ("ichor_rt_dir_open", "uint64_t ichor_rt_dir_open(uint64_t path_ptr, int64_t path_len)"),
            ("ichor_rt_dir_next", "int64_t ichor_rt_dir_next(uint64_t dir_handle, uint64_t name_buf, int64_t name_cap, uint64_t type_out)"),
            ("ichor_rt_dir_close", "void ichor_rt_dir_close(uint64_t dir_handle)"),
            ("ichor_rt_is_dir", "int64_t ichor_rt_is_dir(uint64_t path_ptr, int64_t path_len)"),
            ("ichor_rt_is_symlink", "int64_t ichor_rt_is_symlink(uint64_t path_ptr, int64_t path_len)"),
            ("ichor_rt_isatty", "int64_t ichor_rt_isatty(int64_t fd)"),
            ("ichor_rt_memchr", "int64_t ichor_rt_memchr(uint64_t hay, int64_t hay_len, int64_t byte_val)"),
            ("ichor_rt_memrchr", "int64_t ichor_rt_memrchr(uint64_t hay, int64_t hay_len, int64_t byte_val)"),
            ("ichor_rt_memcmp", "int64_t ichor_rt_memcmp(uint64_t a, uint64_t b, int64_t len)"),
            ("ichor_rt_memmem", "int64_t ichor_rt_memmem(uint64_t hay, int64_t hay_len, uint64_t needle, int64_t needle_len)"),
            ("ichor_rt_memmem_ci", "int64_t ichor_rt_memmem_ci(uint64_t hay, int64_t hay_len, uint64_t needle_lower, int64_t needle_len)"),
            ("ichor_rt_count_byte", "int64_t ichor_rt_count_byte(uint64_t hay, int64_t hay_len, int64_t byte_val)"),
            ("ichor_rt_parallel_run", "int64_t ichor_rt_parallel_run(int64_t num_threads, uint64_t fn_ptr, uint64_t ctx_raw)"),
        ];
        for &(name, sig) in RT_PROTOS {
            if !mir_externs.contains(name) && seen.insert(sig.to_string()) {
                let _ = writeln!(out, "extern {};", sig);
            }
        }
    }
    if !seen.is_empty() {
        out.push('\n');
    }
}

fn emit_common_type_and_helper_defs(out: &mut String, mir: &MirProgram, struct_map: &HashMap<String, StructInfo>) {
    // Collect all array types used anywhere in the program so we can emit wrapper typedefs
    let mut array_typedefs: BTreeMap<String, (Type, usize)> = BTreeMap::new();
    for s in &mir.structs {
        for (_, fty) in &s.fields {
            collect_array_types(fty, &mut array_typedefs);
        }
    }
    for func in &mir.functions {
        collect_array_types(&func.return_type, &mut array_typedefs);
        for l in &func.locals {
            collect_array_types(&l.ty, &mut array_typedefs);
        }
    }

    // Forward declare structs
    for s in &mir.structs {
        let _ = writeln!(out, "typedef struct ichor_struct_{0} ichor_struct_{0};", s.name);
    }
    if !mir.structs.is_empty() {
        out.push('\n');
    }

    // Emit array wrapper typedefs (inner types first via simple topological depth sort)
    let mut arr_list: Vec<(String, Type, usize)> = array_typedefs
        .into_iter()
        .map(|(k, (t, n))| (k, t, n))
        .collect();
    arr_list.sort_by_key(|(_, t, _)| type_depth(t));
    for (cname, elem_ty, len) in &arr_list {
        let elem_c = c_type(elem_ty);
        let safe_len = (*len).max(1);
        let _ = writeln!(
            out,
            "typedef struct {{ {} data[{}]; }} {};",
            elem_c, safe_len, cname
        );
    }
    if !arr_list.is_empty() {
        out.push('\n');
    }

    // Define structs in topological order (value-embedded struct fields defined before containers)
    let ordered_structs = topo_sort_structs(&mir.structs, struct_map);
    for s in &ordered_structs {
        let sl = mir.layouts.get(&s.name);
        let is_packed = sl.map(|l| l.repr == ichor_ast::ReprKind::Packed).unwrap_or(false);
        let explicit_align = sl.and_then(|l| l.explicit_align);
        if is_packed {
            let _ = writeln!(out, "struct __attribute__((packed)) ichor_struct_{} {{", s.name);
        } else {
            let _ = writeln!(out, "struct ichor_struct_{} {{", s.name);
        }
        if let Some(layout) = sl {
            if layout.fields.is_empty() {
                if let Some(a) = explicit_align {
                    let _ = writeln!(out, "    _Alignas({}) uint8_t _empty;", a);
                } else {
                    out.push_str("    uint8_t _empty;\n");
                }
            } else {
                for (i, fl) in layout.fields.iter().enumerate() {
                    if i == 0 {
                        if let Some(a) = explicit_align {
                            let _ = writeln!(out, "    _Alignas({}) {} {};", a, c_type(&fl.ty), fl.name);
                            continue;
                        }
                    }
                    let _ = writeln!(out, "    {} {};", c_type(&fl.ty), fl.name);
                }
            }
        } else if s.fields.is_empty() {
            out.push_str("    uint8_t _empty;\n");
        } else {
            for (fname, fty) in &s.fields {
                let _ = writeln!(out, "    {} {};", c_type(fty), fname);
            }
        }
        out.push_str("};\n\n");
    }

    // Built-in print & assertion intrinsics
    out.push_str("static inline void ichor_print_i64(int64_t v) { printf(\"%lld\", (long long)v); }\n");
    out.push_str("static inline void ichor_println_i64(int64_t v) { printf(\"%lld\\n\", (long long)v); }\n");
    out.push_str("static inline void ichor_print_f64(double v) { printf(\"%.6f\", v); }\n");
    out.push_str("static inline void ichor_println_f64(double v) { printf(\"%.6f\\n\", v); }\n");
    out.push_str("static inline void ichor_print_f32(float v) { printf(\"%.6f\", (double)v); }\n");
    out.push_str("static inline void ichor_println_f32(float v) { printf(\"%.6f\\n\", (double)v); }\n");
    out.push_str("static inline void ichor_print_bool(bool v) { printf(\"%s\", v ? \"true\" : \"false\"); }\n");
    out.push_str("static inline void ichor_println_bool(bool v) { printf(\"%s\\n\", v ? \"true\" : \"false\"); }\n");
    out.push_str("static inline void ichor_assert(bool cond) { if (!cond) { fprintf(stderr, \"assertion failed\\n\"); exit(101); } }\n");
    out.push_str("static inline void ichor_assert_eq(int64_t a, int64_t b) { if (a != b) { fprintf(stderr, \"assertion failed: %lld != %lld\\n\", (long long)a, (long long)b); exit(101); } }\n");
    out.push_str("static inline void ichor_panic(void) { fprintf(stderr, \"explicit panic\\n\"); exit(101); }\n\n");
}

/// Generates a self-contained single-module C11 translation unit for hybrid per-module
/// incremental compilation. Shares the exact `ichor_fn_` symbol naming and SystemV ABI
/// with Cranelift-compiled `.o` modules, declaring cross-module functions from `external_fns`
/// as `extern` prototypes and emitting `int main(...)` only in the module defining `main`.
pub fn generate_module_c(
    mir: &MirProgram,
    external_fns: &[crate::cranelift_backend::ExternalFnSig],
    overflow_checks: bool,
) -> String {
    let slices = RuntimeSlices::from_mir_for_c(mir);
    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();
    let extern_names: HashSet<String> = mir.extern_fns.iter().map(|e| e.name.clone()).collect();
    let defined_names: HashSet<&str> = mir.functions.iter().map(|f| f.name.as_str()).collect();

    let mut fn_param_tys: HashMap<String, Vec<Type>> = HashMap::new();
    for ext in external_fns {
        if !ext.params.is_empty() {
            fn_param_tys.insert(ext.name.clone(), ext.params.clone());
        }
    }
    for func in &mir.functions {
        let ptys: Vec<Type> = func
            .params
            .iter()
            .map(|&pid| func.locals[pid].ty.clone())
            .collect();
        if !ptys.is_empty() {
            fn_param_tys.insert(func.name.clone(), ptys);
        }
    }

    let mut out = String::with_capacity(8192);
    out.push_str("#include <stdint.h>\n");
    out.push_str("#include <stdbool.h>\n");
    out.push_str("#include <stddef.h>\n");
    out.push_str("#include <stdio.h>\n");
    out.push_str("#include <stdlib.h>\n");
    out.push_str("#include <string.h>\n");
    out.push_str("#include <math.h>\n\n");
    out.push_str("typedef struct { void* ptr; int64_t len; } ichor_slice_t;\n");
    out.push_str("#define ICHOR_RT_API static inline\n");
    out.push_str(crate::std_runtime_c::STD_STR_TYPEDEF_AND_HELPERS);
    out.push('\n');

    // Collect any extra array typedefs referenced only in external function signatures
    let mut extra_array_typedefs: BTreeMap<String, (Type, usize)> = BTreeMap::new();
    let mut local_array_typedefs: BTreeMap<String, (Type, usize)> = BTreeMap::new();
    for s in &mir.structs {
        for (_, fty) in &s.fields {
            collect_array_types(fty, &mut local_array_typedefs);
        }
    }
    for func in &mir.functions {
        collect_array_types(&func.return_type, &mut local_array_typedefs);
        for l in &func.locals {
            collect_array_types(&l.ty, &mut local_array_typedefs);
        }
    }
    for ext in external_fns {
        collect_array_types(&ext.return_type, &mut extra_array_typedefs);
        for p in &ext.params {
            collect_array_types(p, &mut extra_array_typedefs);
        }
    }

    emit_common_type_and_helper_defs(&mut out, mir, &struct_map);

    let mut extra_arr_list: Vec<(String, Type, usize)> = extra_array_typedefs
        .into_iter()
        .filter(|(k, _)| !local_array_typedefs.contains_key(k))
        .map(|(k, (t, n))| (k, t, n))
        .collect();
    extra_arr_list.sort_by_key(|(_, t, _)| type_depth(t));
    for (cname, elem_ty, len) in &extra_arr_list {
        let elem_c = c_type(elem_ty);
        let safe_len = (*len).max(1);
        let _ = writeln!(
            out,
            "typedef struct {{ {} data[{}]; }} {};",
            elem_c, safe_len, cname
        );
    }
    if !extra_arr_list.is_empty() {
        out.push('\n');
    }

    emit_runtime_extern_decls(slices, &mut out, &extern_names);

    emit_extern_fn_decls(&mut out, &mir.extern_fns, false);

    // Extern declarations for cross-module Ichor functions defined in other `.o` files
    let mut emitted_ext_fns: HashSet<&str> = HashSet::new();
    for ext in external_fns {
        if defined_names.contains(ext.name.as_str()) || !emitted_ext_fns.insert(ext.name.as_str()) {
            continue;
        }
        let ret = if ext.return_type == Type::Unit {
            "void".to_string()
        } else {
            c_type(&ext.return_type)
        };
        let params = if ext.params.is_empty() {
            "void".to_string()
        } else {
            ext.params
                .iter()
                .map(c_param_type)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(out, "extern {} ichor_fn_{}({});", ret, ext.name, params);
    }
    if !emitted_ext_fns.is_empty() {
        out.push('\n');
    }

    // Forward declarations for local functions
    for func in &mir.functions {
        emit_fn_sig(&mut out, func);
        out.push_str(";\n");
    }
    if !mir.functions.is_empty() {
        out.push('\n');
    }

    // Local function bodies
    for func in &mir.functions {
        emit_fn_body(
            &mut out,
            func,
            &struct_map,
            &extern_names,
            &fn_param_tys,
            overflow_checks,
        );
    }

    // Emit C `main` entry point only in the module that defines `main`
    if let Some(main_fn) = mir.functions.iter().find(|f| f.name == "main") {
        if slices.needs_rt {
            out.push_str("int main(int argc, char** argv) {\n");
            out.push_str("    ichor_rt_init_args(argc, argv);\n");
        } else {
            out.push_str("int main(void) {\n");
        }
        match main_fn.return_type {
            Type::Unit => {
                out.push_str("    ichor_fn_main();\n    return 0;\n");
            }
            _ => {
                out.push_str("    return (int)ichor_fn_main();\n");
            }
        }
        out.push_str("}\n");
    }

    out
}

/// Compiles a single module's MIR to an ELF `.o` object file via C11 generation and `cc -c`,
/// compatible with Cranelift-compiled `.o` files under the SystemV ABI and `ichor_fn_` naming.
pub fn compile_module_to_object_via_c(
    mir: &MirProgram,
    external_fns: &[crate::cranelift_backend::ExternalFnSig],
    opt_level: u8,
    overflow_checks: bool,
    target: &TargetConfig,
) -> Result<Vec<u8>, Diagnostic> {
    let slices = RuntimeSlices::from_mir_for_c(mir);
    let c_src = generate_module_c(mir, external_fns, overflow_checks);
    let compiler = crate::linker::find_c_driver();
    let opt_flag = match opt_level {
        0 => "-O0",
        1 => "-O1",
        2 => "-O2",
        _ => "-O3",
    };

    let mut temp_guard = crate::cgu::TempFileGuard::new();
    let base = std::env::temp_dir().join("ichor_hybrid_mod");
    let c_path = temp_guard.track(crate::cgu::unique_temp_path(&base, "mod.c"));
    let o_path = temp_guard.track(crate::cgu::unique_temp_path(&base, "mod.o"));

    std::fs::write(&c_path, &c_src).map_err(|e| {
        Diagnostic::error(
            "E0440",
            format!("failed to write temporary module C file: {}", e),
            Span::dummy(),
        )
    })?;

    let mut compile_cmd = Command::new(compiler);
    compile_cmd
        .arg("-std=c11")
        .arg("-fwrapv")
        .arg("-fPIC")
        .arg(opt_flag);
    if let Some(cpu) = &target.target_cpu {
        compile_cmd.arg(crate::host_target_cpu_flag(cpu));
    }
    for feat in &target.target_features {
        if let Ok((enabled, _, clang_name)) = parse_target_feature(feat) {
            if !clang_name.is_empty() {
                if enabled {
                    compile_cmd.arg(format!("-m{}", clang_name));
                } else {
                    compile_cmd.arg(format!("-mno-{}", clang_name));
                }
            }
        }
    }
    if target.fast_math {
        compile_cmd.arg("-ffast-math");
    } else {
        compile_cmd.arg("-ffp-contract=off");
    }
    if slices.needs_sync {
        compile_cmd.arg("-pthread");
    }

    let compile_status = compile_cmd
        .arg("-c")
        .arg("-o")
        .arg(&o_path)
        .arg(&c_path)
        .output();

    match compile_status {
        Ok(out) if out.status.success() => std::fs::read(&o_path).map_err(|e| {
            Diagnostic::error(
                "E0440",
                format!("failed to read compiled module object file: {}", e),
                Span::dummy(),
            )
        }),
        Ok(out) => Err(Diagnostic::error(
            "E0441",
            format!(
                "module C object compilation failed ({}): {}",
                compiler,
                String::from_utf8_lossy(&out.stderr)
            ),
            Span::dummy(),
        )),
        Err(e) => Err(Diagnostic::error(
            "E0442",
            format!("failed to invoke C compiler `{}`: {}", compiler, e),
            Span::dummy(),
        )),
    }
}

/// Generates a shared C11 header and `M` parallel CGU `.c` translation units (splitting out the
/// 5 C runtime sources to be linked from the precompiled cached C runtime object).
pub fn generate_c_cgus(
    mir: &MirProgram,
    overflow_checks: bool,
    codegen_units: Option<usize>,
    header_name: &str,
) -> CCguOutput {
    generate_c_cgus_with_opt(mir, overflow_checks, codegen_units, header_name, false)
}

/// Generates a shared C11 header and `M` parallel CGU `.c` translation units.
/// When `inline_small_in_header` is true (release builds with multiple CGUs), small non-recursive,
/// non-address-taken helper functions are emitted as `static inline` in `common_header` so the
/// C compiler can inline hot leaf/helper calls across CGU boundaries.
pub fn generate_c_cgus_with_opt(
    mir: &MirProgram,
    overflow_checks: bool,
    codegen_units: Option<usize>,
    header_name: &str,
    inline_small_in_header: bool,
) -> CCguOutput {
    let slices = RuntimeSlices::from_mir_for_c(mir);
    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();
    let extern_names: HashSet<String> = mir.extern_fns.iter().map(|e| e.name.clone()).collect();
    let mut fn_param_tys: HashMap<String, Vec<Type>> = HashMap::new();
    for func in &mir.functions {
        let ptys: Vec<Type> = func
            .params
            .iter()
            .map(|&pid| func.locals[pid].ty.clone())
            .collect();
        if !ptys.is_empty() {
            fn_param_tys.insert(func.name.clone(), ptys);
        }
    }

    // Build common header shared by all C CGUs
    let mut hdr = String::with_capacity(8192);
    hdr.push_str("#ifndef ICHOR_COMMON_H\n#define ICHOR_COMMON_H\n");
    hdr.push_str("#include <stdint.h>\n");
    hdr.push_str("#include <stdbool.h>\n");
    hdr.push_str("#include <stddef.h>\n");
    hdr.push_str("#include <stdio.h>\n");
    hdr.push_str("#include <stdlib.h>\n");
    hdr.push_str("#include <string.h>\n");
    hdr.push_str("#include <math.h>\n\n");
    hdr.push_str("typedef struct { void* ptr; int64_t len; } ichor_slice_t;\n");
    hdr.push_str("#define ICHOR_RT_API static inline\n");
    hdr.push_str(crate::std_runtime_c::STD_STR_TYPEDEF_AND_HELPERS);
    hdr.push('\n');

    emit_common_type_and_helper_defs(&mut hdr, mir, &struct_map);

    // Emit extern prototypes for any active C runtime slices (compiled in cached runtime `.o`)
    emit_runtime_extern_decls(slices, &mut hdr, &extern_names);

    // Emit `extern` declarations for module statics (actual definitions live only in CGU 0)
    for st in &mir.statics {
        let qual = if st.mutable { "" } else { "const " };
        let _ = writeln!(hdr, "extern {}{} ichor_static_{};", qual, c_type(&st.ty), st.name);
    }
    if !mir.statics.is_empty() {
        hdr.push('\n');
    }

    // Emit extern FFI declarations (including `ichor_rt_*` since RT_BRIDGE_C is in the cached runtime)
    emit_extern_fn_decls(&mut hdr, &mir.extern_fns, false);

    let partitions = crate::cgu::partition_functions(&mir.functions, codegen_units);

    // Collect functions whose address is taken or used by trampolines so they keep external linkage.
    let mut non_inline_fns: HashSet<String> = HashSet::new();
    if inline_small_in_header && partitions.len() > 1 {
        for func in &mir.functions {
            for bb in &func.blocks {
                for stmt in &bb.stmts {
                    match stmt {
                        MirStmt::Assign(_, rval) => match rval {
                            Rvalue::Use(Operand::FnAddr(n))
                            | Rvalue::Unary(_, Operand::FnAddr(n))
                            | Rvalue::Cast(Operand::FnAddr(n), _) => {
                                non_inline_fns.insert(n.clone());
                            }
                            Rvalue::Binary(_, l, r) => {
                                if let Operand::FnAddr(n) = l {
                                    non_inline_fns.insert(n.clone());
                                }
                                if let Operand::FnAddr(n) = r {
                                    non_inline_fns.insert(n.clone());
                                }
                            }
                            Rvalue::StructInit { fields, .. } => {
                                for (_, f) in fields {
                                    if let Operand::FnAddr(n) = f {
                                        non_inline_fns.insert(n.clone());
                                    }
                                }
                            }
                            Rvalue::ArrayInit { elems, .. } => {
                                for e in elems {
                                    if let Operand::FnAddr(n) = e {
                                        non_inline_fns.insert(n.clone());
                                    }
                                }
                            }
                            Rvalue::ArrayRepeat { value: Operand::FnAddr(n), .. }
                            | Rvalue::BoxNew { value: Operand::FnAddr(n), .. } => {
                                non_inline_fns.insert(n.clone());
                            }
                            _ => {}
                        },
                        MirStmt::Call { callee, args, .. } => {
                            if let Some(w) = callee
                                .strip_prefix("sync_scope_spawn_typed::")
                                .or_else(|| callee.strip_prefix("sync_detached_spawn_typed::"))
                            {
                                non_inline_fns.insert(w.to_string());
                            }
                            if let Some(w) = callee
                                .strip_prefix("__ichor_fn_addr___poll_")
                                .or_else(|| callee.strip_prefix("sync_scope_spawn_async::"))
                                .or_else(|| callee.strip_prefix("sync_detached_spawn_async::"))
                            {
                                non_inline_fns.insert(format!("__poll_{}", w));
                            }
                            for arg in args {
                                if let Operand::FnAddr(n) = arg {
                                    non_inline_fns.insert(n.clone());
                                }
                            }
                        }
                        MirStmt::CallIndirect { callee, args, .. } => {
                            if let Operand::FnAddr(n) = callee {
                                non_inline_fns.insert(n.clone());
                            }
                            for arg in args {
                                if let Operand::FnAddr(n) = arg {
                                    non_inline_fns.insert(n.clone());
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    let mut header_inline_indices: HashSet<usize> = HashSet::new();
    if inline_small_in_header && partitions.len() > 1 {
        for (idx, func) in mir.functions.iter().enumerate() {
            if func.name == "main"
                || func.multiversion.is_some()
                || func.name.starts_with("__poll_")
                || extern_names.contains(&func.name)
                || non_inline_fns.contains(&func.name)
                || func.blocks.is_empty()
                || func.blocks.len() > 8
            {
                continue;
            }
            let total_stmts: usize = func.blocks.iter().map(|b| b.stmts.len()).sum();
            if total_stmts > 40 {
                continue;
            }
            let self_recursive = func.blocks.iter().any(|bb| {
                bb.stmts.iter().any(|s| {
                    matches!(s, MirStmt::Call { callee, .. } if callee == &func.name)
                })
            });
            if !self_recursive {
                header_inline_indices.insert(idx);
            }
        }
    }

    // Forward declare all user functions
    for (idx, func) in mir.functions.iter().enumerate() {
        if header_inline_indices.contains(&idx) {
            hdr.push_str("static inline ");
        }
        emit_fn_sig(&mut hdr, func);
        hdr.push_str(";\n");
    }
    hdr.push('\n');

    // Emit typed pthread trampolines in the shared header (before static inline helpers that may reference them)
    let mut emitted_tramps: HashSet<String> = HashSet::new();
    let mut emitted_poll_tramps: HashSet<String> = HashSet::new();
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    let worker = callee
                        .strip_prefix("sync_scope_spawn_typed::")
                        .or_else(|| callee.strip_prefix("sync_detached_spawn_typed::"));
                    if let Some(wname) = worker {
                        if emitted_tramps.insert(wname.to_string()) {
                            if let Some(ptys) = fn_param_tys.get(wname) {
                                if ptys.len() == 1 {
                                    let cty = c_type(&ptys[0]);
                                    let _ = writeln!(
                                        hdr,
                                        "static __attribute__((unused)) void* __ichor_tramp_{}(void* __raw) {{",
                                        wname
                                    );
                                    let _ = writeln!(hdr, "    {} __val = *({}*)__raw;", cty, cty);
                                    hdr.push_str("    free(__raw);\n");
                                    let _ = writeln!(hdr, "    ichor_fn_{}(__val);", wname);
                                    hdr.push_str("    return NULL;\n}\n\n");
                                } else if ptys.len() > 1 {
                                    let _ = writeln!(hdr, "typedef struct {{");
                                    for (idx, pty) in ptys.iter().enumerate() {
                                        let _ = writeln!(hdr, "    {} f{};", c_type(pty), idx);
                                    }
                                    let _ = writeln!(hdr, "}} __ichor_tramp_args_{};", wname);
                                    let _ = writeln!(
                                        hdr,
                                        "static __attribute__((unused)) void* __ichor_tramp_{}(void* __raw) {{",
                                        wname
                                    );
                                    let _ = writeln!(
                                        hdr,
                                        "    __ichor_tramp_args_{} __args = *(__ichor_tramp_args_{}*)__raw;",
                                        wname, wname
                                    );
                                    hdr.push_str("    free(__raw);\n");
                                    let arg_list = (0..ptys.len())
                                        .map(|idx| format!("__args.f{}", idx))
                                        .collect::<Vec<_>>()
                                        .join(", ");
                                    let _ = writeln!(hdr, "    ichor_fn_{}({});", wname, arg_list);
                                    hdr.push_str("    return NULL;\n}\n\n");
                                }
                            }
                        }
                    }
                    let poll_worker = callee
                        .strip_prefix("__ichor_fn_addr___poll_")
                        .or_else(|| callee.strip_prefix("sync_scope_spawn_async::"))
                        .or_else(|| callee.strip_prefix("sync_detached_spawn_async::"));
                    if let Some(wname) = poll_worker {
                        if emitted_poll_tramps.insert(wname.to_string()) {
                            let async_frame_name = format!("__AsyncFrame_{}", wname);
                            let frame_ctype = if mir.structs.iter().any(|s| s.name == async_frame_name) {
                                format!("ichor_struct_{}", async_frame_name)
                            } else {
                                format!("ichor_struct_{}", wname)
                            };
                            let _ = writeln!(
                                hdr,
                                "static __attribute__((unused)) int64_t __ichor_poll_tramp_{}(uint64_t __frame_ptr, uint64_t __waker) {{",
                                wname
                            );
                            let _ = writeln!(
                                hdr,
                                "    return ichor_fn___poll_{}(({}*)(uintptr_t)__frame_ptr, __waker);",
                                wname, frame_ctype
                            );
                            hdr.push_str("}\n\n");
                        }
                    }
                }
            }
        }
    }
    // Emit definitions of small cross-CGU `static inline` helpers after trampolines so
    // helpers that reference `__ichor_tramp_*` or `__ichor_poll_tramp_*` compile cleanly.
    if !header_inline_indices.is_empty() {
        for (idx, func) in mir.functions.iter().enumerate() {
            if header_inline_indices.contains(&idx) {
                hdr.push_str("static inline ");
                emit_fn_body(
                    &mut hdr,
                    func,
                    &struct_map,
                    &extern_names,
                    &fn_param_tys,
                    overflow_checks,
                );
            }
        }
    }
    hdr.push_str("#endif /* ICHOR_COMMON_H */\n");

    let header_inline_ref = &header_inline_indices;
    let emit_cgu = |cgu_idx: usize, fn_indices: &[usize]| -> String {
        let mut out = String::with_capacity(4096);
        let _ = writeln!(out, "#include \"{}\"\n", header_name);

        // Define module-level statics only in CGU 0 (with external linkage)
        if cgu_idx == 0 && !mir.statics.is_empty() {
            for st in &mir.statics {
                let qual = if st.mutable { "" } else { "const " };
                let init_str = match st.ty {
                    Type::Bool => {
                        if st.init_bool {
                            "true".to_string()
                        } else {
                            "false".to_string()
                        }
                    }
                    Type::F32 => format!("((float){:.9e})", st.init_float as f32),
                    Type::F64 => format!("{:.17e}", st.init_float),
                    _ => format!("{}", st.init_int),
                };
                let _ = writeln!(
                    out,
                    "{}{} ichor_static_{} = {};",
                    qual,
                    c_type(&st.ty),
                    st.name,
                    init_str
                );
            }
            out.push('\n');
        }

        // Emit function bodies for this CGU (skipping small helpers already emitted `static inline` in common.h)
        for &idx in fn_indices {
            if header_inline_ref.contains(&idx) {
                continue;
            }
            emit_fn_body(
                &mut out,
                &mir.functions[idx],
                &struct_map,
                &extern_names,
                &fn_param_tys,
                overflow_checks,
            );
        }

        // Emit C main entry point only in CGU 0
        if cgu_idx == 0 {
            if let Some(main_fn) = mir.functions.iter().find(|f| f.name == "main") {
                if slices.needs_rt {
                    out.push_str("int main(int argc, char** argv) {\n");
                    out.push_str("    ichor_rt_init_args(argc, argv);\n");
                } else {
                    out.push_str("int main(void) {\n");
                }
                match main_fn.return_type {
                    Type::Unit => {
                        out.push_str("    ichor_fn_main();\n    return 0;\n");
                    }
                    _ => {
                        out.push_str("    return (int)ichor_fn_main();\n");
                    }
                }
                out.push_str("}\n");
            }
        }

        out
    };

    let cgu_sources = if partitions.len() <= 1 {
        vec![emit_cgu(0, &partitions[0])]
    } else {
        let struct_map_ref = &struct_map;
        let extern_names_ref = &extern_names;
        let fn_param_tys_ref = &fn_param_tys;
        std::thread::scope(|s| {
            let handles: Vec<_> = partitions
                .iter()
                .enumerate()
                .map(|(cgu_idx, fn_indices)| {
                    s.spawn(move || {
                        let _ = (struct_map_ref, extern_names_ref, fn_param_tys_ref);
                        emit_cgu(cgu_idx, fn_indices)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("C CGU codegen thread panicked"))
                .collect()
        })
    };

    CCguOutput {
        common_header: hdr,
        cgu_sources,
    }
}

/// Generates strict, zero-cost C11 source code from Ichor MIR.
pub fn generate_c(mir: &MirProgram) -> String {
    generate_c_with_options(mir, false)
}

/// Generates strict C11 source code from Ichor MIR, optionally emitting
/// overflow-checked integer arithmetic traps.
pub fn generate_c_with_options(mir: &MirProgram, overflow_checks: bool) -> String {
    let needs_sys = program_uses_sys_intrinsics(mir);
    let needs_sync = program_uses_sync_intrinsics(mir);
    let needs_rt = program_uses_rt_bridge(mir) || program_uses_mem_intrinsics(mir) || needs_sys;
    let needs_eco = program_uses_eco_intrinsics(mir);
    let mut out = String::with_capacity(
        if needs_sys || needs_sync || needs_eco || needs_rt {
            32768
        } else {
            8192
        },
    );
    if needs_sys {
        out.push_str(crate::sys_runtime_c::SYS_RUNTIME_HEADERS);
    } else if needs_sync {
        out.push_str(crate::sync_runtime_c::SYNC_RUNTIME_HEADERS);
    } else if needs_rt {
        out.push_str("#if !defined(_POSIX_C_SOURCE) && !defined(_GNU_SOURCE)\n#define _POSIX_C_SOURCE 200809L\n#endif\n");
    }
    out.push_str("#include <stdint.h>\n");
    out.push_str("#include <stdbool.h>\n");
    out.push_str("#include <stdio.h>\n");
    out.push_str("#include <stdlib.h>\n");
    out.push_str("#include <string.h>\n");
    out.push_str("#include <math.h>\n\n");
    out.push_str("typedef struct { void* ptr; int64_t len; } ichor_slice_t;\n");
    out.push_str("#define ICHOR_RT_API static inline\n");
    out.push_str(crate::std_runtime_c::STD_STR_TYPEDEF_AND_HELPERS);
    out.push('\n');

    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();

    // Collect all array types used anywhere in the program so we can emit wrapper typedefs
    let mut array_typedefs: BTreeMap<String, (Type, usize)> = BTreeMap::new();
    for s in &mir.structs {
        for (_, fty) in &s.fields {
            collect_array_types(fty, &mut array_typedefs);
        }
    }
    for func in &mir.functions {
        collect_array_types(&func.return_type, &mut array_typedefs);
        for l in &func.locals {
            collect_array_types(&l.ty, &mut array_typedefs);
        }
    }

    // Forward declare structs
    for s in &mir.structs {
        let _ = writeln!(out, "typedef struct ichor_struct_{0} ichor_struct_{0};", s.name);
    }
    if !mir.structs.is_empty() {
        out.push('\n');
    }

    // Emit array wrapper typedefs (inner types first via simple topological depth sort)
    let mut arr_list: Vec<(String, Type, usize)> = array_typedefs
        .into_iter()
        .map(|(k, (t, n))| (k, t, n))
        .collect();
    arr_list.sort_by_key(|(_, t, _)| type_depth(t));
    for (cname, elem_ty, len) in &arr_list {
        let elem_c = c_type(elem_ty);
        let safe_len = (*len).max(1);
        let _ = writeln!(
            out,
            "typedef struct {{ {} data[{}]; }} {};",
            elem_c, safe_len, cname
        );
    }
    if !arr_list.is_empty() {
        out.push('\n');
    }

    // Define structs in topological order (value-embedded struct fields defined before containers)
    let ordered_structs = topo_sort_structs(&mir.structs, &struct_map);
    for s in &ordered_structs {
        let sl = mir.layouts.get(&s.name);
        let is_packed = sl.map(|l| l.repr == ichor_ast::ReprKind::Packed).unwrap_or(false);
        let explicit_align = sl.and_then(|l| l.explicit_align);
        if is_packed {
            let _ = writeln!(out, "struct __attribute__((packed)) ichor_struct_{} {{", s.name);
        } else {
            let _ = writeln!(out, "struct ichor_struct_{} {{", s.name);
        }
        if let Some(layout) = sl {
            if layout.fields.is_empty() {
                if let Some(a) = explicit_align {
                    let _ = writeln!(out, "    _Alignas({}) uint8_t _empty;", a);
                } else {
                    out.push_str("    uint8_t _empty;\n");
                }
            } else {
                for (i, fl) in layout.fields.iter().enumerate() {
                    if i == 0 {
                        if let Some(a) = explicit_align {
                            let _ = writeln!(out, "    _Alignas({}) {} {};", a, c_type(&fl.ty), fl.name);
                            continue;
                        }
                    }
                    let _ = writeln!(out, "    {} {};", c_type(&fl.ty), fl.name);
                }
            }
        } else if s.fields.is_empty() {
            out.push_str("    uint8_t _empty;\n");
        } else {
            for (fname, fty) in &s.fields {
                let _ = writeln!(out, "    {} {};", c_type(fty), fname);
            }
        }
        out.push_str("};\n\n");
    }

    // Built-in print intrinsics
    out.push_str("static inline void ichor_print_i64(int64_t v) { printf(\"%lld\", (long long)v); }\n");
    out.push_str("static inline void ichor_println_i64(int64_t v) { printf(\"%lld\\n\", (long long)v); }\n");
    out.push_str("static inline void ichor_print_f64(double v) { printf(\"%.6f\", v); }\n");
    out.push_str("static inline void ichor_println_f64(double v) { printf(\"%.6f\\n\", v); }\n");
    out.push_str("static inline void ichor_print_f32(float v) { printf(\"%.6f\", (double)v); }\n");
    out.push_str("static inline void ichor_println_f32(float v) { printf(\"%.6f\\n\", (double)v); }\n");
    out.push_str("static inline void ichor_print_bool(bool v) { printf(\"%s\", v ? \"true\" : \"false\"); }\n");
    out.push_str("static inline void ichor_println_bool(bool v) { printf(\"%s\\n\", v ? \"true\" : \"false\"); }\n");
    out.push_str("static inline void ichor_assert(bool cond) { if (!cond) { fprintf(stderr, \"assertion failed\\n\"); exit(101); } }\n");
    out.push_str("static inline void ichor_assert_eq(int64_t a, int64_t b) { if (a != b) { fprintf(stderr, \"assertion failed: %lld != %lld\\n\", (long long)a, (long long)b); exit(101); } }\n");
    out.push_str("static inline void ichor_panic(void) { fprintf(stderr, \"explicit panic\\n\"); exit(101); }\n\n");
    if needs_rt {
        out.push_str(crate::rt_bridge_c::RT_BRIDGE_C);
        out.push('\n');
    }
    if needs_sys {
        out.push_str(crate::sys_runtime_c::SYS_RUNTIME_BODY);
        out.push('\n');
    }
    if needs_sync {
        out.push_str(crate::sync_runtime_c::SYNC_RUNTIME_BODY);
        out.push('\n');
    }
    if needs_eco {
        crate::ecosystem_runtime_c::emit_eco_extern_decls(&mut out);
    }

    // Emit static globals
    for st in &mir.statics {
        let qual = if st.mutable { "" } else { "const " };
        let init_str = match st.ty {
            Type::Bool => if st.init_bool { "true".to_string() } else { "false".to_string() },
            Type::F32 => format!("((float){:.9e})", st.init_float as f32),
            Type::F64 => format!("{:.17e}", st.init_float),
            _ => format!("{}", st.init_int),
        };
        let _ = writeln!(
            out,
            "static {}{} ichor_static_{} = {};",
            qual,
            c_type(&st.ty),
            st.name,
            init_str
        );
    }
    if !mir.statics.is_empty() {
        out.push('\n');
    }

    // Emit extern FFI declarations
    let extern_names: std::collections::HashSet<String> =
        mir.extern_fns.iter().map(|e| e.name.clone()).collect();
    emit_extern_fn_decls(&mut out, &mir.extern_fns, needs_rt);

    // Forward declare all user functions
    for func in &mir.functions {
        emit_fn_sig(&mut out, func);
        out.push_str(";\n");
    }
    out.push('\n');

    // Emit typed pthread trampolines for `spawn_scoped` and `spawn_detached`
    let mut fn_param_tys: HashMap<String, Vec<Type>> = HashMap::new();
    for func in &mir.functions {
        let ptys: Vec<Type> = func
            .params
            .iter()
            .map(|&pid| func.locals[pid].ty.clone())
            .collect();
        if !ptys.is_empty() {
            fn_param_tys.insert(func.name.clone(), ptys);
        }
    }
    let mut emitted_tramps = std::collections::HashSet::new();
    let mut emitted_poll_tramps = std::collections::HashSet::new();
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    let worker = callee
                        .strip_prefix("sync_scope_spawn_typed::")
                        .or_else(|| callee.strip_prefix("sync_detached_spawn_typed::"));
                    if let Some(wname) = worker {
                        if emitted_tramps.insert(wname.to_string()) {
                            if let Some(ptys) = fn_param_tys.get(wname) {
                                if ptys.len() == 1 {
                                    let cty = c_type(&ptys[0]);
                                    let _ = writeln!(
                                        out,
                                        "static void* __ichor_tramp_{}(void* __raw) {{",
                                        wname
                                    );
                                    let _ = writeln!(out, "    {} __val = *({}*)__raw;", cty, cty);
                                    out.push_str("    free(__raw);\n");
                                    let _ = writeln!(out, "    ichor_fn_{}(__val);", wname);
                                    out.push_str("    return NULL;\n}\n\n");
                                } else if ptys.len() > 1 {
                                    let _ = writeln!(out, "typedef struct {{");
                                    for (idx, pty) in ptys.iter().enumerate() {
                                        let _ = writeln!(out, "    {} f{};", c_type(pty), idx);
                                    }
                                    let _ = writeln!(out, "}} __ichor_tramp_args_{};", wname);
                                    let _ = writeln!(
                                        out,
                                        "static void* __ichor_tramp_{}(void* __raw) {{",
                                        wname
                                    );
                                    let _ = writeln!(
                                        out,
                                        "    __ichor_tramp_args_{} __args = *(__ichor_tramp_args_{}*)__raw;",
                                        wname, wname
                                    );
                                    out.push_str("    free(__raw);\n");
                                    let arg_list = (0..ptys.len())
                                        .map(|idx| format!("__args.f{}", idx))
                                        .collect::<Vec<_>>()
                                        .join(", ");
                                    let _ = writeln!(out, "    ichor_fn_{}({});", wname, arg_list);
                                    out.push_str("    return NULL;\n}\n\n");
                                }
                            }
                        }
                    }
                    let poll_worker = callee
                        .strip_prefix("__ichor_fn_addr___poll_")
                        .or_else(|| callee.strip_prefix("sync_scope_spawn_async::"))
                        .or_else(|| callee.strip_prefix("sync_detached_spawn_async::"));
                    if let Some(wname) = poll_worker {
                        if emitted_poll_tramps.insert(wname.to_string()) {
                            let async_frame_name = format!("__AsyncFrame_{}", wname);
                            let frame_ctype = if mir.structs.iter().any(|s| s.name == async_frame_name) {
                                format!("ichor_struct_{}", async_frame_name)
                            } else {
                                format!("ichor_struct_{}", wname)
                            };
                            let _ = writeln!(
                                out,
                                "static int64_t __ichor_poll_tramp_{}(uint64_t __frame_ptr, uint64_t __waker) {{",
                                wname
                            );
                            let _ = writeln!(
                                out,
                                "    return ichor_fn___poll_{}(({}*)(uintptr_t)__frame_ptr, __waker);",
                                wname, frame_ctype
                            );
                            out.push_str("}\n\n");
                        }
                    }
                }
            }
        }
    }

    // Emit function bodies
    for func in &mir.functions {
        emit_fn_body(
            &mut out,
            func,
            &struct_map,
            &extern_names,
            &fn_param_tys,
            overflow_checks,
        );
    }

    // Emit C main entry point calling ichor_fn_main
    if let Some(main_fn) = mir.functions.iter().find(|f| f.name == "main") {
        if needs_rt {
            out.push_str("int main(int argc, char** argv) {\n");
            out.push_str("    ichor_rt_init_args(argc, argv);\n");
        } else {
            out.push_str("int main(void) {\n");
        }
        match main_fn.return_type {
            Type::Unit => {
                out.push_str("    ichor_fn_main();\n    return 0;\n");
            }
            _ => {
                out.push_str("    return (int)ichor_fn_main();\n");
            }
        }
        out.push_str("}\n");
    }

    out
}

fn topo_sort_structs(
    structs: &[StructInfo],
    struct_map: &HashMap<String, StructInfo>,
) -> Vec<StructInfo> {
    let mut visited = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(structs.len());

    fn visit_ty(
        ty: &Type,
        struct_map: &HashMap<String, StructInfo>,
        visited: &mut std::collections::HashSet<String>,
        out: &mut Vec<StructInfo>,
    ) {
        match ty {
            Type::Struct(name) => visit_struct(name, struct_map, visited, out),
            Type::Array { elem, .. } => visit_ty(elem, struct_map, visited, out),
            // Pointers (Ref / Box) only need the forward declaration
            _ => {}
        }
    }

    fn visit_struct(
        name: &str,
        struct_map: &HashMap<String, StructInfo>,
        visited: &mut std::collections::HashSet<String>,
        out: &mut Vec<StructInfo>,
    ) {
        if !visited.insert(name.to_string()) {
            return;
        }
        if let Some(info) = struct_map.get(name) {
            for (_, fty) in &info.fields {
                visit_ty(fty, struct_map, visited, out);
            }
            out.push(info.clone());
        }
    }

    for s in structs {
        visit_struct(&s.name, struct_map, &mut visited, &mut out);
    }
    out
}

fn type_depth(ty: &Type) -> usize {
    match ty {
        Type::Array { elem, .. } => 1 + type_depth(elem),
        Type::Box(inner) | Type::Ref { inner, .. } | Type::RawPtr { inner, .. } => {
            1 + type_depth(inner)
        }
        _ => 0,
    }
}

fn collect_array_types(ty: &Type, out: &mut BTreeMap<String, (Type, usize)>) {
    match ty {
        Type::Array { elem, len } => {
            collect_array_types(elem, out);
            let name = array_typedef_name(elem, *len);
            out.entry(name).or_insert_with(|| ((**elem).clone(), *len));
        }
        Type::Simd { elem, lanes } => {
            collect_array_types(elem, out);
            let name = array_typedef_name(elem, *lanes);
            out.entry(name).or_insert_with(|| ((**elem).clone(), *lanes));
        }
        Type::Box(inner) | Type::Ref { inner, .. } | Type::RawPtr { inner, .. } => {
            collect_array_types(inner, out)
        }
        _ => {}
    }
}

fn mangle_type(ty: &Type) -> String {
    match ty {
        Type::I8 => "i8".into(),
        Type::U8 => "u8".into(),
        Type::I16 => "i16".into(),
        Type::U16 => "u16".into(),
        Type::I32 => "i32".into(),
        Type::U32 => "u32".into(),
        Type::I64 => "i64".into(),
        Type::U64 => "u64".into(),
        Type::F32 => "f32".into(),
        Type::F64 => "f64".into(),
        Type::Bool => "bool".into(),
        Type::Char => "char".into(),
        Type::Str => "str".into(),
        Type::Unit | Type::Never | Type::Error => "unit".into(),
        Type::Struct(s) => format!("S_{}", s),
        Type::Enum(e) => format!("E_{}", e),
        Type::Generic { name, .. } => format!("G_{}", name),
        Type::Tuple(elems) => format!("T_{}", elems.len()),
        Type::Slice(inner) => format!("SL_{}", mangle_type(inner)),
        Type::FnPtr { .. } | Type::Closure { .. } => "fnptr".into(),
        Type::TypeParam(p) => format!("TP_{}", p),
        Type::Ref { mutable: false, inner } => format!("R_{}", mangle_type(inner)),
        Type::Ref { mutable: true, inner } => format!("RM_{}", mangle_type(inner)),
        Type::RawPtr { mutable: false, inner } => format!("P_{}", mangle_type(inner)),
        Type::RawPtr { mutable: true, inner } => format!("PM_{}", mangle_type(inner)),
        Type::Box(inner) => format!("B_{}", mangle_type(inner)),
        Type::Array { elem, len } => format!("A_{}_{}", mangle_type(elem), len),
        Type::Simd { elem, lanes } => format!("V_{}_{}", mangle_type(elem), lanes),
    }
}

fn array_typedef_name(elem: &Type, len: usize) -> String {
    format!("ichor_arr_{}_{}", mangle_type(elem), len)
}

fn c_type(ty: &Type) -> String {
    match ty {
        Type::I8 => "int8_t".into(),
        Type::U8 => "uint8_t".into(),
        Type::I16 => "int16_t".into(),
        Type::U16 => "uint16_t".into(),
        Type::I32 => "int32_t".into(),
        Type::U32 => "uint32_t".into(),
        Type::I64 => "int64_t".into(),
        Type::U64 => "uint64_t".into(),
        Type::F32 => "float".into(),
        Type::F64 => "double".into(),
        Type::Bool => "bool".into(),
        Type::Char => "uint32_t".into(),
        Type::Str => "ichor_str_t".into(),
        Type::Unit | Type::Never | Type::Error => "uint8_t".into(),
        Type::Struct(s) | Type::Enum(s) => format!("ichor_struct_{}", s),
        Type::FnPtr { .. } | Type::Closure { .. } => "uintptr_t".into(),
        Type::Generic { .. }
        | Type::Tuple(_)
        | Type::Slice(_)
        | Type::TypeParam(_) => "void*".into(),
        Type::Ref { inner, .. } if matches!(inner.as_ref(), Type::Slice(_)) => {
            "ichor_slice_t".into()
        }
        Type::Ref { mutable: false, inner } => format!("const {}*", c_type(inner)),
        Type::Ref { mutable: true, inner } => format!("{}*", c_type(inner)),
        Type::RawPtr { mutable: false, inner } => format!("const {}*", c_type(inner)),
        Type::RawPtr { mutable: true, inner } => format!("{}*", c_type(inner)),
        Type::Box(inner) => format!("{}*", c_type(inner)),
        Type::Array { elem, len } => array_typedef_name(elem, *len),
        Type::Simd { elem, lanes } => array_typedef_name(elem, *lanes),
    }
}

fn c_param_type(ty: &Type) -> String {
    match ty {
        Type::Ref { inner, .. } if matches!(inner.as_ref(), Type::Slice(_)) => {
            "ichor_slice_t".into()
        }
        Type::Ref { mutable: true, inner } => format!("{}* restrict", c_type(inner)),
        _ => c_type(ty),
    }
}

fn emit_fn_sig(out: &mut String, func: &MirFunction) {
    let ret = if func.return_type == Type::Unit {
        "void".to_string()
    } else {
        c_type(&func.return_type)
    };
    let _ = write!(out, "{} ichor_fn_{}(", ret, func.name);
    if func.params.is_empty() {
        out.push_str("void");
    } else {
        for (i, &pid) in func.params.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let decl = &func.locals[pid];
            let _ = write!(out, "{} _l{}", c_param_type(&decl.ty), decl.id);
        }
    }
    out.push(')');
}

fn emit_fn_body(
    out: &mut String,
    func: &MirFunction,
    structs: &HashMap<String, StructInfo>,
    extern_names: &std::collections::HashSet<String>,
    fn_param_tys: &HashMap<String, Vec<Type>>,
    overflow_checks: bool,
) {
    emit_fn_sig(out, func);
    out.push_str(" {\n");

    // Declare non-parameter locals
    for decl in &func.locals {
        if func.params.contains(&decl.id) {
            continue;
        }
        if decl.ty == Type::Unit {
            let _ = writeln!(out, "    uint8_t _l{} = 0;", decl.id);
        } else {
            let _ = writeln!(out, "    {} _l{};", c_type(&decl.ty), decl.id);
        }
    }

    for bb in &func.blocks {
        let _ = writeln!(out, "bb{}:;", bb.id);
        for stmt in &bb.stmts {
            emit_stmt(
                out,
                stmt,
                func,
                structs,
                extern_names,
                fn_param_tys,
                overflow_checks,
            );
        }
        match &bb.terminator {
            Terminator::Goto(target) => {
                let _ = writeln!(out, "    goto bb{};", target);
            }
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => {
                let _ = writeln!(
                    out,
                    "    if ({}) goto bb{}; else goto bb{};",
                    emit_operand(cond),
                    then_bb,
                    else_bb
                );
            }
            Terminator::Return(opt) => {
                if func.return_type == Type::Unit {
                    out.push_str("    return;\n");
                } else if let Some(op) = opt {
                    let _ = writeln!(out, "    return {};", emit_operand(op));
                } else {
                    out.push_str("    return 0;\n");
                }
            }
            Terminator::Unreachable => {
                if func.return_type == Type::Unit {
                    out.push_str("    return;\n");
                } else {
                    out.push_str("    __builtin_trap();\n");
                }
            }
            Terminator::Trap => {
                out.push_str("    __builtin_trap();\n");
            }
        }
    }

    out.push_str("}\n\n");
}

fn emit_drop_code(out: &mut String, expr: &str, ty: &Type, structs: &HashMap<String, StructInfo>) {
    match ty {
        Type::Box(inner) => {
            if inner.needs_drop(structs) {
                emit_drop_code(out, &format!("(*({}))", expr), inner, structs);
            }
            let _ = writeln!(out, "    free({});", expr);
        }
        Type::Struct(name) => {
            if name == "MutexGuard" {
                let _ = writeln!(out, "    ichor_sync_mutex_unlock(({}).handle);", expr);
            } else if name == "RwLockReadGuard" || name == "RwLockWriteGuard" {
                let _ = writeln!(out, "    ichor_sync_rwlock_unlock(({}).handle);", expr);
            } else if let Some(info) = structs.get(name) {
                for (fname, fty) in &info.fields {
                    if fty.needs_drop(structs) {
                        emit_drop_code(out, &format!("({}).{}", expr, fname), fty, structs);
                    }
                }
            }
        }
        Type::Array { elem, len }
            if elem.needs_drop(structs) => {
                for i in 0..*len {
                    emit_drop_code(out, &format!("({}).data[{}]", expr, i), elem, structs);
                }
            }
        _ => {}
    }
}

fn place_type(
    place: &Place,
    func: &MirFunction,
    structs: &HashMap<String, StructInfo>,
) -> Option<Type> {
    match place {
        Place::Local(lid) => func.locals.get(*lid).map(|l| l.ty.clone()),
        Place::Static(_) => Some(Type::I64),
        Place::Deref(lid) => func.locals.get(*lid).map(|l| match &l.ty {
            Type::Ref { inner, .. } | Type::RawPtr { inner, .. } | Type::Box(inner) => {
                (**inner).clone()
            }
            other => other.clone(),
        }),
        Place::Field {
            struct_name, field, ..
        } => structs.get(struct_name).and_then(|s| {
            s.fields
                .iter()
                .find(|(n, _)| n == field)
                .map(|(_, ty)| ty.clone())
        }),
        Place::Index { base, .. } => place_type(base, func, structs).map(|t| {
            let inner = match t {
                Type::Ref { inner, .. } | Type::RawPtr { inner, .. } | Type::Box(inner) => *inner,
                other => other,
            };
            match inner {
                Type::Array { elem, .. } => *elem,
                other => other,
            }
        }),
    }
}

fn operand_type(
    op: &Operand,
    func: &MirFunction,
    structs: &HashMap<String, StructInfo>,
) -> Option<Type> {
    match op {
        Operand::ConstInt(_, ty) => Some(ty.clone()),
        Operand::ConstFloat(_, ty) => Some(ty.clone()),
        Operand::ConstBool(_) => Some(Type::Bool),
        Operand::ConstStr(_) => Some(Type::Str),
        Operand::ConstCStr(_) => Some(Type::RawPtr {
            mutable: false,
            inner: Box::new(Type::U8),
        }),
        Operand::FnAddr(_) => Some(Type::FnPtr {
            params: Vec::new(),
            ret: Box::new(Type::Unit),
            effects: Vec::new(),
            is_unsafe: false,
            is_extern: false,
        }),
        Operand::Unit => Some(Type::Unit),
        Operand::Copy(p) => place_type(p, func, structs),
        Operand::Move(lid) => func.locals.get(*lid).map(|l| l.ty.clone()),
    }
}

fn emit_stmt(
    out: &mut String,
    stmt: &MirStmt,
    func: &MirFunction,
    structs: &HashMap<String, StructInfo>,
    extern_names: &std::collections::HashSet<String>,
    fn_param_tys: &HashMap<String, Vec<Type>>,
    overflow_checks: bool,
) {
    match stmt {
        MirStmt::Drop { place, ty, shallow } => {
            let expr = emit_place(place);
            if *shallow {
                let _ = writeln!(out, "    free({});", expr);
            } else {
                emit_drop_code(out, &expr, ty, structs);
            }
        }
        MirStmt::BoundsCheck { index, len } => {
            let idx_expr = emit_operand(index);
            let is_unsigned = operand_type(index, func, structs)
                .map(|t| t.is_unsigned())
                .unwrap_or(false);
            if is_unsigned {
                let _ = writeln!(
                    out,
                    "    if ((uint64_t)({}) >= (uint64_t){}ULL) {{ __builtin_trap(); }}",
                    idx_expr, len
                );
            } else {
                let _ = writeln!(
                    out,
                    "    if ((uint64_t)(int64_t)({}) >= (uint64_t){}ULL) {{ __builtin_trap(); }}",
                    idx_expr, len
                );
            }
        }
        MirStmt::Call { dest, callee, args } => {
            if let Some(target_fn) = callee.strip_prefix("__ichor_fn_addr_") {
                if let Some(d) = dest {
                    if let Some(wname) = target_fn.strip_prefix("__poll_") {
                        let _ = writeln!(
                            out,
                            "    _l{} = (uint64_t)(uintptr_t)&__ichor_poll_tramp_{};",
                            d, wname
                        );
                    } else {
                        let _ = writeln!(
                            out,
                            "    _l{} = (uint64_t)(uintptr_t)&ichor_fn_{};",
                            d, target_fn
                        );
                    }
                }
                return;
            }
            if let Some(wname) = callee.strip_prefix("sync_scope_spawn_async::") {
                if args.len() == 2 {
                    let frame_cty = format!("ichor_struct___AsyncFrame_{}", wname);
                    let _ = writeln!(
                        out,
                        "    {{ {}* __fbox = ({}*)malloc(sizeof({})); *__fbox = {}; ichor_sync_scope_spawn_poll({}, (uint64_t)(uintptr_t)&__ichor_poll_tramp_{}, (void*)__fbox); }}",
                        frame_cty,
                        frame_cty,
                        frame_cty,
                        emit_operand(&args[1]),
                        emit_operand(&args[0]),
                        wname
                    );
                }
                return;
            }
            if let Some(wname) = callee.strip_prefix("sync_detached_spawn_async::") {
                if args.len() == 1 {
                    let frame_cty = format!("ichor_struct___AsyncFrame_{}", wname);
                    let _ = writeln!(
                        out,
                        "    {{ {}* __fbox = ({}*)malloc(sizeof({})); *__fbox = {}; ichor_sync_detached_spawn_poll((uint64_t)(uintptr_t)&__ichor_poll_tramp_{}, (void*)__fbox); }}",
                        frame_cty,
                        frame_cty,
                        frame_cty,
                        emit_operand(&args[0]),
                        wname
                    );
                }
                return;
            }
            if let Some(wname) = callee.strip_prefix("sync_scope_spawn_typed::") {
                if let Some(ptys) = fn_param_tys.get(wname) {
                    if ptys.len() == 1 && args.len() == 2 {
                        let cty = c_type(&ptys[0]);
                        let _ = writeln!(
                            out,
                            "    {{ {}* __sbox = ({}*)malloc(sizeof({})); *__sbox = {}; ichor_sync_scope_spawn({}, __ichor_tramp_{}, (void*)__sbox); }}",
                            cty,
                            cty,
                            cty,
                            emit_operand(&args[1]),
                            emit_operand(&args[0]),
                            wname
                        );
                    } else if ptys.len() > 1 && args.len() == 1 + ptys.len() {
                        let _ = write!(
                            out,
                            "    {{ __ichor_tramp_args_{}* __sbox = (__ichor_tramp_args_{}*)malloc(sizeof(__ichor_tramp_args_{}));",
                            wname, wname, wname
                        );
                        for idx in 0..ptys.len() {
                            let _ = write!(
                                out,
                                " __sbox->f{} = {};",
                                idx,
                                emit_operand(&args[1 + idx])
                            );
                        }
                        let _ = writeln!(
                            out,
                            " ichor_sync_scope_spawn({}, __ichor_tramp_{}, (void*)__sbox); }}",
                            emit_operand(&args[0]),
                            wname
                        );
                    }
                }
                return;
            }
            if let Some(wname) = callee.strip_prefix("sync_detached_spawn_typed::") {
                if args.len() == 1 {
                    if let Some(ptys) = fn_param_tys.get(wname) {
                        if let Some(pty) = ptys.first() {
                            let cty = c_type(pty);
                            let _ = writeln!(
                                out,
                                "    {{ {}* __dbox = ({}*)malloc(sizeof({})); *__dbox = {}; ichor_sync_thread_spawn_detached(__ichor_tramp_{}, (void*)__dbox); }}",
                                cty,
                                cty,
                                cty,
                                emit_operand(&args[0]),
                                wname
                            );
                        }
                    }
                }
                return;
            }
            if callee == "sync_chan_send_boxed" {
                if args.len() == 2 {
                    let val_expr = emit_operand(&args[1]);
                    let val_ty_opt = match &args[1] {
                        Operand::Copy(Place::Local(lid)) | Operand::Move(lid) => {
                            func.locals.get(*lid).map(|l| &l.ty)
                        }
                        _ => None,
                    };
                    if let Some(vty) = val_ty_opt {
                        let cty = c_type(vty);
                        if let Some(d) = dest {
                            let _ = writeln!(
                                out,
                                "    {{ {}* __cbox = ({}*)malloc(sizeof({})); if (!__cbox) {{ _l{} = -12; }} else {{ *__cbox = {}; int64_t __cbox_rc = ichor_sync_chan_send_boxed({}, (int64_t)(uintptr_t)__cbox); if (__cbox_rc != 0) {{ free(__cbox); }} _l{} = __cbox_rc; }} }}",
                                cty,
                                cty,
                                cty,
                                d,
                                val_expr,
                                emit_operand(&args[0]),
                                d
                            );
                        } else {
                            let _ = writeln!(
                                out,
                                "    {{ {}* __cbox = ({}*)malloc(sizeof({})); if (__cbox) {{ *__cbox = {}; if (ichor_sync_chan_send_boxed({}, (int64_t)(uintptr_t)__cbox) != 0) {{ free(__cbox); }} }} }}",
                                cty,
                                cty,
                                cty,
                                val_expr,
                                emit_operand(&args[0])
                            );
                        }
                    }
                }
                return;
            }
            let arg_str: Vec<String> = args.iter().map(emit_operand).collect();
            match callee.as_str() {
                "mem_alloc" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let _ = writeln!(out, "    _l{} = ichor_rt_alloc({});", d, arg_str[0]);
                    } else {
                        let _ = writeln!(out, "    ichor_rt_alloc({});", arg_str[0]);
                    }
                    return;
                }
                "mem_realloc" if arg_str.len() == 4 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = ichor_rt_realloc({}, {});",
                            d, arg_str[0], arg_str[2]
                        );
                    } else {
                        let _ = writeln!(out, "    ichor_rt_realloc({}, {});", arg_str[0], arg_str[2]);
                    }
                    return;
                }
                "mem_dealloc" if arg_str.len() == 3 => {
                    let _ = writeln!(out, "    ichor_rt_free({});", arg_str[0]);
                    return;
                }
                "mem_zero_bytes" if arg_str.len() == 2 => {
                    let _ = writeln!(out, "    ichor_rt_memset({}, 0, {});", arg_str[0], arg_str[1]);
                    return;
                }
                "mem_slice" | "mem_slice_mut" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = ((ichor_slice_t){{ (void*)(uintptr_t)({}), (int64_t)({}) }});",
                            d, arg_str[0], arg_str[1]
                        );
                    }
                    return;
                }
                "mem_read_i64" | "buf_read_i64" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = ((const int64_t*)(uintptr_t)({}))[(size_t)({})];",
                            d, arg_str[0], arg_str[1]
                        );
                    }
                    return;
                }
                "mem_write_i64" | "buf_write_i64" if arg_str.len() == 3 => {
                    let _ = writeln!(
                        out,
                        "    ((int64_t*)(uintptr_t)({}))[(size_t)({})] = (int64_t)({});",
                        arg_str[0], arg_str[1], arg_str[2]
                    );
                    return;
                }
                "mem_read_u64" | "buf_read_u64" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = ((const uint64_t*)(uintptr_t)({}))[(size_t)({})];",
                            d, arg_str[0], arg_str[1]
                        );
                    }
                    return;
                }
                "mem_write_u64" | "buf_write_u64" if arg_str.len() == 3 => {
                    let _ = writeln!(
                        out,
                        "    ((uint64_t*)(uintptr_t)({}))[(size_t)({})] = (uint64_t)({});",
                        arg_str[0], arg_str[1], arg_str[2]
                    );
                    return;
                }
                "mem_read_u8" | "buf_read_u8" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = (int64_t)(((const uint8_t*)(uintptr_t)({}))[(size_t)({})]);",
                            d, arg_str[0], arg_str[1]
                        );
                    }
                    return;
                }
                "mem_write_u8" | "buf_write_u8" if arg_str.len() == 3 => {
                    let _ = writeln!(
                        out,
                        "    ((uint8_t*)(uintptr_t)({}))[(size_t)({})] = (uint8_t)({});",
                        arg_str[0], arg_str[1], arg_str[2]
                    );
                    return;
                }
                "mem_copy_bytes" | "buf_copy_bytes" if arg_str.len() == 3 => {
                    let _ = writeln!(
                        out,
                        "    if ((int64_t)({}) > 0) memmove((void*)(uintptr_t)({}), (const void*)(uintptr_t)({}), (size_t)({}));",
                        arg_str[2], arg_str[0], arg_str[1], arg_str[2]
                    );
                    return;
                }
                "mem_zero_bytes" | "buf_zero_bytes" if arg_str.len() == 2 => {
                    let _ = writeln!(
                        out,
                        "    if ((int64_t)({}) > 0) memset((void*)(uintptr_t)({}), 0, (size_t)({}));",
                        arg_str[1], arg_str[0], arg_str[1]
                    );
                    return;
                }
                "wrapping_add_u64" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = (uint64_t)({}) + (uint64_t)({});",
                            d, arg_str[0], arg_str[1]
                        );
                    }
                    return;
                }
                "wrapping_sub_u64" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = (uint64_t)({}) - (uint64_t)({});",
                            d, arg_str[0], arg_str[1]
                        );
                    }
                    return;
                }
                "wrapping_mul_u64" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = (uint64_t)({}) * (uint64_t)({});",
                            d, arg_str[0], arg_str[1]
                        );
                    }
                    return;
                }
                "wrapping_add" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = (int64_t)((uint64_t)({}) + (uint64_t)({}));",
                            d, arg_str[0], arg_str[1]
                        );
                    }
                    return;
                }
                "wrapping_sub" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = (int64_t)((uint64_t)({}) - (uint64_t)({}));",
                            d, arg_str[0], arg_str[1]
                        );
                    }
                    return;
                }
                "wrapping_mul" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = (int64_t)((uint64_t)({}) * (uint64_t)({}));",
                            d, arg_str[0], arg_str[1]
                        );
                    }
                    return;
                }
                "hash_map_ctz16" if arg_str.len() == 1 => {
                    if let Some(d) = dest {
                        let _ = writeln!(
                            out,
                            "    _l{} = (int64_t)__builtin_ctzll(((uint64_t)({})) | 65536ULL);",
                            d, arg_str[0]
                        );
                    }
                    return;
                }
                "mem_read" | "buf_read" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let cty = c_type(&func.locals[*d].ty);
                        let _ = writeln!(
                            out,
                            "    memcpy(&_l{}, ((const uint8_t*)(uintptr_t)({})) + (size_t)({}) * sizeof({}), sizeof({}));",
                            d, arg_str[0], arg_str[1], cty, cty
                        );
                    }
                    return;
                }
                "mem_write" | "buf_write" if arg_str.len() == 3 => {
                    let val_ty = operand_type(&args[2], func, structs).unwrap_or(Type::I64);
                    let cty = c_type(&val_ty);
                    let _ = writeln!(
                        out,
                        "    {{ {} __mw_tmp = {}; memcpy(((uint8_t*)(uintptr_t)({})) + (size_t)({}) * sizeof({}), &__mw_tmp, sizeof({})); }}",
                        cty, arg_str[2], arg_str[0], arg_str[1], cty, cty
                    );
                    return;
                }
                "mem_ref" | "mem_ref_mut" | "buf_ref" | "buf_ref_mut" if arg_str.len() == 2 => {
                    if let Some(d) = dest {
                        let (is_mut, inner_cty) = match &func.locals[*d].ty {
                            Type::Ref { mutable, inner } => (*mutable, c_type(inner)),
                            other => (callee == "mem_ref_mut", c_type(other)),
                        };
                        if is_mut {
                            let _ = writeln!(
                                out,
                                "    _l{} = ({}*)(((uint8_t*)(uintptr_t)({})) + (size_t)({}) * sizeof({}));",
                                d, inner_cty, arg_str[0], arg_str[1], inner_cty
                            );
                        } else {
                            let _ = writeln!(
                                out,
                                "    _l{} = (const {}*)(((const uint8_t*)(uintptr_t)({})) + (size_t)({}) * sizeof({}));",
                                d, inner_cty, arg_str[0], arg_str[1], inner_cty
                            );
                        }
                    }
                    return;
                }
                _ => {}
            }
            let cname = match callee.as_str() {
                "print" if args.len() == 1 => match operand_type(&args[0], func, structs) {
                    Some(Type::Str) => "ichor_print_str".to_string(),
                    Some(Type::Bool) => "ichor_print_bool".to_string(),
                    Some(Type::F64) => "ichor_print_f64".to_string(),
                    Some(Type::F32) => "ichor_print_f32".to_string(),
                    _ => "ichor_print_i64".to_string(),
                },
                "println" if args.len() == 1 => match operand_type(&args[0], func, structs) {
                    Some(Type::Str) => "ichor_println_str".to_string(),
                    Some(Type::Bool) => "ichor_println_bool".to_string(),
                    Some(Type::F64) => "ichor_println_f64".to_string(),
                    Some(Type::F32) => "ichor_println_f32".to_string(),
                    _ => "ichor_println_i64".to_string(),
                },
                "print_i64" => "ichor_print_i64".to_string(),
                "println_i64" => "ichor_println_i64".to_string(),
                "print_f64" => "ichor_print_f64".to_string(),
                "println_f64" => "ichor_println_f64".to_string(),
                "print_f32" => "ichor_print_f32".to_string(),
                "println_f32" => "ichor_println_f32".to_string(),
                "print_bool" => "ichor_print_bool".to_string(),
                "println_bool" => "ichor_println_bool".to_string(),
                "assert" => "ichor_assert".to_string(),
                "assert_eq" => "ichor_assert_eq".to_string(),
                "panic" => "ichor_panic".to_string(),
                "mem_read_i64" => "ichor_rt_read_i64".to_string(),
                "mem_write_i64" => "ichor_rt_write_i64".to_string(),
                "mem_read_u64" => "ichor_rt_read_u64".to_string(),
                "mem_write_u64" => "ichor_rt_write_u64".to_string(),
                "mem_read_u8" => "ichor_rt_read_u8".to_string(),
                "mem_write_u8" => "ichor_rt_write_u8".to_string(),
                "mem_copy_bytes" => "ichor_rt_memcpy".to_string(),
                "sys_args_count" => "ichor_rt_argc".to_string(),
                "sys_arg_ptr" => "ichor_rt_argv_ptr".to_string(),
                "sys_arg_len" => "ichor_rt_argv_len".to_string(),
                "sys_last_errno" => "ichor_rt_last_errno".to_string(),
                "sys_open_bytes" => "ichor_rt_open".to_string(),
                "sys_unlink_bytes" => "ichor_rt_unlink".to_string(),
                "sys_close" => "ichor_rt_close".to_string(),
                "sys_file_size" => "ichor_rt_file_size".to_string(),
                "sys_read" => "ichor_rt_read".to_string(),
                "sys_write" => "ichor_rt_write".to_string(),
                other
                    if other.starts_with("sys_")
                        || other.starts_with("sync_")
                        || other.starts_with("task_rt_")
                        || other.starts_with("eco_")
                        || other.starts_with("rt_")
                        || matches!(
                            other,
                            "str_len"
                                | "str_ptr"
                                | "str_from_raw"
                                | "str_eq"
                                | "str_byte_at"
                                | "print_str"
                                | "println_str"
                        ) =>
                {
                    format!("ichor_{}", other)
                }
                other if extern_names.contains(other) => other.to_string(),
                other => format!("ichor_fn_{}", other),
            };
            if let Some(d) = dest {
                let _ = writeln!(out, "    _l{} = {}({});", d, cname, arg_str.join(", "));
            } else {
                let _ = writeln!(out, "    {}({});", cname, arg_str.join(", "));
            }
        }
        MirStmt::CallIndirect { dest, callee, args } => {
            let ret_c = match dest {
                Some(d) if func.locals.get(*d).map(|l| l.ty != Type::Unit).unwrap_or(false) => {
                    c_type(&func.locals[*d].ty)
                }
                _ => "void".to_string(),
            };
            let fn_ptr_params: Option<Vec<String>> = match callee {
                Operand::Copy(Place::Local(lid)) | Operand::Move(lid) => {
                    match func.locals.get(*lid).map(|l| &l.ty) {
                        Some(Type::FnPtr { params, .. }) => {
                            Some(params.iter().map(c_type).collect())
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            let param_cs: Vec<String> = if let Some(ps) = fn_ptr_params {
                ps
            } else {
                args.iter()
                    .map(|a| c_type(&infer_operand_type(a, func)))
                    .collect()
            };
            let params_sig = if param_cs.is_empty() {
                "void".to_string()
            } else {
                param_cs.join(", ")
            };
            let arg_str: Vec<String> = args.iter().map(emit_operand).collect();
            let call_expr = format!(
                "(({} (*)({}))({}))({})",
                ret_c,
                params_sig,
                emit_operand(callee),
                arg_str.join(", ")
            );
            if let Some(d) = dest {
                if ret_c == "void" {
                    let _ = writeln!(out, "    {};", call_expr);
                } else {
                    let _ = writeln!(out, "    _l{} = {};", d, call_expr);
                }
            } else {
                let _ = writeln!(out, "    {};", call_expr);
            }
        }
        MirStmt::Assign(place, rval) => {
            let lhs = emit_place(place);
            match rval {
                Rvalue::Use(op) => {
                    let _ = writeln!(out, "    {} = {};", lhs, emit_operand(op));
                }
                Rvalue::Unary(op, inner) => {
                    let op_ty = operand_type(inner, func, structs);
                    if let Some(Type::Simd { elem, lanes }) = op_ty {
                        let in_s = emit_operand(inner);
                        let elem_c = c_type(&elem);
                        let op_s = match op {
                            UnaryOp::Neg => "-",
                            UnaryOp::Not => {
                                if *elem == Type::Bool {
                                    "!"
                                } else {
                                    "~"
                                }
                            }
                            UnaryOp::BitNot => "~",
                        };
                        let _ = writeln!(
                            out,
                            "    for (size_t _si = 0; _si < {}; ++_si) {{ ({}).data[_si] = ({})({}(({}).data[_si])); }}",
                            lanes, lhs, elem_c, op_s, in_s
                        );
                        return;
                    }
                    if overflow_checks && matches!(op, UnaryOp::Neg) {
                        if let Some(ref ty) = op_ty {
                            if ty.is_integer() {
                                let cty = c_type(ty);
                                let _ = writeln!(
                                    out,
                                    "    {{ {} __ov_res; if (__builtin_sub_overflow(({})0, ({})({}), &__ov_res)) {{ __builtin_trap(); }} {} = __ov_res; }}",
                                    cty,
                                    cty,
                                    cty,
                                    emit_operand(inner),
                                    lhs
                                );
                                return;
                            }
                        }
                    }
                    let op_s = match op {
                        UnaryOp::Neg => "-",
                        UnaryOp::Not => {
                            if matches!(op_ty, Some(ref ty) if ty.is_integer()) {
                                "~"
                            } else {
                                "!"
                            }
                        }
                        UnaryOp::BitNot => "~",
                    };
                    let _ = writeln!(out, "    {} = ({}{});", lhs, op_s, emit_operand(inner));
                }
                Rvalue::Binary(op, l, r) => {
                    if let Some(Type::Simd { elem, lanes }) = operand_type(l, func, structs) {
                        let l_s = emit_operand(l);
                        let r_s = emit_operand(r);
                        let elem_c = c_type(&elem);
                        if matches!(op, BinaryOp::Shl) {
                            let ucty = match elem.as_ref() {
                                Type::I8 => Some("uint8_t"),
                                Type::I16 => Some("uint16_t"),
                                Type::I32 => Some("uint32_t"),
                                Type::I64 => Some("uint64_t"),
                                _ => None,
                            };
                            if let Some(ucty) = ucty {
                                let _ = writeln!(
                                    out,
                                    "    for (size_t _si = 0; _si < {}; ++_si) {{ ({}).data[_si] = ({})(({})((({}).data[_si])) << (({}).data[_si])); }}",
                                    lanes, lhs, elem_c, ucty, l_s, r_s
                                );
                                return;
                            }
                        }
                        if matches!(op, BinaryOp::Rem)
                            && matches!(elem.as_ref(), Type::F32 | Type::F64)
                        {
                            let fmod_fn = match elem.as_ref() {
                                Type::F32 => "fmodf",
                                Type::F64 => "fmod",
                                _ => unreachable!(),
                            };
                            let _ = writeln!(
                                out,
                                "    for (size_t _si = 0; _si < {}; ++_si) {{ ({}).data[_si] = {}(({}).data[_si], ({}).data[_si]); }}",
                                lanes, lhs, fmod_fn, l_s, r_s
                            );
                            return;
                        }
                        let op_s = match op {
                            BinaryOp::Add => "+",
                            BinaryOp::Sub => "-",
                            BinaryOp::Mul => "*",
                            BinaryOp::Div => "/",
                            BinaryOp::Rem => "%",
                            BinaryOp::Eq => "==",
                            BinaryOp::Ne => "!=",
                            BinaryOp::Lt => "<",
                            BinaryOp::Le => "<=",
                            BinaryOp::Gt => ">",
                            BinaryOp::Ge => ">=",
                            BinaryOp::And => "&&",
                            BinaryOp::Or => "||",
                            BinaryOp::BitAnd => "&",
                            BinaryOp::BitOr => "|",
                            BinaryOp::BitXor => "^",
                            BinaryOp::Shl => "<<",
                            BinaryOp::Shr => ">>",
                        };
                        let _ = writeln!(
                            out,
                            "    for (size_t _si = 0; _si < {}; ++_si) {{ ({}).data[_si] = ({})((({}).data[_si]) {} (({}).data[_si])); }}",
                            lanes, lhs, elem_c, l_s, op_s, r_s
                        );
                        return;
                    }
                    if overflow_checks
                        && matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul)
                    {
                        if let Some(ty) = operand_type(l, func, structs) {
                            if ty.is_integer() {
                                let cty = c_type(&ty);
                                let builtin = match op {
                                    BinaryOp::Add => "__builtin_add_overflow",
                                    BinaryOp::Sub => "__builtin_sub_overflow",
                                    BinaryOp::Mul => "__builtin_mul_overflow",
                                    _ => unreachable!(),
                                };
                                let _ = writeln!(
                                    out,
                                    "    {{ {} __ov_res; if ({}(({})({}), ({})({}), &__ov_res)) {{ __builtin_trap(); }} {} = __ov_res; }}",
                                    cty,
                                    builtin,
                                    cty,
                                    emit_operand(l),
                                    cty,
                                    emit_operand(r),
                                    lhs
                                );
                                return;
                            }
                        }
                    }
                    if matches!(op, BinaryOp::Shl) {
                        if let Some(ty) = operand_type(l, func, structs) {
                            let unsigned_cty = match ty {
                                Type::I8 => Some(("int8_t", "uint8_t")),
                                Type::I16 => Some(("int16_t", "uint16_t")),
                                Type::I32 => Some(("int32_t", "uint32_t")),
                                Type::I64 => Some(("int64_t", "uint64_t")),
                                _ => None,
                            };
                            if let Some((scty, ucty)) = unsigned_cty {
                                let _ = writeln!(
                                    out,
                                    "    {} = ({})(({})({}) << ({}));",
                                    lhs,
                                    scty,
                                    ucty,
                                    emit_operand(l),
                                    emit_operand(r)
                                );
                                return;
                            }
                        }
                    }
                    if matches!(op, BinaryOp::Rem) {
                        if let Some(ty) = operand_type(l, func, structs)
                            .or_else(|| operand_type(r, func, structs))
                        {
                            match ty {
                                Type::F32 => {
                                    let _ = writeln!(
                                        out,
                                        "    {} = fmodf((float)({}), (float)({}));",
                                        lhs,
                                        emit_operand(l),
                                        emit_operand(r)
                                    );
                                    return;
                                }
                                Type::F64 => {
                                    let _ = writeln!(
                                        out,
                                        "    {} = fmod((double)({}), (double)({}));",
                                        lhs,
                                        emit_operand(l),
                                        emit_operand(r)
                                    );
                                    return;
                                }
                                _ => {}
                            }
                        }
                    }
                    let op_s = match op {
                        BinaryOp::Add => "+",
                        BinaryOp::Sub => "-",
                        BinaryOp::Mul => "*",
                        BinaryOp::Div => "/",
                        BinaryOp::Rem => "%",
                        BinaryOp::Eq => "==",
                        BinaryOp::Ne => "!=",
                        BinaryOp::Lt => "<",
                        BinaryOp::Le => "<=",
                        BinaryOp::Gt => ">",
                        BinaryOp::Ge => ">=",
                        BinaryOp::And => "&&",
                        BinaryOp::Or => "||",
                        BinaryOp::BitAnd => "&",
                        BinaryOp::BitOr => "|",
                        BinaryOp::BitXor => "^",
                        BinaryOp::Shl => "<<",
                        BinaryOp::Shr => ">>",
                    };
                    let _ = writeln!(
                        out,
                        "    {} = ({} {} {});",
                        lhs,
                        emit_operand(l),
                        op_s,
                        emit_operand(r)
                    );
                }
                Rvalue::Ref { place: p, .. } => {
                    let _ = writeln!(out, "    {} = &({});", lhs, emit_place(p));
                }
                Rvalue::Cast(op, ty) => {
                    let op_is_str = match op {
                        Operand::ConstStr(_) => true,
                        Operand::Copy(Place::Local(id)) | Operand::Move(id) => {
                            func.locals.get(*id).is_some_and(|l| l.ty == Type::Str)
                        }
                        _ => false,
                    };
                    if op_is_str
                        && matches!(ty, Type::RawPtr { mutable: false, inner } if **inner == Type::U8)
                    {
                        let _ = writeln!(
                            out,
                            "    {} = (const uint8_t*)(({}).ptr);",
                            lhs,
                            emit_operand(op)
                        );
                    } else {
                        let _ = writeln!(out, "    {} = ({})({});", lhs, c_type(ty), emit_operand(op));
                    }
                }
                Rvalue::BoxNew { value, inner_ty } => {
                    let ct = c_type(inner_ty);
                    let _ = writeln!(out, "    {} = ({}*)malloc(sizeof({}));", lhs, ct, ct);
                    let _ = writeln!(out, "    *({}) = {};", lhs, emit_operand(value));
                }
                Rvalue::StructInit { name, fields } => {
                    let _ = write!(out, "    {} = (ichor_struct_{}){{ ", lhs, name);
                    if fields.is_empty() {
                        out.push_str("._empty = 0");
                    } else {
                        for (i, (fname, fop)) in fields.iter().enumerate() {
                            if i > 0 {
                                out.push_str(", ");
                            }
                            let _ = write!(out, ".{} = {}", fname, emit_operand(fop));
                        }
                    }
                    out.push_str(" };\n");
                }
                Rvalue::ArrayInit { elems, .. } => {
                    for (i, e) in elems.iter().enumerate() {
                        let _ = writeln!(out, "    ({}).data[{}] = {};", lhs, i, emit_operand(e));
                    }
                }
                Rvalue::ArrayRepeat { value, len, .. } => {
                    let val_str = emit_operand(value);
                    let _ = writeln!(
                        out,
                        "    for (size_t _i = 0; _i < {}; ++_i) {{ ({}).data[_i] = {}; }}",
                        len, lhs, val_str
                    );
                }
                Rvalue::SimdOp(sop) => {
                    emit_c_simd_op(out, &lhs, sop, func, structs);
                }
            }
        }
        MirStmt::SimdStore {
            base_ptr,
            offset,
            mask,
            value,
            arr_len,
            vec_ty,
        } => {
            emit_c_simd_store(
                out,
                base_ptr,
                offset,
                mask.as_ref(),
                value,
                *arr_len,
                vec_ty,
                func,
                structs,
            );
        }
    }
}

fn emit_c_simd_op(
    out: &mut String,
    lhs: &str,
    op: &SimdOp,
    func: &MirFunction,
    structs: &HashMap<String, StructInfo>,
) {
    match op {
        SimdOp::Splat { value, vec_ty } => {
            let (elem, lanes) = vec_ty.simd_parts().expect("simd");
            let elem_c = c_type(elem);
            let v = emit_operand(value);
            let _ = writeln!(
                out,
                "    {{ {} _sv = ({})({}); for (size_t _si = 0; _si < {}; ++_si) {{ ({}).data[_si] = _sv; }} }}",
                elem_c, elem_c, v, lanes, lhs
            );
        }
        SimdOp::FromArray { array, .. } => {
            let _ = writeln!(out, "    {} = {};", lhs, emit_operand(array));
        }
        SimdOp::ToArray { vector, .. } => {
            let _ = writeln!(out, "    {} = {};", lhs, emit_operand(vector));
        }
        SimdOp::Extract {
            vector,
            lane,
            vec_ty,
        } => {
            let (_, lanes) = vec_ty.simd_parts().expect("simd");
            let _ = writeln!(
                out,
                "    {{ int64_t _slane = (int64_t)({}); if ((uint64_t)_slane >= {}ULL) {{ __builtin_trap(); }} {} = ({}).data[_slane]; }}",
                emit_operand(lane),
                lanes,
                lhs,
                emit_operand(vector)
            );
        }
        SimdOp::Insert {
            vector,
            lane,
            value,
            vec_ty,
        } => {
            let (_, lanes) = vec_ty.simd_parts().expect("simd");
            let _ = writeln!(
                out,
                "    {{ int64_t _slane = (int64_t)({}); if ((uint64_t)_slane >= {}ULL) {{ __builtin_trap(); }} {} = {}; ({}).data[_slane] = {}; }}",
                emit_operand(lane),
                lanes,
                lhs,
                emit_operand(vector),
                lhs,
                emit_operand(value)
            );
        }
        SimdOp::Fma { a, b, c, vec_ty } => {
            let (elem, lanes) = vec_ty.simd_parts().expect("simd");
            let a_s = emit_operand(a);
            let b_s = emit_operand(b);
            let c_s = emit_operand(c);
            match elem {
                Type::F32 => {
                    let _ = writeln!(
                        out,
                        "    for (size_t _si = 0; _si < {}; ++_si) {{ ({}).data[_si] = fmaf(({}).data[_si], ({}).data[_si], ({}).data[_si]); }}",
                        lanes, lhs, a_s, b_s, c_s
                    );
                }
                Type::F64 => {
                    let _ = writeln!(
                        out,
                        "    for (size_t _si = 0; _si < {}; ++_si) {{ ({}).data[_si] = fma(({}).data[_si], ({}).data[_si], ({}).data[_si]); }}",
                        lanes, lhs, a_s, b_s, c_s
                    );
                }
                _ => {
                    let elem_c = c_type(elem);
                    let _ = writeln!(
                        out,
                        "    for (size_t _si = 0; _si < {}; ++_si) {{ ({}).data[_si] = ({})((({}).data[_si]) * (({}).data[_si]) + (({}).data[_si])); }}",
                        lanes, lhs, elem_c, a_s, b_s, c_s
                    );
                }
            }
        }
        SimdOp::Cmp {
            op,
            lhs: l,
            rhs: r,
            vec_ty,
        } => {
            let (_, lanes) = vec_ty.simd_parts().expect("simd");
            let l_s = emit_operand(l);
            let r_s = emit_operand(r);
            let op_s = match op {
                BinaryOp::Eq => "==",
                BinaryOp::Ne => "!=",
                BinaryOp::Lt => "<",
                BinaryOp::Le => "<=",
                BinaryOp::Gt => ">",
                BinaryOp::Ge => ">=",
                _ => "==",
            };
            let _ = writeln!(
                out,
                "    for (size_t _si = 0; _si < {}; ++_si) {{ ({}).data[_si] = ((({}).data[_si]) {} (({}).data[_si])); }}",
                lanes, lhs, l_s, op_s, r_s
            );
        }
        SimdOp::Select {
            mask,
            on_true,
            on_false,
            vec_ty,
        } => {
            let (_, lanes) = vec_ty.simd_parts().expect("simd");
            let _ = writeln!(
                out,
                "    for (size_t _si = 0; _si < {}; ++_si) {{ ({}).data[_si] = (({}).data[_si]) ? (({}).data[_si]) : (({}).data[_si]); }}",
                lanes,
                lhs,
                emit_operand(mask),
                emit_operand(on_true),
                emit_operand(on_false)
            );
        }
        SimdOp::MaskAny { mask, lanes } => {
            let _ = writeln!(
                out,
                "    {{ bool _sany = false; for (size_t _si = 0; _si < {}; ++_si) {{ if (({}).data[_si]) {{ _sany = true; break; }} }} {} = _sany; }}",
                lanes,
                emit_operand(mask),
                lhs
            );
        }
        SimdOp::MaskAll { mask, lanes } => {
            let _ = writeln!(
                out,
                "    {{ bool _sall = true; for (size_t _si = 0; _si < {}; ++_si) {{ if (!({}).data[_si]) {{ _sall = false; break; }} }} {} = _sall; }}",
                lanes,
                emit_operand(mask),
                lhs
            );
        }
        SimdOp::MaskBitmask { mask, lanes } => {
            let _ = writeln!(
                out,
                "    {{ uint64_t _sbm = 0; for (size_t _si = 0; _si < {}; ++_si) {{ if (({}).data[_si]) {{ _sbm |= (1ULL << _si); }} }} {} = _sbm; }}",
                lanes,
                emit_operand(mask),
                lhs
            );
        }
        SimdOp::Reduce { op, vector, vec_ty } => {
            let (elem, lanes) = vec_ty.simd_parts().expect("simd");
            let elem_c = c_type(elem);
            let v_s = emit_operand(vector);
            let body = match op {
                SimdReduceOp::Add => format!("_sacc = ({})(_sacc + ({}).data[_si]);", elem_c, v_s),
                SimdReduceOp::Mul => format!("_sacc = ({})(_sacc * ({}).data[_si]);", elem_c, v_s),
                SimdReduceOp::Min => {
                    format!("if (({}).data[_si] < _sacc) {{ _sacc = ({}).data[_si]; }}", v_s, v_s)
                }
                SimdReduceOp::Max => {
                    format!("if (({}).data[_si] > _sacc) {{ _sacc = ({}).data[_si]; }}", v_s, v_s)
                }
                SimdReduceOp::And => format!("_sacc = ({})(_sacc & ({}).data[_si]);", elem_c, v_s),
                SimdReduceOp::Or => format!("_sacc = ({})(_sacc | ({}).data[_si]);", elem_c, v_s),
                SimdReduceOp::Xor => format!("_sacc = ({})(_sacc ^ ({}).data[_si]);", elem_c, v_s),
            };
            let _ = writeln!(
                out,
                "    {{ {} _sacc = ({}).data[0]; for (size_t _si = 1; _si < {}; ++_si) {{ {} }} {} = _sacc; }}",
                elem_c, v_s, lanes, body, lhs
            );
        }
        SimdOp::Shuffle {
            a,
            b,
            indices,
            vec_ty,
        } => {
            let (_, lanes) = vec_ty.simd_parts().expect("simd");
            let a_s = emit_operand(a);
            let b_s = emit_operand(b);
            let vec_c = c_type(vec_ty);
            let _ = writeln!(out, "    {{ {} _stmp;", vec_c);
            for (dst_i, &src_i) in indices.iter().enumerate() {
                let idx = src_i as usize;
                if idx < lanes {
                    let _ = writeln!(out, "      _stmp.data[{}] = ({}).data[{}];", dst_i, a_s, idx);
                } else {
                    let _ = writeln!(
                        out,
                        "      _stmp.data[{}] = ({}).data[{}];",
                        dst_i,
                        b_s,
                        idx - lanes
                    );
                }
            }
            let _ = writeln!(out, "      {} = _stmp; }}", lhs);
        }
        SimdOp::Load {
            base_ptr,
            offset,
            arr_len,
            vec_ty,
        } => {
            let (elem, lanes) = vec_ty.simd_parts().expect("simd");
            let elem_c = c_type(elem);
            let base_s = emit_operand(base_ptr);
            let off_s = emit_operand(offset);
            let is_slice = matches!(
                operand_type(base_ptr, func, structs),
                Some(Type::Ref { inner, .. }) if matches!(inner.as_ref(), Type::Slice(_))
            );
            if is_slice {
                let _ = writeln!(
                    out,
                    "    {{ int64_t _soff = (int64_t)({}); int64_t _slen = ({}).len; if (_slen < (int64_t){} || (uint64_t)_soff > (uint64_t)(_slen - (int64_t){})) {{ __builtin_trap(); }} memcpy(({}).data, ((const uint8_t*)(({}).ptr)) + (size_t)_soff * sizeof({}), sizeof({}) * {}); }}",
                    off_s, base_s, lanes, lanes, lhs, base_s, elem_c, elem_c, lanes
                );
            } else {
                let max_off = arr_len.saturating_sub(lanes);
                let _ = writeln!(
                    out,
                    "    {{ int64_t _soff = (int64_t)({}); if ((uint64_t)_soff > {}ULL) {{ __builtin_trap(); }} memcpy(({}).data, ((const uint8_t*)(({})->data)) + (size_t)_soff * sizeof({}), sizeof({}) * {}); }}",
                    off_s, max_off, lhs, base_s, elem_c, elem_c, lanes
                );
            }
        }
        SimdOp::MaskedLoad {
            base_ptr,
            offset,
            mask,
            default,
            arr_len,
            vec_ty,
        } => {
            let (elem, lanes) = vec_ty.simd_parts().expect("simd");
            let elem_c = c_type(elem);
            let base_s = emit_operand(base_ptr);
            let off_s = emit_operand(offset);
            let mask_s = emit_operand(mask);
            let def_s = emit_operand(default);
            let is_slice = matches!(
                operand_type(base_ptr, func, structs),
                Some(Type::Ref { inner, .. }) if matches!(inner.as_ref(), Type::Slice(_))
            );
            if is_slice {
                let _ = writeln!(
                    out,
                    "    {{ int64_t _soff = (int64_t)({}); int64_t _slen = ({}).len; if (_slen < (int64_t){} || (uint64_t)_soff > (uint64_t)(_slen - (int64_t){})) {{ __builtin_trap(); }} const uint8_t* _sb = ((const uint8_t*)(({}).ptr)) + (size_t)_soff * sizeof({}); for (size_t _si = 0; _si < {}; ++_si) {{ if (({}).data[_si]) {{ memcpy(&(({}).data[_si]), _sb + _si * sizeof({}), sizeof({})); }} else {{ ({}).data[_si] = ({}).data[_si]; }} }} }}",
                    off_s, base_s, lanes, lanes, base_s, elem_c, lanes, mask_s, lhs, elem_c, elem_c, lhs, def_s
                );
            } else {
                let max_off = arr_len.saturating_sub(lanes);
                let _ = writeln!(
                    out,
                    "    {{ int64_t _soff = (int64_t)({}); if ((uint64_t)_soff > {}ULL) {{ __builtin_trap(); }} const uint8_t* _sb = ((const uint8_t*)(({})->data)) + (size_t)_soff * sizeof({}); for (size_t _si = 0; _si < {}; ++_si) {{ if (({}).data[_si]) {{ memcpy(&(({}).data[_si]), _sb + _si * sizeof({}), sizeof({})); }} else {{ ({}).data[_si] = ({}).data[_si]; }} }} }}",
                    off_s, max_off, base_s, elem_c, lanes, mask_s, lhs, elem_c, elem_c, lhs, def_s
                );
            }
        }
        SimdOp::CpuFeature(_) => {
            let _ = writeln!(out, "    {} = false;", lhs);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_c_simd_store(
    out: &mut String,
    base_ptr: &Operand,
    offset: &Operand,
    mask: Option<&Operand>,
    value: &Operand,
    arr_len: usize,
    vec_ty: &Type,
    func: &MirFunction,
    structs: &HashMap<String, StructInfo>,
) {
    let (elem, lanes) = vec_ty.simd_parts().expect("simd");
    let elem_c = c_type(elem);
    let base_s = emit_operand(base_ptr);
    let off_s = emit_operand(offset);
    let val_s = emit_operand(value);
    let is_slice = matches!(
        operand_type(base_ptr, func, structs),
        Some(Type::Ref { inner, .. }) if matches!(inner.as_ref(), Type::Slice(_))
    );
    let ptr_setup = if is_slice {
        format!(
            "int64_t _soff = (int64_t)({}); int64_t _slen = ({}).len; if (_slen < (int64_t){} || (uint64_t)_soff > (uint64_t)(_slen - (int64_t){})) {{ __builtin_trap(); }} uint8_t* _sb = ((uint8_t*)(({}).ptr)) + (size_t)_soff * sizeof({});",
            off_s, base_s, lanes, lanes, base_s, elem_c
        )
    } else {
        let max_off = arr_len.saturating_sub(lanes);
        format!(
            "int64_t _soff = (int64_t)({}); if ((uint64_t)_soff > {}ULL) {{ __builtin_trap(); }} uint8_t* _sb = ((uint8_t*)(({})->data)) + (size_t)_soff * sizeof({});",
            off_s, max_off, base_s, elem_c
        )
    };
    if let Some(m_op) = mask {
        let mask_s = emit_operand(m_op);
        let _ = writeln!(
            out,
            "    {{ {} {} val_tmp = {}; for (size_t _si = 0; _si < {}; ++_si) {{ if (({}).data[_si]) {{ memcpy(_sb + _si * sizeof({}), &(val_tmp.data[_si]), sizeof({})); }} }} }}",
            ptr_setup,
            c_type(vec_ty),
            val_s,
            lanes,
            mask_s,
            elem_c,
            elem_c
        );
    } else {
        let _ = writeln!(
            out,
            "    {{ {} {} val_tmp = {}; memcpy(_sb, val_tmp.data, sizeof({}) * {}); }}",
            ptr_setup,
            c_type(vec_ty),
            val_s,
            elem_c,
            lanes
        );
    }
}

fn emit_place(place: &Place) -> String {
    match place {
        Place::Local(lid) => format!("_l{}", lid),
        Place::Static(name) => format!("ichor_static_{}", name),
        Place::Deref(lid) => format!("(*_l{})", lid),
        Place::Field {
            base,
            field,
            through_ptr,
            ..
        } => {
            if *through_ptr {
                format!("({})->{}", emit_place(base), field)
            } else {
                format!("({}).{}", emit_place(base), field)
            }
        }
        Place::Index {
            base,
            index,
            through_ptr,
            ..
        } => {
            if *through_ptr {
                format!("({})->data[{}]", emit_place(base), emit_operand(index))
            } else {
                format!("({}).data[{}]", emit_place(base), emit_operand(index))
            }
        }
    }
}

fn emit_operand(op: &Operand) -> String {
    match op {
        Operand::ConstInt(v, Type::I8) => format!("((int8_t){})", v),
        Operand::ConstInt(v, Type::U8) => format!("((uint8_t){})", *v as u8),
        Operand::ConstInt(v, Type::I16) => format!("((int16_t){})", v),
        Operand::ConstInt(v, Type::U16) => format!("((uint16_t){})", *v as u16),
        Operand::ConstInt(v, Type::I32) => {
            if *v == i32::MIN as i64 {
                "INT32_MIN".to_string()
            } else {
                format!("((int32_t){})", v)
            }
        }
        Operand::ConstInt(v, Type::U32) => format!("((uint32_t){}U)", *v as u32),
        Operand::ConstInt(v, Type::I64) => {
            if *v == i64::MIN {
                "INT64_MIN".to_string()
            } else {
                format!("((int64_t){}LL)", v)
            }
        }
        Operand::ConstInt(v, Type::U64) => format!("((uint64_t){}ULL)", *v as u64),
        Operand::ConstInt(v, _) => {
            if *v == i64::MIN {
                "INT64_MIN".to_string()
            } else {
                format!("((int64_t){}LL)", v)
            }
        }
        Operand::ConstFloat(f, Type::F32) => format!("((float){:.9e})", *f as f32),
        Operand::ConstFloat(f, _) => format!("{:.17e}", f),
        Operand::ConstBool(b) => if *b { "true" } else { "false" }.to_string(),
        Operand::ConstStr(s) => {
            let mut esc = String::with_capacity(s.len() + 8);
            for b in s.as_bytes() {
                match *b {
                    b'\\' => esc.push_str("\\\\"),
                    b'"' => esc.push_str("\\\""),
                    b'\n' => esc.push_str("\\n"),
                    b'\r' => esc.push_str("\\r"),
                    b'\t' => esc.push_str("\\t"),
                    0 => esc.push_str("\\0"),
                    0x20..=0x7E => esc.push(*b as char),
                    other => {
                        let _ = write!(esc, "\\x{:02x}", other);
                    }
                }
            }
            format!("((ichor_str_t){{ \"{}\", {}LL }})", esc, s.len())
        }
        Operand::ConstCStr(s) => {
            let mut esc = String::with_capacity(s.len() + 24);
            esc.push_str("((const uint8_t*)\"");
            for b in s.bytes() {
                match b {
                    b'\\' => esc.push_str("\\\\"),
                    b'"' => esc.push_str("\\\""),
                    b'\n' => esc.push_str("\\n"),
                    b'\r' => esc.push_str("\\r"),
                    b'\t' => esc.push_str("\\t"),
                    0 => esc.push_str("\\0"),
                    0x20..=0x7E => esc.push(b as char),
                    other => {
                        let _ = write!(esc, "\\x{:02x}", other);
                    }
                }
            }
            esc.push_str("\")");
            esc
        }
        Operand::FnAddr(name) => format!("((uintptr_t)&ichor_fn_{})", name),
        Operand::Unit => "0".to_string(),
        Operand::Copy(p) => emit_place(p),
        Operand::Move(lid) => format!("_l{}", lid),
    }
}

fn infer_operand_type(op: &Operand, func: &MirFunction) -> Type {
    match op {
        Operand::ConstInt(_, ty) | Operand::ConstFloat(_, ty) => ty.clone(),
        Operand::ConstBool(_) => Type::Bool,
        Operand::ConstStr(_) => Type::Str,
        Operand::ConstCStr(_) => Type::RawPtr {
            mutable: false,
            inner: Box::new(Type::U8),
        },
        Operand::FnAddr(_) => Type::FnPtr {
            params: Vec::new(),
            ret: Box::new(Type::Unit),
            effects: Vec::new(),
            is_unsafe: false,
            is_extern: false,
        },
        Operand::Unit => Type::Unit,
        Operand::Move(lid) | Operand::Copy(Place::Local(lid)) => func
            .locals
            .get(*lid)
            .map(|l| l.ty.clone())
            .unwrap_or(Type::I64),
        Operand::Copy(_) => Type::I64,
    }
}

fn probe_sanitizer_driver(driver: &str, sanitizer: SanitizerMode) -> bool {
    if crate::linker::find_in_path(driver).is_none() {
        return false;
    }
    let tmp_bin = std::env::temp_dir().join(format!(
        "ichor_san_probe_{}_{}_{}",
        std::process::id(),
        driver,
        sanitizer.as_str()
    ));
    let mut cmd = Command::new(driver);
    cmd.arg("-std=c11");
    for flag in sanitizer.compiler_flags() {
        cmd.arg(flag);
    }
    for flag in sanitizer.link_flags() {
        cmd.arg(flag);
    }
    if sanitizer == SanitizerMode::Thread {
        cmd.arg("-pthread");
    }
    cmd.args(["-x", "c", "-", "-o"]).arg(&tmp_bin);
    let compiled_ok = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .and_then(|mut child| {
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                let _ = stdin.write_all(b"int main(void) { return 0; }\n");
            }
            child.wait()
        })
        .map(|st| st.success())
        .unwrap_or(false);
    let ok = if compiled_ok {
        crate::command_status(
            Command::new(&tmp_bin)
                .env("ASAN_OPTIONS", "detect_leaks=0:abort_on_error=1")
                .env("UBSAN_OPTIONS", "halt_on_error=1")
                .env("TSAN_OPTIONS", "halt_on_error=1")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .map(|st| st.success())
        .unwrap_or(false)
    } else {
        false
    };
    let _ = std::fs::remove_file(&tmp_bin);
    ok
}

fn find_sanitizer_c_driver(sanitizer: SanitizerMode) -> &'static str {
    use std::sync::OnceLock;
    fn detect(sanitizer: SanitizerMode) -> &'static str {
        let candidates: &[&str] = match sanitizer {
            SanitizerMode::Thread => &["gcc", "clang", "cc"],
            _ => &["clang", "gcc", "cc"],
        };
        for candidate in candidates {
            if probe_sanitizer_driver(candidate, sanitizer) {
                return candidate;
            }
        }
        crate::linker::find_c_driver()
    }
    match sanitizer {
        SanitizerMode::None => crate::linker::find_c_driver(),
        SanitizerMode::Address => {
            static DRIVER: OnceLock<&'static str> = OnceLock::new();
            DRIVER.get_or_init(|| detect(SanitizerMode::Address))
        }
        SanitizerMode::Undefined => {
            static DRIVER: OnceLock<&'static str> = OnceLock::new();
            DRIVER.get_or_init(|| detect(SanitizerMode::Undefined))
        }
        SanitizerMode::AddressAndUndefined => {
            static DRIVER: OnceLock<&'static str> = OnceLock::new();
            DRIVER.get_or_init(|| detect(SanitizerMode::AddressAndUndefined))
        }
        SanitizerMode::Thread => {
            static DRIVER: OnceLock<&'static str> = OnceLock::new();
            DRIVER.get_or_init(|| detect(SanitizerMode::Thread))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn compile_via_c(
    mir: &MirProgram,
    output_path: &Path,
    opt_level: u8,
    overflow_checks: bool,
    target: &TargetConfig,
    resolved_linker: &crate::linker::ResolvedLinker,
    sanitizer: SanitizerMode,
    codegen_units: Option<usize>,
) -> Result<(u128, u128), Diagnostic> {
    compile_via_c_with_link_options(
        mir,
        output_path,
        opt_level,
        overflow_checks,
        target,
        resolved_linker,
        sanitizer,
        codegen_units,
        &crate::LinkOptions::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compile_via_c_with_link_options(
    mir: &MirProgram,
    output_path: &Path,
    opt_level: u8,
    overflow_checks: bool,
    target: &TargetConfig,
    resolved_linker: &crate::linker::ResolvedLinker,
    sanitizer: SanitizerMode,
    codegen_units: Option<usize>,
    link_options: &crate::LinkOptions,
) -> Result<(u128, u128), Diagnostic> {
    let codegen_start = std::time::Instant::now();

    let slices = RuntimeSlices::from_mir_for_c(mir);
    let opt_flag = match opt_level {
        0 => "-O0",
        1 => "-O1",
        2 => "-O2",
        _ => "-O3",
    };

    let compiler = if sanitizer.is_enabled() {
        find_sanitizer_c_driver(sanitizer)
    } else {
        crate::linker::find_c_driver()
    };

    let mut temp_guard = crate::cgu::TempFileGuard::new();
    let header_path = temp_guard.track(crate::cgu::unique_temp_path(output_path, "common.h"));
    let header_name = header_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("ichor_common.h")
        .to_string();

    let c_cgus = generate_c_cgus_with_opt(
        mir,
        overflow_checks,
        codegen_units,
        &header_name,
        opt_level >= 2,
    );

    std::fs::write(&header_path, &c_cgus.common_header).map_err(|e| {
        Diagnostic::error(
            "E0440",
            format!("failed to write temporary C header file: {}", e),
            Span::dummy(),
        )
    })?;

    let mut cgu_paths: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(c_cgus.cgu_sources.len());
    for idx in 0..c_cgus.cgu_sources.len() {
        let c_path = temp_guard.track(crate::cgu::unique_temp_path(
            output_path,
            &format!("cgu{}.c", idx),
        ));
        let o_path = temp_guard.track(crate::cgu::unique_temp_path(
            output_path,
            &format!("cgu{}.o", idx),
        ));
        cgu_paths.push((c_path, o_path));
    }

    let rt_cache_dir = default_c_runtime_cache_dir();

    type CguCompileResults = (
        Vec<Result<(), Diagnostic>>,
        Result<Option<PathBuf>, Diagnostic>,
        Result<Option<PathBuf>, Diagnostic>,
    );
    let (cgu_results, cached_rt_res, cached_eco_res): CguCompileResults =
        std::thread::scope(|s| {
            let cgu_handles: Vec<_> = c_cgus
                .cgu_sources
                .iter()
                .zip(cgu_paths.iter())
                .map(|(c_src, (c_path, o_path))| {
                    s.spawn(move || {
                        std::fs::write(c_path, c_src).map_err(|e| {
                            Diagnostic::error(
                                "E0440",
                                format!("failed to write temporary C file: {}", e),
                                Span::dummy(),
                            )
                        })?;

                        let mut compile_cmd = Command::new(compiler);
                        compile_cmd.arg("-std=c11").arg("-fwrapv").arg(opt_flag);
                        if let Some(cpu) = &target.target_cpu {
                            compile_cmd.arg(crate::host_target_cpu_flag(cpu));
                        }
                        for feat in &target.target_features {
                            if let Ok((enabled, _, clang_name)) = parse_target_feature(feat) {
                                if !clang_name.is_empty() {
                                    if enabled {
                                        compile_cmd.arg(format!("-m{}", clang_name));
                                    } else {
                                        compile_cmd.arg(format!("-mno-{}", clang_name));
                                    }
                                }
                            }
                        }
                        if target.fast_math {
                            compile_cmd.arg("-ffast-math");
                        } else {
                            compile_cmd.arg("-ffp-contract=off");
                        }
                        if slices.needs_sync || sanitizer == SanitizerMode::Thread {
                            compile_cmd.arg("-pthread");
                        }
                        for flag in sanitizer.compiler_flags() {
                            compile_cmd.arg(flag);
                        }
                        let compile_status = compile_cmd
                            .arg("-c")
                            .arg("-o")
                            .arg(o_path)
                            .arg(c_path)
                            .output();
                        let _ = std::fs::remove_file(c_path);

                        match compile_status {
                            Ok(out) if out.status.success() => Ok(()),
                            Ok(out) => Err(Diagnostic::error(
                                "E0441",
                                format!(
                                    "C backend compilation failed ({}): {}",
                                    compiler,
                                    String::from_utf8_lossy(&out.stderr)
                                ),
                                Span::dummy(),
                            )),
                            Err(e) => Err(Diagnostic::error(
                                "E0442",
                                format!("failed to invoke C compiler `{}`: {}", compiler, e),
                                Span::dummy(),
                            )),
                        }
                    })
                })
                .collect();

            let rt_handle = if slices.any() {
                let cache_dir_ref = &rt_cache_dir;
                Some(s.spawn(move || {
                    ensure_cached_c_runtime_in_dir(
                        slices,
                        compiler,
                        opt_level,
                        LtoMode::None,
                        target,
                        sanitizer,
                        cache_dir_ref,
                    )
                    .map(Some)
                }))
            } else {
                None
            };

            let eco_handle = if slices.needs_eco {
                let eco_platform = resolved_linker.platform;
                Some(s.spawn(move || {
                    crate::ecosystem_runtime_c::ensure_eco_runtime_static_lib(
                        Some(compiler),
                        opt_level,
                        target,
                        sanitizer,
                        eco_platform,
                    )
                    .map(Some)
                }))
            } else {
                None
            };

            let cgu_res: Vec<Result<(), Diagnostic>> = cgu_handles
                .into_iter()
                .map(|h| h.join().expect("C CGU compile thread panicked"))
                .collect();
            let rt_res = match rt_handle {
                Some(h) => h.join().expect("C runtime cache thread panicked"),
                None => Ok(None),
            };
            let eco_res = match eco_handle {
                Some(h) => h.join().expect("eco runtime cache thread panicked"),
                None => Ok(None),
            };
            (cgu_res, rt_res, eco_res)
        });

    let _ = std::fs::remove_file(&header_path);
    for res in cgu_results {
        res?;
    }
    let cached_rt_obj = cached_rt_res?;
    let cached_eco_lib = cached_eco_res?;
    let codegen_us = codegen_start.elapsed().as_micros();

    let link_start = std::time::Instant::now();
    // When a sanitizer is enabled, use the same C compiler driver (and its
    // native default linker, matching `probe_sanitizer_driver`) for both
    // compilation and linking so the sanitizer runtime libraries match.
    let link_driver = if sanitizer.is_enabled() {
        compiler
    } else {
        crate::linker::find_link_driver(resolved_linker)
    };
    let mut link_cmd = Command::new(link_driver);
    if !sanitizer.is_enabled() {
        let link_args = resolved_linker
            .build_driver_link_args(link_driver, crate::linker::default_link_threads());
        for arg in &link_args {
            link_cmd.arg(arg);
        }
    }
    for flag in sanitizer.link_flags() {
        link_cmd.arg(flag);
    }
    for (_, o_path) in &cgu_paths {
        link_cmd.arg(o_path);
    }
    if let Some(ref rt_obj) = cached_rt_obj {
        link_cmd.arg(rt_obj);
    }
    if let Some(ref eco_lib) = cached_eco_lib {
        link_cmd.arg(eco_lib);
    }
    if (slices.needs_sync
        || slices.needs_rt
        || slices.needs_eco
        || sanitizer == SanitizerMode::Thread)
        && resolved_linker.platform != crate::linker::TargetPlatform::Windows
    {
        link_cmd.arg("-pthread");
    }
    let mut has_lm = false;
    if slices.needs_eco {
        for flag in resolved_linker.build_eco_link_args() {
            if flag == "-lm" {
                has_lm = true;
            }
            link_cmd.arg(flag);
        }
    }
    if !has_lm && resolved_linker.platform != crate::linker::TargetPlatform::Windows {
        link_cmd.arg("-lm");
    }
    link_options.apply_to_command(&mut link_cmd);
    let link_status = link_cmd.arg("-o").arg(output_path).output();
    let link_us = link_start.elapsed().as_micros();
    drop(temp_guard);

    match link_status {
        Ok(out) if out.status.success() => Ok((codegen_us, link_us)),
        Ok(out) => Err(Diagnostic::error(
            "E0441",
            format!(
                "C backend linking failed ({} with {}): {}",
                link_driver,
                resolved_linker.display_name,
                String::from_utf8_lossy(&out.stderr)
            ),
            Span::dummy(),
        )),
        Err(e) => Err(Diagnostic::error(
            "E0442",
            format!("failed to invoke C linker driver `{}`: {}", link_driver, e),
            Span::dummy(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_multi_fn_c_mir() -> MirProgram {
        let mut functions = Vec::new();
        for i in 0..6 {
            let stmts = if i + 1 < 6 {
                vec![MirStmt::Call {
                    dest: Some(0),
                    callee: format!("step_{}", i + 1),
                    args: vec![Operand::Copy(Place::Local(1))],
                }]
            } else {
                vec![MirStmt::Assign(
                    Place::Local(0),
                    Rvalue::Use(Operand::Copy(Place::Local(1))),
                )]
            };
            functions.push(MirFunction {
                name: format!("step_{}", i),
                params: vec![1],
                return_type: Type::I64,
                multiversion: None,
                fast_math: false,
                locals: vec![
                    LocalDecl {
                        id: 0,
                        name: "_ret".to_string(),
                        ty: Type::I64,
                        alias: AliasMeta::default(),
                    },
                    LocalDecl {
                        id: 1,
                        name: "x".to_string(),
                        ty: Type::I64,
                        alias: AliasMeta::default(),
                    },
                ],
                blocks: vec![BasicBlock {
                    id: 0,
                    stmts,
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                }],
            });
        }
        functions.push(MirFunction {
            name: "main".to_string(),
            params: Vec::new(),
            return_type: Type::I64,
            multiversion: None,
            fast_math: false,
            locals: vec![LocalDecl {
                id: 0,
                name: "_ret".to_string(),
                ty: Type::I64,
                alias: AliasMeta::default(),
            }],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Call {
                    dest: Some(0),
                    callee: "step_0".to_string(),
                    args: vec![Operand::ConstInt(10, Type::I64)],
                }],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        });

        MirProgram {
            structs: Vec::new(),
            layouts: HashMap::new(),
            extern_fns: Vec::new(),
            statics: vec![MirStatic {
                name: "GLOBAL_X".to_string(),
                mutable: true,
                ty: Type::I64,
                init_int: 99,
                init_float: 0.0,
                init_bool: false,
            }],
            functions,
        }
    }

    #[test]
    fn parallel_c_cgus_share_header_and_define_statics_only_in_cgu0() {
        let mir = make_multi_fn_c_mir();
        let out = generate_c_cgus(&mir, false, Some(3), "shared_test.h");
        assert_eq!(out.cgu_sources.len(), 3);

        // Common header declares extern static and forward-declares all user functions
        assert!(out
            .common_header
            .contains("extern int64_t ichor_static_GLOBAL_X;"));
        for i in 0..6 {
            assert!(out
                .common_header
                .contains(&format!("int64_t ichor_fn_step_{}(int64_t _l1);", i)));
        }
        assert!(out.common_header.contains("int64_t ichor_fn_main(void);"));

        // CGU 0 defines the static and main()
        assert!(out.cgu_sources[0].contains("#include \"shared_test.h\""));
        assert!(out.cgu_sources[0].contains("int64_t ichor_static_GLOBAL_X = 99;"));
        assert!(out.cgu_sources[0].contains("int main("));

        // Non-zero CGUs include the common header but do NOT define statics or main()
        for (idx, src) in out.cgu_sources.iter().enumerate().skip(1) {
            assert!(src.contains("#include \"shared_test.h\""));
            assert!(
                !src.contains("ichor_static_GLOBAL_X ="),
                "CGU {} must not define statics",
                idx
            );
            assert!(
                !src.contains("int main("),
                "CGU {} must not define main()",
                idx
            );
        }
    }

    #[test]
    fn c_codegen_omits_conflicting_stdlib_extern_prototypes_across_all_modes() {
        let mir = MirProgram {
            structs: Vec::new(),
            layouts: HashMap::new(),
            extern_fns: vec![
                MirExternFn {
                    abi: "C".to_string(),
                    name: "labs".to_string(),
                    params: vec![Type::I64],
                    return_type: Type::I64,
                },
                MirExternFn {
                    abi: "C".to_string(),
                    name: "llabs".to_string(),
                    params: vec![Type::I64],
                    return_type: Type::I64,
                },
                MirExternFn {
                    abi: "C".to_string(),
                    name: "custom_ffi_add".to_string(),
                    params: vec![Type::I64, Type::I64],
                    return_type: Type::I64,
                },
            ],
            statics: Vec::new(),
            functions: vec![MirFunction {
                name: "main".to_string(),
                params: Vec::new(),
                return_type: Type::I64,
                fast_math: false,
                multiversion: None,
                locals: vec![
                    LocalDecl {
                        id: 0,
                        name: "_ret".to_string(),
                        ty: Type::I64,
                        alias: AliasMeta::default(),
                    },
                    LocalDecl {
                        id: 1,
                        name: "a".to_string(),
                        ty: Type::I64,
                        alias: AliasMeta::default(),
                    },
                ],
                blocks: vec![BasicBlock {
                    id: 0,
                    stmts: vec![
                        MirStmt::Call {
                            dest: Some(1),
                            callee: "labs".to_string(),
                            args: vec![Operand::ConstInt(-42, Type::I64)],
                        },
                        MirStmt::Call {
                            dest: Some(0),
                            callee: "custom_ffi_add".to_string(),
                            args: vec![
                                Operand::Copy(Place::Local(1)),
                                Operand::ConstInt(1, Type::I64),
                            ],
                        },
                    ],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                }],
            }],
        };

        // 1. Single-file C backend
        let single_c = generate_c(&mir);
        assert!(
            !single_c.contains("extern int64_t labs(int64_t);"),
            "single-file C codegen must not redeclare <stdlib.h> labs"
        );
        assert!(
            !single_c.contains("extern int64_t llabs(int64_t);"),
            "single-file C codegen must not redeclare <stdlib.h> llabs"
        );
        assert!(
            single_c.contains("extern int64_t custom_ffi_add(int64_t, int64_t);"),
            "single-file C codegen must emit prototype for non-stdlib extern FFI"
        );
        assert!(
            single_c.contains("labs("),
            "single-file C codegen must still emit direct call to labs"
        );

        // 2. Multi-CGU C backend (.common.h)
        let cgus = generate_c_cgus(&mir, false, Some(2), "common.h");
        assert!(
            !cgus.common_header.contains("extern int64_t labs(int64_t);"),
            "multi-CGU common header must not redeclare <stdlib.h> labs"
        );
        assert!(
            !cgus.common_header.contains("extern int64_t llabs(int64_t);"),
            "multi-CGU common header must not redeclare <stdlib.h> llabs"
        );
        assert!(
            cgus.common_header
                .contains("extern int64_t custom_ffi_add(int64_t, int64_t);"),
            "multi-CGU common header must emit prototype for non-stdlib extern FFI"
        );

        // 3. Single-module hybrid-link C backend
        let hybrid_c = generate_module_c(&mir, &[], false);
        assert!(
            !hybrid_c.contains("extern int64_t labs(int64_t);"),
            "hybrid-link C codegen must not redeclare <stdlib.h> labs"
        );
        assert!(
            !hybrid_c.contains("extern int64_t llabs(int64_t);"),
            "hybrid-link C codegen must not redeclare <stdlib.h> llabs"
        );
        assert!(
            hybrid_c.contains("extern int64_t custom_ffi_add(int64_t, int64_t);"),
            "hybrid-link C codegen must emit prototype for non-stdlib extern FFI"
        );
    }

    #[test]
    fn cached_c_runtime_reuses_object_and_keys_by_flags() {
        let cache_dir = crate::cgu::unique_temp_path(
            &std::env::temp_dir().join("ichor_c_rt_cache_unit_test"),
            "dir",
        );
        let slices = RuntimeSlices {
            needs_sys: false,
            needs_sync: false,
            needs_eco: false,
            needs_rt: true,
        };
        let compiler = crate::linker::find_c_driver();
        let target = TargetConfig::default();

        let p1 = ensure_cached_c_runtime_in_dir(
            slices,
            compiler,
            2,
            LtoMode::None,
            &target,
            SanitizerMode::None,
            &cache_dir,
        )
        .expect("first runtime build should succeed");
        assert!(p1.exists());
        let mtime1 = std::fs::metadata(&p1).unwrap().modified().unwrap();

        // Second call with identical parameters must hit the cache (same path, unchanged mtime)
        let p2 = ensure_cached_c_runtime_in_dir(
            slices,
            compiler,
            2,
            LtoMode::None,
            &target,
            SanitizerMode::None,
            &cache_dir,
        )
        .expect("second runtime lookup should hit cache");
        assert_eq!(p1, p2);
        let mtime2 = std::fs::metadata(&p2).unwrap().modified().unwrap();
        assert_eq!(mtime1, mtime2);

        // Changing opt_level must produce a distinct cache entry
        let p3 = ensure_cached_c_runtime_in_dir(
            slices,
            compiler,
            0,
            LtoMode::None,
            &target,
            SanitizerMode::None,
            &cache_dir,
        )
        .expect("opt_level=0 runtime build should succeed");
        assert_ne!(p1, p3);
        assert!(p3.exists());

        // Changing target / sanitizer must produce distinct cache keys
        let k_default = crate::c_runtime_cache::compute_runtime_cache_key(
            "src",
            compiler,
            2,
            LtoMode::None,
            &target,
            SanitizerMode::None,
            false,
        );
        let k_san = crate::c_runtime_cache::compute_runtime_cache_key(
            "src",
            compiler,
            2,
            LtoMode::None,
            &target,
            SanitizerMode::Address,
            false,
        );
        let mut target_fm = target.clone();
        target_fm.fast_math = true;
        let k_fm = crate::c_runtime_cache::compute_runtime_cache_key(
            "src",
            compiler,
            2,
            LtoMode::None,
            &target_fm,
            SanitizerMode::None,
            false,
        );
        assert_ne!(k_default, k_san);
        assert_ne!(k_default, k_fm);

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn compile_via_c_multi_cgu_links_and_runs_executable() {
        let mir = make_multi_fn_c_mir();
        let resolved = crate::linker::resolve_linker(None).expect("resolve host linker");
        let out_bin = crate::cgu::unique_temp_path(
            &std::env::temp_dir().join("ichor_c_multi_cgu_bin"),
            "exe",
        );

        let result = compile_via_c(
            &mir,
            &out_bin,
            2,
            false,
            &TargetConfig::default(),
            &resolved,
            SanitizerMode::None,
            Some(3),
        );
        assert!(result.is_ok(), "multi-CGU C compile failed: {:?}", result.err());
        let status = crate::command_status(&mut Command::new(&out_bin))
            .expect("run multi-CGU C executable");
        assert_eq!(status.code(), Some(10));
        let _ = std::fs::remove_file(&out_bin);
    }

    #[test]
    fn multi_cgu_release_emits_small_helpers_static_inline_and_keeps_addr_taken_external() {
        let mut mir = make_multi_fn_c_mir();
        // Take the address of `step_0` inside `main` so `step_0` must remain external while `step_1..step_5` inline.
        if let Some(main_fn) = mir.functions.iter_mut().find(|f| f.name == "main") {
            let fn_ptr_local = main_fn.locals.len();
            main_fn.locals.push(LocalDecl {
                id: fn_ptr_local,
                name: "_fp".to_string(),
                ty: Type::U64,
                alias: Default::default(),
            });
            main_fn.blocks[0].stmts.insert(
                0,
                MirStmt::Assign(
                    Place::Local(fn_ptr_local),
                    Rvalue::Use(Operand::FnAddr("step_0".to_string())),
                ),
            );
        }

        let out = generate_c_cgus_with_opt(&mir, false, Some(3), "shared_opt.h", true);
        assert_eq!(out.cgu_sources.len(), 3);
        assert!(
            out.common_header
                .contains("static inline int64_t ichor_fn_step_1(int64_t _l1) {"),
            "small non-address-taken helper `step_1` must be emitted static inline in common.h"
        );
        assert!(
            !out.common_header
                .contains("static inline int64_t ichor_fn_step_0("),
            "address-taken function `step_0` must NOT be emitted static inline"
        );
        assert!(
            !out.common_header
                .contains("static inline int64_t ichor_fn_main("),
            "`main` must NOT be emitted static inline"
        );
        for src in &out.cgu_sources {
            assert!(
                !src.contains("int64_t ichor_fn_step_1(int64_t _l1) {"),
                "static inline helper `step_1` must not be duplicated in CGU .c files"
            );
        }
    }

    #[test]
    fn multi_cgu_release_emits_poll_trampolines_before_static_inline_helpers() {
        let mut mir = make_multi_fn_c_mir();
        // Have small helper `step_1` reference an async poll trampoline.
        if let Some(step1) = mir.functions.iter_mut().find(|f| f.name == "step_1") {
            let tmp = step1.locals.len();
            step1.locals.push(LocalDecl {
                id: tmp,
                name: "_tramp".to_string(),
                ty: Type::U64,
                alias: Default::default(),
            });
            step1.blocks[0].stmts.insert(
                0,
                MirStmt::Call {
                    dest: Some(tmp),
                    callee: "__ichor_fn_addr___poll_worker".to_string(),
                    args: vec![],
                },
            );
        }

        let out = generate_c_cgus_with_opt(&mir, false, Some(3), "shared_opt.h", true);
        let tramp_pos = out
            .common_header
            .find("static __attribute__((unused)) int64_t __ichor_poll_tramp_worker(")
            .expect("poll trampoline must be emitted in common.h");
        let helper_pos = out
            .common_header
            .find("static inline int64_t ichor_fn_step_1(int64_t _l1) {")
            .expect("small helper `step_1` must be emitted static inline in common.h");
        assert!(
            tramp_pos < helper_pos,
            "poll trampoline must appear before static inline helper definition in common.h"
        );
    }
}
