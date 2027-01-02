use std::collections::{BTreeMap, BTreeSet, HashSet};

use ichor_ast::{Block, EnumVariantInit, Expr, ExprKind, Item, Stmt, StmtKind, TypeExpr, TypeExprKind};
use ichor_span::{Diagnostic, Span};

use crate::{HostCapability, PackageGraph, ResolvedPackage};

/// Maps a built-in privileged runtime intrinsic call (`sys_*`, `rt_*`, `ichor_rt_*`, `eco_*`)
/// to the required `HostCapability`.
///
/// Pure memory, computation, and formatting/panic helpers (`mem_*`, `rt_panic_str`,
/// `ichor_rt_alloc`, `print_i64`, etc.) do not require a host capability and return `None`.
pub fn intrinsic_required_capability(name: &str) -> Option<HostCapability> {
    if name.starts_with("sys_") {
        return sys_intrinsic_required_capability(name);
    }
    if name.starts_with("rt_") {
        return rt_intrinsic_required_capability(name);
    }
    if name.starts_with("ichor_rt_") {
        return ichor_rt_intrinsic_required_capability(name);
    }
    if name.starts_with("eco_") {
        return eco_intrinsic_required_capability(name);
    }
    None
}

fn rt_intrinsic_required_capability(name: &str) -> Option<HostCapability> {
    // Pure panic / formatting helpers require no host capability.
    if matches!(name, "rt_panic_str") {
        return None;
    }
    if name.starts_with("rt_fs_") {
        return Some(HostCapability::Fs);
    }
    if name.starts_with("rt_proc_") {
        return Some(HostCapability::Process);
    }
    if name.starts_with("rt_env_") {
        return Some(HostCapability::Env);
    }
    Some(HostCapability::Sys)
}

fn ichor_rt_intrinsic_required_capability(name: &str) -> Option<HostCapability> {
    // Pure memory, C-string inspection, and panic helpers require no host capability.
    if matches!(
        name,
        "ichor_rt_alloc"
            | "ichor_rt_realloc"
            | "ichor_rt_free"
            | "ichor_rt_read_u8"
            | "ichor_rt_write_u8"
            | "ichor_rt_read_i64"
            | "ichor_rt_write_i64"
            | "ichor_rt_read_u64"
            | "ichor_rt_write_u64"
            | "ichor_rt_memcpy"
            | "ichor_rt_memset"
            | "ichor_rt_cstr_len"
            | "ichor_rt_cstr_ptr"
            | "ichor_rt_panic_str"
            | "ichor_rt_memchr"
            | "ichor_rt_memrchr"
            | "ichor_rt_memcmp"
            | "ichor_rt_memmem"
            | "ichor_rt_memmem_ci"
            | "ichor_rt_count_byte"
            | "ichor_rt_parse_f64"
    ) {
        return None;
    }
    if name.starts_with("ichor_rt_fs_")
        || matches!(
            name,
            "ichor_rt_open"
                | "ichor_rt_close"
                | "ichor_rt_read"
                | "ichor_rt_write"
                | "ichor_rt_file_size"
                | "ichor_rt_file_exists"
                | "ichor_rt_path_exists"
                | "ichor_rt_mkdir"
                | "ichor_rt_remove"
                | "ichor_rt_unlink"
                | "ichor_rt_dir_open"
                | "ichor_rt_dir_next"
                | "ichor_rt_dir_close"
                | "ichor_rt_is_dir"
                | "ichor_rt_is_symlink"
        )
    {
        return Some(HostCapability::Fs);
    }
    if name.starts_with("ichor_rt_proc_")
        || matches!(name, "ichor_rt_exit" | "ichor_rt_exec" | "ichor_rt_pid")
    {
        return Some(HostCapability::Process);
    }
    if name.starts_with("ichor_rt_env_")
        || matches!(
            name,
            "ichor_rt_argc"
                | "ichor_rt_argv_len"
                | "ichor_rt_argv_ptr"
                | "ichor_rt_argv_copy"
                | "ichor_rt_getenv_len"
                | "ichor_rt_getenv_ptr"
                | "ichor_rt_getenv_copy"
                | "ichor_rt_setenv"
                | "ichor_rt_getcwd"
                | "ichor_rt_getcwd_ptr"
                | "ichor_rt_getcwd_len"
        )
    {
        return Some(HostCapability::Env);
    }
    Some(HostCapability::Sys)
}

fn eco_intrinsic_required_capability(name: &str) -> Option<HostCapability> {
    if name.starts_with("eco_sqlite_") {
        return Some(HostCapability::Db);
    }
    if name.starts_with("eco_tcp_") || name.starts_with("eco_tls_") {
        return Some(HostCapability::Net);
    }
    if matches!(name, "eco_io_write_stdout") {
        return Some(HostCapability::Stdio);
    }
    Some(HostCapability::Sys)
}

