use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use ichor_ast::{BinaryOp, UnaryOp};
use ichor_mir::*;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{StructInfo, Type};

use crate::{parse_target_feature, SanitizerMode, TargetConfig};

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

pub(crate) fn program_uses_std_rt_intrinsics(mir: &MirProgram) -> bool {
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    if callee.starts_with("rt_env_")
                        || callee.starts_with("rt_fs_")
                        || callee.starts_with("rt_proc_")
                    {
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

/// Generates strict, zero-cost C11 source code from Ichor MIR.
pub fn generate_c(mir: &MirProgram) -> String {
    generate_c_with_options(mir, false)
}

/// Generates strict C11 source code from Ichor MIR, optionally emitting
/// overflow-checked integer arithmetic traps.
pub fn generate_c_with_options(mir: &MirProgram, overflow_checks: bool) -> String {
    let needs_sys = program_uses_sys_intrinsics(mir);
    let needs_sync = program_uses_sync_intrinsics(mir);
    let needs_std_rt = program_uses_std_rt_intrinsics(mir);
    let needs_rt = program_uses_rt_bridge(mir);
    let needs_eco = program_uses_eco_intrinsics(mir);
    let mut out = String::with_capacity(
        if needs_sys || needs_sync || needs_std_rt || needs_eco || needs_rt {
            32768
        } else {
            8192
        },
    );
    if needs_sys {
        out.push_str(crate::sys_runtime_c::SYS_RUNTIME_HEADERS);
    } else if needs_sync {
        out.push_str(crate::sync_runtime_c::SYNC_RUNTIME_HEADERS);
    } else if needs_eco {
        out.push_str(crate::ecosystem_runtime_c::ECO_RUNTIME_HEADERS);
    }
    if needs_std_rt {
        out.push_str(crate::std_runtime_c::STD_RUNTIME_HEADERS);
    }
    out.push_str("#include <stdint.h>\n");
    out.push_str("#include <stdbool.h>\n");
    out.push_str("#include <stdio.h>\n");
    out.push_str("#include <stdlib.h>\n");
    out.push_str("#include <string.h>\n\n");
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
    out.push_str("static inline void ichor_panic(void) { fprintf(stderr, \"explicit panic\\n\"); exit(101); }\n");
    // Isolated low-level heap memory intrinsics (used exclusively by std/alloc/allocator.ichor)
    out.push_str("static inline uint64_t ichor_mem_alloc(int64_t size, int64_t align) {\n");
    out.push_str("    (void)align;\n");
    out.push_str("    if (size <= 0) return 0;\n");
    out.push_str("    void* p = malloc((size_t)size);\n");
    out.push_str("    return (uint64_t)(uintptr_t)p;\n");
    out.push_str("}\n");
    out.push_str("static inline uint64_t ichor_mem_realloc(uint64_t ptr, int64_t old_size, int64_t new_size, int64_t align) {\n");
    out.push_str("    (void)old_size; (void)align;\n");
    out.push_str("    if (new_size <= 0) return 0;\n");
    out.push_str("    void* p = realloc((void*)(uintptr_t)ptr, (size_t)new_size);\n");
    out.push_str("    return (uint64_t)(uintptr_t)p;\n");
    out.push_str("}\n");
    out.push_str("static inline void ichor_mem_dealloc(uint64_t ptr, int64_t size, int64_t align) {\n");
    out.push_str("    (void)size; (void)align;\n");
    out.push_str("    if (ptr != 0) free((void*)(uintptr_t)ptr);\n");
    out.push_str("}\n");
    out.push_str("static inline int64_t ichor_mem_read_i64(uint64_t ptr, int64_t idx) {\n");
    out.push_str("    return ((const int64_t*)(uintptr_t)ptr)[idx];\n");
    out.push_str("}\n");
    out.push_str("static inline void ichor_mem_write_i64(uint64_t ptr, int64_t idx, int64_t val) {\n");
    out.push_str("    ((int64_t*)(uintptr_t)ptr)[idx] = val;\n");
    out.push_str("}\n");
    out.push_str("static inline uint64_t ichor_mem_read_u64(uint64_t ptr, int64_t idx) {\n");
    out.push_str("    return ((const uint64_t*)(uintptr_t)ptr)[idx];\n");
    out.push_str("}\n");
    out.push_str("static inline void ichor_mem_write_u64(uint64_t ptr, int64_t idx, uint64_t val) {\n");
    out.push_str("    ((uint64_t*)(uintptr_t)ptr)[idx] = val;\n");
    out.push_str("}\n");
    out.push_str("static inline int64_t ichor_mem_read_u8(uint64_t ptr, int64_t idx) {\n");
    out.push_str("    return (int64_t)((const uint8_t*)(uintptr_t)ptr)[idx];\n");
    out.push_str("}\n");
    out.push_str("static inline void ichor_mem_write_u8(uint64_t ptr, int64_t idx, int64_t val) {\n");
    out.push_str("    ((uint8_t*)(uintptr_t)ptr)[idx] = (uint8_t)val;\n");
    out.push_str("}\n");
    out.push_str("static inline void ichor_mem_copy_bytes(uint64_t dst, uint64_t src, int64_t len) {\n");
    out.push_str("    if (len > 0) memmove((void*)(uintptr_t)dst, (const void*)(uintptr_t)src, (size_t)len);\n");
    out.push_str("}\n");
    out.push_str("static inline void ichor_mem_zero_bytes(uint64_t dst, int64_t len) {\n");
    out.push_str("    if (len > 0) memset((void*)(uintptr_t)dst, 0, (size_t)len);\n");
    out.push_str("}\n\n");
    if needs_sys {
        out.push_str(crate::sys_runtime_c::SYS_RUNTIME_BODY);
        out.push('\n');
    }
    if needs_sync {
        out.push_str(crate::sync_runtime_c::SYNC_RUNTIME_BODY);
        out.push('\n');
    }
    if needs_std_rt {
        out.push_str(crate::std_runtime_c::STD_RUNTIME_BODY);
        out.push('\n');
    }
    if needs_eco {
        out.push_str(crate::ecosystem_runtime_c::ECO_RUNTIME_BODY);
        out.push('\n');
    }
    if needs_rt {
        out.push_str(crate::rt_bridge_c::RT_BRIDGE_C);
        out.push('\n');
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
    for ef in &mir.extern_fns {
        if needs_rt && ef.name.starts_with("ichor_rt_") {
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
            ef.params
                .iter()
                .map(c_type)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(out, "extern {} {}({});", ret, ef.name, params);
    }
    if !mir.extern_fns.is_empty() {
        out.push('\n');
    }

    // Forward declare all user functions
    for func in &mir.functions {
        emit_fn_sig(&mut out, func);
        out.push_str(";\n");
    }
    out.push('\n');

    // Emit typed pthread trampolines for `spawn_scoped` and `spawn_detached`
    let mut fn_param_tys: HashMap<String, Type> = HashMap::new();
    for func in &mir.functions {
        if let Some(&pid) = func.params.first() {
            fn_param_tys.insert(func.name.clone(), func.locals[pid].ty.clone());
        }
    }
    let mut emitted_tramps = std::collections::HashSet::new();
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    let worker = callee
                        .strip_prefix("sync_scope_spawn_typed::")
                        .or_else(|| callee.strip_prefix("sync_detached_spawn_typed::"));
                    if let Some(wname) = worker {
                        if emitted_tramps.insert(wname.to_string()) {
                            if let Some(pty) = fn_param_tys.get(wname) {
                                let cty = c_type(pty);
                                let _ = writeln!(
                                    out,
                                    "static void* __ichor_tramp_{}(void* __raw) {{",
                                    wname
                                );
                                let _ = writeln!(out, "    {} __val = *({}*)__raw;", cty, cty);
                                out.push_str("    free(__raw);\n");
                                let _ = writeln!(out, "    ichor_fn_{}(__val);", wname);
                                out.push_str("    return NULL;\n}\n\n");
                            }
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
        if needs_std_rt || needs_rt || needs_sys {
            out.push_str("int main(int argc, char** argv) {\n");
            if needs_std_rt {
                out.push_str("    ichor_rt_g_argc = argc;\n");
                out.push_str("    ichor_rt_g_argv = argv;\n");
            }
            if needs_rt {
                out.push_str("    ichor_rt_init_args(argc, argv);\n");
            }
            if needs_sys {
                out.push_str("    ichor_saved_argc = argc;\n");
                out.push_str("    ichor_saved_argv = argv;\n");
            }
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
        Type::FnPtr { .. } => "fnptr".into(),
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
        Type::FnPtr { .. } => "uintptr_t".into(),
        Type::Generic { .. }
        | Type::Tuple(_)
        | Type::Slice(_)
        | Type::TypeParam(_) => "void*".into(),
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
    fn_param_tys: &HashMap<String, Type>,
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
                    out.push_str("    __builtin_unreachable();\n");
                }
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
        Type::Array { elem, len } => {
            if elem.needs_drop(structs) {
                for i in 0..*len {
                    emit_drop_code(out, &format!("({}).data[{}]", expr, i), elem, structs);
                }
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
    fn_param_tys: &HashMap<String, Type>,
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
                    let _ = writeln!(
                        out,
                        "    _l{} = (uint64_t)(uintptr_t)&ichor_fn_{};",
                        d, target_fn
                    );
                }
                return;
            }
            if let Some(wname) = callee.strip_prefix("sync_scope_spawn_typed::") {
                if args.len() == 2 {
                    if let Some(pty) = fn_param_tys.get(wname) {
                        let cty = c_type(pty);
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
                    }
                }
                return;
            }
            if let Some(wname) = callee.strip_prefix("sync_detached_spawn_typed::") {
                if args.len() == 1 {
                    if let Some(pty) = fn_param_tys.get(wname) {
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
                                "    {{ {}* __cbox = ({}*)malloc(sizeof({})); *__cbox = {}; _l{} = ichor_sync_chan_send({}, (int64_t)(uintptr_t)__cbox); }}",
                                cty,
                                cty,
                                cty,
                                val_expr,
                                d,
                                emit_operand(&args[0])
                            );
                        } else {
                            let _ = writeln!(
                                out,
                                "    {{ {}* __cbox = ({}*)malloc(sizeof({})); *__cbox = {}; ichor_sync_chan_send({}, (int64_t)(uintptr_t)__cbox); }}",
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
            let cname = match callee.as_str() {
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
                "mem_alloc" => "ichor_mem_alloc".to_string(),
                "mem_realloc" => "ichor_mem_realloc".to_string(),
                "mem_dealloc" => "ichor_mem_dealloc".to_string(),
                "mem_read_i64" => "ichor_mem_read_i64".to_string(),
                "mem_write_i64" => "ichor_mem_write_i64".to_string(),
                "mem_read_u64" => "ichor_mem_read_u64".to_string(),
                "mem_write_u64" => "ichor_mem_write_u64".to_string(),
                "mem_read_u8" => "ichor_mem_read_u8".to_string(),
                "mem_write_u8" => "ichor_mem_write_u8".to_string(),
                "mem_copy_bytes" => "ichor_mem_copy_bytes".to_string(),
                "mem_zero_bytes" => "ichor_mem_zero_bytes".to_string(),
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
            let arg_str: Vec<String> = args.iter().map(emit_operand).collect();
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
                    if overflow_checks && matches!(op, UnaryOp::Neg) {
                        if let Some(ty) = operand_type(inner, func, structs) {
                            if ty.is_integer() {
                                let cty = c_type(&ty);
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
                        UnaryOp::Not => "!",
                        UnaryOp::BitNot => "~",
                    };
                    let _ = writeln!(out, "    {} = ({}{});", lhs, op_s, emit_operand(inner));
                }
                Rvalue::Binary(op, l, r) => {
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
                Rvalue::SimdOp(_) => {
                    let _ = writeln!(out, "    /* SIMD requires --backend=llvm */");
                }
            }
        }
        MirStmt::SimdStore { .. } => {
            let _ = writeln!(out, "    /* SIMD store requires --backend=llvm */");
        }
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
        Operand::ConstInt(v, Type::I32) => format!("((int32_t){})", v),
        Operand::ConstInt(v, Type::U32) => format!("((uint32_t){}U)", *v as u32),
        Operand::ConstInt(v, Type::I64) => format!("((int64_t){}LL)", v),
        Operand::ConstInt(v, Type::U64) => format!("((uint64_t){}ULL)", *v as u64),
        Operand::ConstInt(v, _) => format!("((int64_t){}LL)", v),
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
        Command::new(&tmp_bin)
            .env("ASAN_OPTIONS", "detect_leaks=0:abort_on_error=1")
            .env("UBSAN_OPTIONS", "halt_on_error=1")
            .env("TSAN_OPTIONS", "halt_on_error=1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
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

pub fn compile_via_c(
    mir: &MirProgram,
    output_path: &Path,
    opt_level: u8,
    overflow_checks: bool,
    target: &TargetConfig,
    resolved_linker: &crate::linker::ResolvedLinker,
    sanitizer: SanitizerMode,
) -> Result<(u128, u128), Diagnostic> {
    for func in &mir.functions {
        if func.multiversion.is_some()
            || matches!(func.return_type, Type::Simd { .. })
            || func.locals.iter().any(|l| matches!(l.ty, Type::Simd { .. }))
        {
            return Err(Diagnostic::error(
                "E0404",
                "C backend does not support portable `Simd<T, N>` or `#[multiversion]`; use `--backend=llvm` or `--backend=auto`",
                Span::dummy(),
            ));
        }
    }
    let codegen_start = std::time::Instant::now();
    let c_src = generate_c_with_options(mir, overflow_checks);
    let tmp_c = output_path.with_extension("ichor.c");
    let tmp_o = output_path.with_extension("ichor.o");
    std::fs::write(&tmp_c, &c_src).map_err(|e| {
        Diagnostic::error(
            "E0401",
            format!("failed to write temporary C file: {}", e),
            Span::dummy(),
        )
    })?;

    let opt_flag = match opt_level {
        0 => "-O0",
        1 => "-O1",
        2 => "-O2",
        _ => "-O3",
    };

    let uses_sync = program_uses_sync_intrinsics(mir);
    let uses_eco = program_uses_eco_intrinsics(mir);
    let compiler = if sanitizer.is_enabled() {
        find_sanitizer_c_driver(sanitizer)
    } else {
        crate::linker::find_c_driver()
    };
    let mut compile_cmd = Command::new(compiler);
    compile_cmd.arg("-std=c11").arg("-fwrapv").arg(opt_flag);
    if let Some(cpu) = &target.target_cpu {
        compile_cmd.arg(format!("-march={}", cpu));
    }
    for feat in &target.target_features {
        if let Ok((enabled, _, clang_name)) = parse_target_feature(feat) {
            if enabled {
                compile_cmd.arg(format!("-m{}", clang_name));
            } else {
                compile_cmd.arg(format!("-mno-{}", clang_name));
            }
        }
    }
    if target.fast_math {
        compile_cmd.arg("-ffast-math");
    } else {
        compile_cmd.arg("-ffp-contract=off");
    }
    if uses_sync || sanitizer == SanitizerMode::Thread {
        compile_cmd.arg("-pthread");
    }
    for flag in sanitizer.compiler_flags() {
        compile_cmd.arg(flag);
    }
    let compile_status = compile_cmd.arg("-c").arg("-o").arg(&tmp_o).arg(&tmp_c).output();
    let _ = std::fs::remove_file(&tmp_c);
    let codegen_us = codegen_start.elapsed().as_micros();

    match compile_status {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            let _ = std::fs::remove_file(&tmp_o);
            return Err(Diagnostic::error(
                "E0402",
                format!(
                    "C backend compilation failed ({}): {}",
                    compiler,
                    String::from_utf8_lossy(&out.stderr)
                ),
                Span::dummy(),
            ));
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_o);
            return Err(Diagnostic::error(
                "E0403",
                format!("failed to invoke C compiler `{}`: {}", compiler, e),
                Span::dummy(),
            ));
        }
    }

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
    link_cmd.arg(&tmp_o);
    if uses_sync || sanitizer == SanitizerMode::Thread {
        link_cmd.arg("-pthread");
    }
    if uses_eco {
        link_cmd.arg("-ldl").arg("-lm");
    } else if sanitizer.is_enabled() {
        link_cmd.arg("-lm");
    }
    let link_status = link_cmd.arg("-o").arg(output_path).output();
    let link_us = link_start.elapsed().as_micros();
    let _ = std::fs::remove_file(&tmp_o);

    match link_status {
        Ok(out) if out.status.success() => Ok((codegen_us, link_us)),
        Ok(out) => Err(Diagnostic::error(
            "E0402",
            format!(
                "C backend linking failed ({} with {}): {}",
                link_driver,
                resolved_linker.display_name,
                String::from_utf8_lossy(&out.stderr)
            ),
            Span::dummy(),
        )),
        Err(e) => Err(Diagnostic::error(
            "E0403",
            format!("failed to invoke C linker driver `{}`: {}", link_driver, e),
            Span::dummy(),
        )),
    }
}
