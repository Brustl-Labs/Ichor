mod await_safety;
mod calls;
mod cfg;
mod expr;
mod origins;
mod patterns;
mod places;
mod stmt;
mod types;

#[cfg(test)]
mod tests;

use std::collections::HashMap;

use ichor_ast::{FnDef, Item, LocalExprId, ModuleId, ParamMode, Program};
use ichor_span::Diagnostic;
use ichor_typeck::{ReceiverMode, Type, TypedProgram};

use crate::types::BorrowChecker;

/// Verifies lifetime-free ownership, move semantics, mutability, aliasing XOR mutability,
/// deterministic local origin inference, and lexical/arena scope-escape safety for all
/// functions in the program.
///
/// Complexity: O(N) linear per function body (at most 2 passes per `while` loop),
/// with parallel per-function checking via `std::thread::scope` and zero whole-program
/// pointer analysis.
pub fn check_borrows(program: &Program, typed: &TypedProgram) -> Result<(), Vec<Diagnostic>> {
    check_borrows_impl(program, typed, None)
}

/// Verifies ownership and borrows for a single function body against a pre-resolved `TypedProgram`.
pub fn check_single_fn_borrows(fn_def: &FnDef, typed: &TypedProgram) -> Vec<Diagnostic> {
    let mut checker = BorrowChecker::new(typed);
    checker.check_fn(fn_def);
    checker.errors
}

/// Zero-copy single-function borrow checker using an external per-function `expr_types` map
/// and resolved cross-module parameter ownership modes.
pub fn check_single_fn_borrows_with_expr_types(
    fn_def: &FnDef,
    typed: &TypedProgram,
    expr_types: &HashMap<(ModuleId, LocalExprId), Type>,
    param_modes: Option<&HashMap<String, Vec<ParamMode>>>,
) -> Vec<Diagnostic> {
    check_single_fn_borrows_with_expr_types_and_receivers(
        fn_def,
        typed,
        expr_types,
        &typed.method_receiver_modes,
        param_modes,
    )
}

/// Zero-copy single-function borrow checker using external per-function `expr_types`
/// and `method_receiver_modes` maps alongside resolved cross-module parameter ownership modes.
pub fn check_single_fn_borrows_with_expr_types_and_receivers(
    fn_def: &FnDef,
    typed: &TypedProgram,
    expr_types: &HashMap<(ModuleId, LocalExprId), Type>,
    method_receiver_modes: &HashMap<(ModuleId, LocalExprId), ReceiverMode>,
    param_modes: Option<&HashMap<String, Vec<ParamMode>>>,
) -> Vec<Diagnostic> {
    let mut checker = BorrowChecker::with_modes_and_receivers(
        typed,
        expr_types,
        method_receiver_modes,
        param_modes,
    );
    checker.check_fn(fn_def);
    checker.errors
}

/// Verifies ownership and borrows only for items where `item_mask[idx]` is `true`.
pub fn check_borrows_filtered(
    program: &Program,
    typed: &TypedProgram,
    item_mask: &[bool],
) -> Vec<Diagnostic> {
    match check_borrows_impl(program, typed, Some(item_mask)) {
        Ok(()) => Vec::new(),
        Err(errs) => errs,
    }
}

fn collect_fns_and_modes<'a>(
    items: &'a [Item],
    item_mask: Option<&[bool]>,
    root_idx: Option<usize>,
    fns: &mut Vec<&'a FnDef>,
    param_modes: &mut HashMap<String, Vec<ParamMode>>,
) {
    for (idx, it) in items.iter().enumerate() {
        let report_idx = root_idx.unwrap_or(idx);
        let included = item_mask
            .and_then(|m| m.get(report_idx).copied())
            .unwrap_or(true);
        match it {
            Item::Function(f) => {
                let modes: Vec<ParamMode> = f.params.iter().map(|p| p.mode).collect();
                param_modes.insert(f.name.clone(), modes);
                if included {
                    fns.push(f);
                }
            }
            Item::Impl(imp) => {
                for m in &imp.methods {
                    if included {
                        fns.push(m);
                    }
                }
            }
            Item::Mod(m) => {
                if let Some(sub) = &m.items {
                    collect_fns_and_modes(sub, item_mask, Some(report_idx), fns, param_modes);
                }
            }
            _ => {}
        }
    }
}

fn check_borrows_impl(
    program: &Program,
    typed: &TypedProgram,
    item_mask: Option<&[bool]>,
) -> Result<(), Vec<Diagnostic>> {
    let program = typed.lowered_program.as_ref().unwrap_or(program);
    let mut fns: Vec<&FnDef> = Vec::new();
    let mut param_modes: HashMap<String, Vec<ParamMode>> = HashMap::new();
    collect_fns_and_modes(&program.items, item_mask, None, &mut fns, &mut param_modes);

    let mut errors = Vec::new();
    if fns.len() >= 32 {
        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(fns.len());
        let chunk_size = fns.len().div_ceil(num_threads);
        let pm_ref = &param_modes;
        let results: Vec<Vec<Diagnostic>> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in fns.chunks(chunk_size) {
                handles.push(scope.spawn(move || {
                    let mut local_errs = Vec::new();
                    for f in chunk {
                        let mut checker =
                            BorrowChecker::with_modes(typed, &typed.expr_types, Some(pm_ref));
                        checker.check_fn(f);
                        local_errs.extend(checker.errors);
                    }
                    local_errs
                }));
            }
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for le in results {
            errors.extend(le);
        }
    } else {
        for f in fns {
            let mut checker =
                BorrowChecker::with_modes(typed, &typed.expr_types, Some(&param_modes));
            checker.check_fn(f);
            errors.extend(checker.errors);
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}