fn sys_intrinsic_required_capability(name: &str) -> Option<HostCapability> {
    if name.starts_with("sys_fs_")
        || matches!(
            name,
            "sys_open"
                | "sys_open_bytes"
                | "sys_open_temp"
                | "sys_read"
                | "sys_write"
                | "sys_pread"
                | "sys_pwrite"
                | "sys_readv"
                | "sys_writev"
                | "sys_close"
                | "sys_stat"
                | "sys_file_size"
                | "sys_ftruncate"
                | "sys_unlink"
                | "sys_unlink_bytes"
                | "sys_mkdir"
                | "sys_mmap_ro"
                | "sys_munmap"
        )
    {
        return Some(HostCapability::Fs);
    }
    if name.starts_with("sys_net_")
        || matches!(
            name,
            "sys_socket"
                | "sys_socketpair_create"
                | "sys_connect"
                | "sys_bind"
                | "sys_listen"
                | "sys_accept"
                | "sys_send"
                | "sys_recv"
        )
    {
        return Some(HostCapability::Net);
    }
    if name.starts_with("sys_env_")
        || matches!(
            name,
            "sys_getenv"
                | "sys_setenv"
                | "sys_args"
                | "sys_args_count"
                | "sys_arg_ptr"
                | "sys_arg_len"
        )
    {
        return Some(HostCapability::Env);
    }
    if name.starts_with("sys_process_")
        || matches!(name, "sys_spawn" | "sys_exec" | "sys_kill" | "sys_exit")
    {
        return Some(HostCapability::Process);
    }
    if name.starts_with("sys_stdio_")
        || matches!(name, "sys_stdin" | "sys_stdout" | "sys_stderr")
    {
        return Some(HostCapability::Stdio);
    }
    if name.starts_with("sys_tty_") || matches!(name, "sys_isatty" | "sys_term_size") {
        return Some(HostCapability::Tty);
    }
    if name.starts_with("sys_clock_")
        || matches!(name, "sys_time" | "sys_sleep" | "sys_monotonic_ns")
    {
        return Some(HostCapability::Clock);
    }
    if name.starts_with("sys_random_") || matches!(name, "sys_rand" | "sys_getrandom") {
        return Some(HostCapability::Random);
    }
    if name.starts_with("sys_db_") || matches!(name, "sys_db_open" | "sys_db_query") {
        return Some(HostCapability::Db);
    }
    if name.starts_with("sys_scheduler_")
        || name.starts_with("sys_sched_")
        || matches!(name, "sys_yield" | "sys_spawn_task")
    {
        return Some(HostCapability::Scheduler);
    }
    if name.starts_with("sys_uring_")
        || name.starts_with("sys_poll_")
        || name.starts_with("sys_epoll_")
        || name.starts_with("sys_kqueue_")
        || name.starts_with("sys_io_")
        || matches!(name, "sys_pipe_create" | "sys_splice")
    {
        return Some(HostCapability::Io);
    }
    Some(HostCapability::Sys)
}

/// Computes the transitive `HostCapability` requirements for every loaded `std` function
/// by building a static call graph over all `Item::Function` items marked `is_std == true`.
///
/// Any `std` function that directly or transitively calls a privileged runtime intrinsic
/// (`sys_*`, `rt_*`, `ichor_rt_*`, `eco_*`) will appear in the returned map with the full set
/// of required `HostCapability` values so non-`std` callers are checked at the call site.
pub fn build_std_capability_summary<'a>(
    items: impl IntoIterator<Item = (&'a Item, bool)>,
) -> BTreeMap<String, BTreeSet<HostCapability>> {
    let mut std_fns: Vec<(&str, &Block)> = Vec::new();
    let mut std_fn_names: HashSet<String> = HashSet::new();

    for (item, is_std) in items {
        if is_std {
            if let Item::Function(f) = item {
                std_fn_names.insert(f.name.clone());
                std_fns.push((f.name.as_str(), &f.body));
            }
        }
    }

    let mut summary: BTreeMap<String, BTreeSet<HostCapability>> = BTreeMap::new();
    let mut call_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for (fn_name, body) in std_fns {
        let mut raw_callees = Vec::new();
        collect_callees_in_block(body, &mut raw_callees);

        let caps_entry = summary.entry(fn_name.to_string()).or_default();
        let edges_entry = call_edges.entry(fn_name.to_string()).or_default();

        for callee in raw_callees {
            if let Some(cap) = intrinsic_required_capability(callee) {
                caps_entry.insert(cap);
            }
            if std_fn_names.contains(callee) && callee != fn_name {
                edges_entry.insert(callee.to_string());
            }
        }
    }

    // Fixed-point transitive closure over the std call graph.
    let mut changed = true;
    while changed {
        changed = false;
        for (fn_name, callees) in &call_edges {
            let mut to_add: Vec<HostCapability> = Vec::new();
            for callee in callees {
                if let Some(callee_caps) = summary.get(callee) {
                    let current = summary.get(fn_name);
                    for &cap in callee_caps {
                        if !current.is_some_and(|s| s.contains(&cap)) {
                            to_add.push(cap);
                        }
                    }
                }
            }
            if !to_add.is_empty() {
                summary.entry(fn_name.clone()).or_default().extend(to_add);
                changed = true;
            }
        }
    }

    summary.retain(|_, caps| !caps.is_empty());
    summary
}

/// Computes the transitive `HostCapability` requirements for every loaded `std` function
/// directly from cached per-function call edges `(fn_name, direct_callees)` without requiring
/// parsed ASTs of green `std` modules.
pub fn build_std_capability_summary_from_edges<'a>(
    std_fn_edges: impl IntoIterator<Item = (&'a str, &'a [String])>,
) -> BTreeMap<String, BTreeSet<HostCapability>> {
    let entries: Vec<(&'a str, &'a [String])> = std_fn_edges.into_iter().collect();
    let std_fn_names: HashSet<&str> = entries.iter().map(|(name, _)| *name).collect();

    let mut summary: BTreeMap<String, BTreeSet<HostCapability>> = BTreeMap::new();
    let mut call_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for (fn_name, raw_callees) in entries {
        let caps_entry = summary.entry(fn_name.to_string()).or_default();
        let edges_entry = call_edges.entry(fn_name.to_string()).or_default();

        for callee in raw_callees {
            if let Some(cap) = intrinsic_required_capability(callee) {
                caps_entry.insert(cap);
            }
            if std_fn_names.contains(callee.as_str()) && callee.as_str() != fn_name {
                edges_entry.insert(callee.clone());
            }
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        for (fn_name, callees) in &call_edges {
            let mut to_add: Vec<HostCapability> = Vec::new();
            for callee in callees {
                if let Some(callee_caps) = summary.get(callee) {
                    let current = summary.get(fn_name);
                    for &cap in callee_caps {
                        if !current.is_some_and(|s| s.contains(&cap)) {
                            to_add.push(cap);
                        }
                    }
                }
            }
            if !to_add.is_empty() {
                summary.entry(fn_name.clone()).or_default().extend(to_add);
                changed = true;
            }
        }
    }

    summary.retain(|_, caps| !caps.is_empty());
    summary
}

fn collect_callees_in_block<'a>(block: &'a Block, out: &mut Vec<&'a str>) {
    for stmt in &block.stmts {
        collect_callees_in_stmt(stmt, out);
    }
    if let Some(tail) = &block.tail_expr {
        collect_callees_in_expr(tail, out);
    }
}

fn collect_callees_in_stmt<'a>(stmt: &'a Stmt, out: &mut Vec<&'a str>) {
    match &stmt.kind {
        StmtKind::Let { init, .. } => collect_callees_in_expr(init, out),
        StmtKind::Assign { target, value } => {
            collect_callees_in_expr(target, out);
            collect_callees_in_expr(value, out);
        }
        StmtKind::Return(Some(e)) | StmtKind::Expr(e) => collect_callees_in_expr(e, out),
        StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
        StmtKind::If {
            cond,
            then_block,
            else_block,
        } => {
            collect_callees_in_expr(cond, out);
            collect_callees_in_block(then_block, out);
            if let Some(eb) = else_block {
                collect_callees_in_block(eb, out);
            }
        }
        StmtKind::While { cond, body } => {
            collect_callees_in_expr(cond, out);
            collect_callees_in_block(body, out);
        }
        StmtKind::Scope { body } => {
            collect_callees_in_block(body, out);
        }
        StmtKind::LetPat { init, .. } => collect_callees_in_expr(init, out),
        StmtKind::For { iter, body, .. } => {
            collect_callees_in_expr(iter, out);
            collect_callees_in_block(body, out);
        }
        StmtKind::Loop { body, .. } => collect_callees_in_block(body, out),
        StmtKind::BreakVal(Some(e)) => collect_callees_in_expr(e, out),
        StmtKind::BreakVal(None) => {}
    }
}

fn collect_callees_in_expr<'a>(expr: &'a Expr, out: &mut Vec<&'a str>) {
    match &expr.kind {
        ExprKind::UnsafeBlock(block) => collect_callees_in_block(block, out),
        ExprKind::Call { callee, args, .. } => {
            out.push(callee.as_str());
            for a in args {
                collect_callees_in_expr(a, out);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            collect_callees_in_expr(callee, out);
            for a in args {
                collect_callees_in_expr(a, out);
            }
        }
        ExprKind::EnumVariant { fields, .. } => match fields {
            EnumVariantInit::Unit => {}
            EnumVariantInit::Tuple(es) => {
                for e in es {
                    collect_callees_in_expr(e, out);
                }
            }
            EnumVariantInit::Struct(fs) => {
                for (_, v) in fs {
                    collect_callees_in_expr(v, out);
                }
            }
        },
        ExprKind::Binary { lhs, rhs, .. } => {
            collect_callees_in_expr(lhs, out);
            collect_callees_in_expr(rhs, out);
        }
        ExprKind::Unary { expr: inner, .. }
        | ExprKind::Borrow { expr: inner, .. }
        | ExprKind::Deref(inner)
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Await(inner)
        | ExprKind::Move(inner)
        | ExprKind::MutArg(inner)
        | ExprKind::TryOp(inner)
        | ExprKind::TupleIndex { base: inner, .. } => collect_callees_in_expr(inner, out),
        ExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                collect_callees_in_expr(v, out);
            }
        }
        ExprKind::FieldAccess { base, .. } => collect_callees_in_expr(base, out),
        ExprKind::ArrayLit(elems) => {
            for e in elems {
                collect_callees_in_expr(e, out);
            }
        }
        ExprKind::ArrayRepeat { value, .. } => collect_callees_in_expr(value, out),
        ExprKind::Index { base, index } => {
            collect_callees_in_expr(base, out);
            collect_callees_in_expr(index, out);
        }
        ExprKind::SimdAssociatedCall { args, .. } => {
            for a in args {
                collect_callees_in_expr(a, out);
            }
        }
        ExprKind::StringInterp { exprs, .. } | ExprKind::Tuple(exprs) => {
            for e in exprs {
                collect_callees_in_expr(e, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            collect_callees_in_expr(receiver, out);
            for a in args {
                collect_callees_in_expr(a, out);
            }
        }
        ExprKind::PathCall { args, .. } => {
            for a in args {
                collect_callees_in_expr(a, out);
            }
        }
        ExprKind::Range { start, end, .. } => {
            collect_callees_in_expr(start, out);
            collect_callees_in_expr(end, out);
        }
        ExprKind::Closure { body, .. } => collect_callees_in_expr(body, out),
        ExprKind::Match { scrutinee, arms } => {
            collect_callees_in_expr(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_callees_in_expr(g, out);
                }
                collect_callees_in_expr(&arm.body, out);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            collect_callees_in_expr(cond, out);
            collect_callees_in_block(then_block, out);
            if let Some(eb) = else_branch {
                collect_callees_in_expr(eb, out);
            }
        }
        ExprKind::LoopExpr(block) | ExprKind::BlockExpr(block) => {
            collect_callees_in_block(block, out);
        }
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_callees_in_block(try_block, out);
            collect_callees_in_block(catch_block, out);
        }
        ExprKind::Provide { bindings, body } => {
            for (_, e) in bindings {
                collect_callees_in_expr(e, out);
            }
            collect_callees_in_block(body, out);
        }
        ExprKind::IntLit(_)
        | ExprKind::FloatLit(_)
        | ExprKind::BoolLit(_)
        | ExprKind::CharLit(_)
        | ExprKind::StringLit(_)
        | ExprKind::UnitLit
        | ExprKind::Ident(_)
        | ExprKind::PathExpr(_)
        | ExprKind::Error => {}
    }
}

/// Validates that every package's manifest-declared requested capabilities (`[package]` / `[capabilities]`
/// `unsafe`, `allow_ffi`, `caps`, `test_caps`) are explicitly granted by the root `ichor.toml`.
pub fn check_manifest_capability_grants(graph: &PackageGraph) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for pkg in graph.packages.values() {
        if pkg.is_root || pkg.is_workspace_member {
            continue;
        }
        let manifest_file = pkg.manifest_path.display().to_string();
        let dep_desc = pkg.dependency_description();

        if pkg.requested.allow_unsafe && !pkg.granted.allow_unsafe {
            let span = pkg.requested.unsafe_span.unwrap_or(Span::dummy());
            diags.push(
                Diagnostic::error(
                    "E0506",
                    format!(
                        "{} requests `unsafe` capability in its manifest, but root `ichor.toml` does not grant `unsafe = true`",
                        dep_desc
                    ),
                    span,
                )
                .with_file(&manifest_file)
                .with_note(
                    format!(
                        "capabilities are default-deny and never inherited transitively; to grant this, add `[capabilities.{}]` (or `[grants.{}]`) with `unsafe = true` in the root `ichor.toml`",
                        pkg.name, pkg.name
                    ),
                    None,
                ),
            );
        }

        if pkg.requested.allow_ffi && !pkg.granted.allow_ffi {
            let span = pkg.requested.ffi_span.unwrap_or(Span::dummy());
            diags.push(
                Diagnostic::error(
                    "E0507",
                    format!(
                        "{} requests `allow_ffi` capability in its manifest, but root `ichor.toml` does not grant `allow_ffi = true`",
                        dep_desc
                    ),
                    span,
                )
                .with_file(&manifest_file)
                .with_note(
                    format!(
                        "capabilities are default-deny and never inherited transitively; to grant this, add `[capabilities.{}]` (or `[grants.{}]`) with `allow_ffi = true` in the root `ichor.toml`",
                        pkg.name, pkg.name
                    ),
                    None,
                ),
            );
        }

        for cap in &pkg.requested.caps {
            if !pkg.granted.caps.contains(cap) {
                let span = pkg
                    .requested
                    .cap_spans
                    .get(cap)
                    .copied()
                    .unwrap_or(Span::dummy());
                diags.push(
                    Diagnostic::error(
                        "E0503",
                        format!(
                            "{} requests host capability `{}` (`{}`) in its manifest, but root `ichor.toml` does not grant it",
                            dep_desc,
                            cap.display_name(),
                            cap.as_str(),
                        ),
                        span,
                    )
                    .with_file(&manifest_file)
                    .with_note(
                        format!(
                            "capabilities are default-deny and never inherited transitively; to grant this, add `[grants]` `{} = [\"{}\"]` or `[capabilities.{}]` with `caps = [\"{}\"]` in the root `ichor.toml`",
                            pkg.name,
                            cap.display_name(),
                            pkg.name,
                            cap.as_str()
                        ),
                        None,
                    ),
                );
            }
        }

        for cap in &pkg.requested.test_caps {
            if !pkg.granted.test_caps.contains(cap) && !pkg.granted.caps.contains(cap) {
                let span = pkg
                    .requested
                    .test_cap_spans
                    .get(cap)
                    .copied()
                    .unwrap_or(Span::dummy());
                diags.push(
                    Diagnostic::error(
                        "E0503",
                        format!(
                            "{} requests test host capability `{}` (`{}`) in its manifest, but root `ichor.toml` does not grant it",
                            dep_desc,
                            cap.display_name(),
                            cap.as_str(),
                        ),
                        span,
                    )
                    .with_file(&manifest_file)
                    .with_note(
                        format!(
                            "to grant this test capability, add `[grants.{}]` with `test_caps = [\"{}\"]` in the root `ichor.toml`",
                            pkg.name,
                            cap.display_name()
                        ),
                        None,
                    ),
                );
            }
        }
    }
    diags
}

/// Checks a single AST item belonging to `pkg` in `file_path` against `pkg.granted` capabilities.
///
/// `extern_fn_names` is the set of all `extern` function names declared in the compilation unit
/// so calls to FFI functions are also caught even if declared elsewhere.
pub fn check_item_capabilities(
    item: &Item,
    pkg: &ResolvedPackage,
    file_path: &str,
    extern_fn_names: &HashSet<String>,
    diags: &mut Vec<Diagnostic>,
) {
    let empty_std_caps = BTreeMap::new();
    check_item_capabilities_with_summary(
        item,
        pkg,
        file_path,
        extern_fn_names,
        &empty_std_caps,
        diags,
    );
}

/// Checks a single AST item belonging to `pkg` in `file_path` against `pkg.granted` capabilities,
/// also enforcing transitive `HostCapability` requirements from `std_fn_caps` at call sites to
/// privileged `std` wrapper functions.
pub fn check_item_capabilities_with_summary(
    item: &Item,
    pkg: &ResolvedPackage,
    file_path: &str,
    extern_fn_names: &HashSet<String>,
    std_fn_caps: &BTreeMap<String, BTreeSet<HostCapability>>,
    diags: &mut Vec<Diagnostic>,
) {
    let mut checker = ItemCapChecker {
        pkg,
        file_path,
        extern_fn_names,
        std_fn_caps,
        diags,
    };
    checker.check_item(item);
}

/// Checks a module's cached capability summary (`extern` declarations, `unsafe` uses, and direct
/// call sites) against `pkg.granted` capabilities without parsing the module's AST.
#[allow(clippy::too_many_arguments)]
pub fn check_module_capability_summary(
    extern_fns: &[(String, Span)],
    unsafe_uses: &[(String, Span)],
    call_sites: &[(String, Span)],
    pkg: &ResolvedPackage,
    file_path: &str,
    extern_fn_names: &HashSet<String>,
    std_fn_caps: &BTreeMap<String, BTreeSet<HostCapability>>,
    diags: &mut Vec<Diagnostic>,
) {
    let mut checker = ItemCapChecker {
        pkg,
        file_path,
        extern_fn_names,
        std_fn_caps,
        diags,
    };
    for (name, span) in extern_fns {
        checker.emit_ffi_denied(&format!("declare `extern fn {}`", name), *span);
    }
    for (action, span) in unsafe_uses {
        checker.emit_unsafe_denied(action, *span);
    }
    for (callee, span) in call_sites {
        if checker.extern_fn_names.contains(callee) {
            checker.emit_ffi_denied(&format!("call extern FFI function `{}`", callee), *span);
        }
        if let Some(cap) = intrinsic_required_capability(callee) {
            checker.emit_host_cap_denied(cap, callee, *span, false);
        } else if let Some(caps) = checker.std_fn_caps.get(callee) {
            for &cap in caps {
                checker.emit_host_cap_denied(cap, callee, *span, true);
            }
        }
    }
}

struct ItemCapChecker<'a> {
    pkg: &'a ResolvedPackage,
    file_path: &'a str,
    extern_fn_names: &'a HashSet<String>,
    std_fn_caps: &'a BTreeMap<String, BTreeSet<HostCapability>>,
    diags: &'a mut Vec<Diagnostic>,
}

impl<'a> ItemCapChecker<'a> {
    fn emit_unsafe_denied(&mut self, action: &str, span: Span) {
        if self.pkg.granted.allow_unsafe {
            return;
        }
        let dep_desc = self.pkg.dependency_description();
        let note = if self.pkg.is_root {
            "root package explicitly set `unsafe = false` in `[package]` of `ichor.toml`".to_string()
        } else {
            format!(
                "third-party packages are default-deny and never inherit capabilities transitively; grant `unsafe = true` under `[capabilities.{}]` (or `[grants.{}]`) in the root `ichor.toml`",
                self.pkg.name, self.pkg.name
            )
        };
        self.diags.push(
            Diagnostic::error(
                "E0506",
                format!(
                    "{} is not permitted to {} (missing capability `unsafe`)",
                    dep_desc, action
                ),
                span,
            )
            .with_file(self.file_path)
            .with_note(note, None),
        );
    }

    fn emit_ffi_denied(&mut self, action: &str, span: Span) {
        if self.pkg.granted.allow_ffi {
            return;
        }
        let dep_desc = self.pkg.dependency_description();
        let note = if self.pkg.is_root {
            "root package explicitly set `allow_ffi = false` in `[package]` of `ichor.toml`".to_string()
        } else {
            format!(
                "third-party packages are default-deny and never inherit capabilities transitively; grant `allow_ffi = true` under `[capabilities.{}]` (or `[grants.{}]`) in the root `ichor.toml`",
                self.pkg.name, self.pkg.name
            )
        };
        self.diags.push(
            Diagnostic::error(
                "E0507",
                format!(
                    "{} is not permitted to {} (missing capability `allow_ffi`)",
                    dep_desc, action
                ),
                span,
            )
            .with_file(self.file_path)
            .with_note(note, None),
        );
    }

    fn emit_host_cap_denied(
        &mut self,
        cap: HostCapability,
        callee: &str,
        span: Span,
        is_std_wrapper: bool,
    ) {
        if self.pkg.granted.caps.contains(&cap) {
            return;
        }
        let dep_desc = self.pkg.dependency_description();
        let note = if self.pkg.is_root {
            format!(
                "root package restricted host capabilities in `[package]`/`[capabilities]` of `ichor.toml`; add `\"{}\"` to `caps`",
                cap.display_name()
            )
        } else {
            format!(
                "third-party packages are default-deny and never inherit capabilities transitively; grant `caps = [\"{}\"]` under `[capabilities.{}]` or `[grants]` `{} = [\"{}\"]` in the root `ichor.toml`",
                cap.as_str(),
                self.pkg.name,
                self.pkg.name,
                cap.display_name(),
            )
        };
        let target_kind = if is_std_wrapper {
            "std host wrapper"
        } else {
            "host intrinsic"
        };
        self.diags.push(
            Diagnostic::error(
                "E0503",
                format!(
                    "{} is not permitted to call {} `{}` (missing host capability `{}` / `{}`)",
                    dep_desc,
                    target_kind,
                    callee,
                    cap.display_name(),
                    cap.as_str()
                ),
                span,
            )
            .with_file(self.file_path)
            .with_note(note, None),
        );
    }

    fn check_item(&mut self, item: &Item) {
        match item {
            Item::Function(f) => {
                if f.is_unsafe {
                    self.emit_unsafe_denied(&format!("declare `unsafe fn {}`", f.name), f.span);
                }
                self.check_block(&f.body);
            }
            Item::ExternFn(ef) => {
                self.emit_ffi_denied(&format!("declare `extern fn {}`", ef.name), ef.span);
            }
            Item::Static(st) => {
                if st.mutable {
                    self.emit_unsafe_denied(&format!("declare `static mut {}`", st.name), st.span);
                }
                self.check_expr(&st.init);
            }
            Item::TraitImpl(ti) => {
                if ti.is_unsafe {
                    self.emit_unsafe_denied(
                        &format!("declare `unsafe impl {} for {}`", ti.trait_kind, ti.target_type),
                        ti.span,
                    );
                }
            }
            Item::Struct(_)
            | Item::Import(_)
            | Item::Enum(_)
            | Item::TypeAlias(_)
            | Item::Trait(_)
            | Item::Effect(_) => {}
            Item::Const(c) => self.check_expr(&c.init),
            Item::Mod(m) => {
                if let Some(items) = &m.items {
                    for sub in items {
                        self.check_item(sub);
                    }
                }
            }
            Item::Impl(imp) => {
                for m in &imp.methods {
                    if m.is_unsafe {
                        // SAFETY-REVIEW: diagnostic message string literal enforcing unsafe capability gate
                        self.emit_unsafe_denied(&format!("declare `unsafe fn {}`", m.name), m.span);
                    }
                    self.check_block(&m.body);
                }
            }
        }
    }

    fn check_block(&mut self, block: &Block) {
        for stmt in &block.stmts {
            self.check_stmt(stmt);
        }
        if let Some(tail) = &block.tail_expr {
            self.check_expr(tail);
        }
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let { init, .. } => self.check_expr(init),
            StmtKind::Assign { target, value } => {
                self.check_expr(target);
                self.check_expr(value);
            }
            StmtKind::Return(Some(e)) | StmtKind::Expr(e) => self.check_expr(e),
            StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => {}
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                self.check_expr(cond);
                self.check_block(then_block);
                if let Some(eb) = else_block {
                    self.check_block(eb);
                }
            }
            StmtKind::While { cond, body } => {
                self.check_expr(cond);
                self.check_block(body);
            }
            StmtKind::Scope { body } => {
                self.check_block(body);
            }
            StmtKind::LetPat { init, .. } => self.check_expr(init),
            StmtKind::For { iter, body, .. } => {
                self.check_expr(iter);
                self.check_block(body);
            }
            StmtKind::Loop { body, .. } => self.check_block(body),
            StmtKind::BreakVal(Some(e)) => self.check_expr(e),
            StmtKind::BreakVal(None) => {}
            StmtKind::Error => {}
        }
    }

    fn is_raw_ptr_type_expr(ty: &TypeExpr) -> bool {
        matches!(ty.kind, TypeExprKind::RawPtr { .. })
    }

    fn check_expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::UnsafeBlock(block) => {
                self.emit_unsafe_denied("use an `unsafe` block", expr.span);
                self.check_block(block);
            }
            ExprKind::Call { callee, args, .. } => {
                if self.extern_fn_names.contains(callee) {
                    self.emit_ffi_denied(&format!("call extern FFI function `{}`", callee), expr.span);
                }
                if let Some(cap) = intrinsic_required_capability(callee) {
                    self.emit_host_cap_denied(cap, callee, expr.span, false);
                } else if let Some(caps) = self.std_fn_caps.get(callee) {
                    for &cap in caps {
                        self.emit_host_cap_denied(cap, callee, expr.span, true);
                    }
                }
                for a in args {
                    self.check_expr(a);
                }
            }
            ExprKind::CallExpr { callee, args } => {
                self.check_expr(callee);
                for a in args {
                    self.check_expr(a);
                }
            }
            ExprKind::EnumVariant { fields, .. } => match fields {
                EnumVariantInit::Unit => {}
                EnumVariantInit::Tuple(es) => {
                    for e in es {
                        self.check_expr(e);
                    }
                }
                EnumVariantInit::Struct(fs) => {
                    for (_, v) in fs {
                        self.check_expr(v);
                    }
                }
            },
            ExprKind::Binary { lhs, rhs, .. } => {
                self.check_expr(lhs);
                self.check_expr(rhs);
            }
            ExprKind::Unary { expr: inner, .. } => {
                self.check_expr(inner);
            }
            ExprKind::Borrow { expr: inner, .. } | ExprKind::Deref(inner) => {
                self.check_expr(inner);
            }
            ExprKind::StructLit { fields, .. } => {
                for (_, v) in fields {
                    self.check_expr(v);
                }
            }
            ExprKind::FieldAccess { base, .. } => self.check_expr(base),
            ExprKind::ArrayLit(elems) => {
                for e in elems {
                    self.check_expr(e);
                }
            }
            ExprKind::ArrayRepeat { value, .. } => self.check_expr(value),
            ExprKind::Index { base, index } => {
                self.check_expr(base);
                self.check_expr(index);
            }
            ExprKind::Cast { expr: inner, ty } => {
                if Self::is_raw_ptr_type_expr(ty) {
                    self.emit_unsafe_denied("cast to a raw pointer type", expr.span);
                }
                self.check_expr(inner);
            }
            ExprKind::SimdAssociatedCall { args, .. } => {
                for a in args {
                    self.check_expr(a);
                }
            }
            ExprKind::Await(inner)
            | ExprKind::Move(inner)
            | ExprKind::MutArg(inner)
            | ExprKind::TryOp(inner)
            | ExprKind::TupleIndex { base: inner, .. } => self.check_expr(inner),
            ExprKind::StringInterp { exprs, .. } | ExprKind::Tuple(exprs) => {
                for e in exprs {
                    self.check_expr(e);
                }
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                self.check_expr(receiver);
                for a in args {
                    self.check_expr(a);
                }
            }
            ExprKind::PathCall { args, .. } => {
                for a in args {
                    self.check_expr(a);
                }
            }
            ExprKind::Range { start, end, .. } => {
                self.check_expr(start);
                self.check_expr(end);
            }
            ExprKind::Closure { body, .. } => self.check_expr(body),
            ExprKind::Match { scrutinee, arms } => {
                self.check_expr(scrutinee);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.check_expr(g);
                    }
                    self.check_expr(&arm.body);
                }
            }
            ExprKind::IfExpr {
                cond,
                then_block,
                else_branch,
            } => {
                self.check_expr(cond);
                self.check_block(then_block);
                if let Some(eb) = else_branch {
                    self.check_expr(eb);
                }
            }
            ExprKind::LoopExpr(block) | ExprKind::BlockExpr(block) => self.check_block(block),
            ExprKind::TryCatch {
                try_block,
                catch_block,
                ..
            } => {
                self.check_block(try_block);
                self.check_block(catch_block);
            }
            ExprKind::Provide { bindings, body } => {
                for (_, e) in bindings {
                    self.check_expr(e);
                }
                self.check_block(body);
            }
            ExprKind::IntLit(_)
            | ExprKind::FloatLit(_)
            | ExprKind::BoolLit(_)
            | ExprKind::CharLit(_)
            | ExprKind::StringLit(_)
            | ExprKind::UnitLit
            | ExprKind::Ident(_)
            | ExprKind::PathExpr(_)
            | ExprKind::Error => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typeck_rt_builtins_map_to_expected_capabilities() {
        // Every `rt_*` built-in registered in `crates/ichor-typeck/src/lib.rs`:
        let expected: &[(&str, Option<HostCapability>)] = &[
            // Pure panic helper
            ("rt_panic_str", None),
            // Filesystem (`rt_fs_*`)
            ("rt_fs_exists", Some(HostCapability::Fs)),
            ("rt_fs_mkdir", Some(HostCapability::Fs)),
            ("rt_fs_read_len", Some(HostCapability::Fs)),
            ("rt_fs_read_ptr", Some(HostCapability::Fs)),
            ("rt_fs_remove", Some(HostCapability::Fs)),
            ("rt_fs_write", Some(HostCapability::Fs)),
            // Process (`rt_proc_*`)
            ("rt_proc_run", Some(HostCapability::Process)),
            ("rt_proc_exit", Some(HostCapability::Process)),
            // Environment (`rt_env_*`)
            ("rt_env_argc", Some(HostCapability::Env)),
            ("rt_env_argv_len", Some(HostCapability::Env)),
            ("rt_env_argv_ptr", Some(HostCapability::Env)),
            ("rt_env_cwd_len", Some(HostCapability::Env)),
            ("rt_env_cwd_ptr", Some(HostCapability::Env)),
            ("rt_env_get_len", Some(HostCapability::Env)),
            ("rt_env_get_ptr", Some(HostCapability::Env)),
            ("rt_env_set", Some(HostCapability::Env)),
            // Unknown `rt_*` fails closed to `HostCapability::Sys`
            ("rt_unknown_privileged_op", Some(HostCapability::Sys)),
        ];

        for &(name, cap) in expected {
            assert_eq!(
                intrinsic_required_capability(name),
                cap,
                "unexpected capability mapping for `{}`",
                name
            );
        }
    }

    #[test]
    fn typeck_eco_builtins_map_to_expected_capabilities() {
        // Every `eco_*` built-in registered in `crates/ichor-typeck/src/eco_builtins.rs`:
        let tcp_builtins = [
            "eco_tcp_listen_loopback",
            "eco_tcp_local_port",
            "eco_tcp_accept",
            "eco_tcp_connect_loopback",
            "eco_tcp_connect_timeout_ms",
            "eco_tcp_send",
            "eco_tcp_recv",
            "eco_tcp_set_timeout_ms",
            "eco_tcp_close",
        ];
        for name in tcp_builtins {
            assert_eq!(
                intrinsic_required_capability(name),
                Some(HostCapability::Net),
                "expected Net for `{}`",
                name
            );
        }

        let sqlite_builtins = [
            "eco_sqlite_is_available",
            "eco_sqlite_open",
            "eco_sqlite_open_v2",
            "eco_sqlite_close",
            "eco_sqlite_exec",
            "eco_sqlite_prepare",
            "eco_sqlite_bind_i64",
            "eco_sqlite_bind_f64",
            "eco_sqlite_bind_text",
            "eco_sqlite_bind_blob",
            "eco_sqlite_bind_null",
            "eco_sqlite_step",
            "eco_sqlite_reset",
            "eco_sqlite_clear_bindings",
            "eco_sqlite_finalize",
            "eco_sqlite_col_count",
            "eco_sqlite_col_type",
            "eco_sqlite_col_i64",
            "eco_sqlite_col_f64",
            "eco_sqlite_col_bytes",
            "eco_sqlite_col_copy_text",
            "eco_sqlite_col_copy_blob",
            "eco_sqlite_changes",
            "eco_sqlite_last_insert_rowid",
            "eco_sqlite_errcode",
            "eco_sqlite_errmsg",
            "eco_sqlite_busy_timeout",
        ];
        for name in sqlite_builtins {
            assert_eq!(
                intrinsic_required_capability(name),
                Some(HostCapability::Db),
                "expected Db for `{}`",
                name
            );
        }

        let gpu_builtins = [
            "eco_gpu_backend_kind",
            "eco_gpu_surface_create",
            "eco_gpu_surface_resize",
            "eco_gpu_surface_width",
            "eco_gpu_surface_height",
            "eco_gpu_surface_destroy",
            "eco_gpu_clear",
            "eco_gpu_fill_rect",
            "eco_gpu_stroke_rect",
            "eco_gpu_fill_rounded_rect",
            "eco_gpu_draw_line",
            "eco_gpu_draw_text",
            "eco_gpu_read_pixel",
            "eco_gpu_present",
            "eco_gpu_export_ppm",
        ];
        for name in gpu_builtins {
            assert_eq!(
                intrinsic_required_capability(name),
                Some(HostCapability::Sys),
                "expected Sys for `{}`",
                name
            );
        }

        assert_eq!(
            intrinsic_required_capability("eco_io_write_stdout"),
            Some(HostCapability::Stdio)
        );
        assert_eq!(
            intrinsic_required_capability("eco_unknown_future_op"),
            Some(HostCapability::Sys)
        );
    }

    #[test]
    fn ichor_rt_and_pure_helpers_map_to_expected_capabilities() {
        let pure_helpers = [
            "mem_alloc",
            "mem_free",
            "mem_copy",
            "str_len",
            "str_ptr",
            "str_eq",
            "print_i64",
            "println_str",
            "rt_panic_str",
            "ichor_rt_alloc",
            "ichor_rt_realloc",
            "ichor_rt_free",
            "ichor_rt_read_u8",
            "ichor_rt_write_u8",
            "ichor_rt_read_i64",
            "ichor_rt_write_i64",
            "ichor_rt_memcpy",
            "ichor_rt_memset",
            "ichor_rt_cstr_len",
            "ichor_rt_cstr_ptr",
            "ichor_rt_panic_str",
            "ichor_rt_memchr",
            "ichor_rt_memrchr",
            "ichor_rt_memcmp",
            "ichor_rt_memmem",
            "ichor_rt_memmem_ci",
            "ichor_rt_count_byte",
            "ichor_rt_parse_f64",
        ];
        for name in pure_helpers {
            assert_eq!(
                intrinsic_required_capability(name),
                None,
                "expected None (pure helper) for `{}`",
                name
            );
        }

        for fs_fn in [
            "ichor_rt_fs_read",
            "ichor_rt_open",
            "ichor_rt_close",
            "ichor_rt_read",
            "ichor_rt_write",
            "ichor_rt_file_size",
            "ichor_rt_file_exists",
            "ichor_rt_unlink",
            "ichor_rt_dir_open",
            "ichor_rt_dir_next",
            "ichor_rt_dir_close",
            "ichor_rt_is_dir",
            "ichor_rt_is_symlink",
        ] {
            assert_eq!(
                intrinsic_required_capability(fs_fn),
                Some(HostCapability::Fs),
                "expected Fs for `{}`",
                fs_fn
            );
        }

        for proc_fn in [
            "ichor_rt_proc_run",
            "ichor_rt_exit",
            "ichor_rt_exec",
            "ichor_rt_pid",
        ] {
            assert_eq!(
                intrinsic_required_capability(proc_fn),
                Some(HostCapability::Process),
                "expected Process for `{}`",
                proc_fn
            );
        }

        for env_fn in [
            "ichor_rt_env_get",
            "ichor_rt_argc",
            "ichor_rt_argv_len",
            "ichor_rt_argv_copy",
            "ichor_rt_getenv_len",
            "ichor_rt_getenv_copy",
            "ichor_rt_getcwd",
        ] {
            assert_eq!(
                intrinsic_required_capability(env_fn),
                Some(HostCapability::Env),
                "expected Env for `{}`",
                env_fn
            );
        }

        assert_eq!(
            intrinsic_required_capability("ichor_rt_last_errno"),
            Some(HostCapability::Sys)
        );
        assert_eq!(
            intrinsic_required_capability("ichor_rt_unknown_op"),
            Some(HostCapability::Sys)
        );
        assert_eq!(
            intrinsic_required_capability("sys_unknown_op"),
            Some(HostCapability::Sys)
        );
    }
}
