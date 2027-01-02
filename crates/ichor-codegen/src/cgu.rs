//! Deterministic Codegen Unit (CGU) partitioning and collision-free temporary file cleanup.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ichor_mir::MirFunction;

/// Minimum number of MIR functions required before automatic multi-CGU splitting is enabled.
/// Programs below this threshold compile in a single CGU to avoid process-spawn overhead.
pub const DEFAULT_MIN_FUNCTIONS_FOR_MULTI_CGU: usize = 16;

/// Minimum compilation weight per CGU required to justify spawning an additional automatic CGU.
/// Prevents small and medium workloads (such as `synthetic_10m_200f`) from paying redundant
/// external compiler startup overhead and losing single-CGU internal linkage, while still
/// parallelizing large multi-module builds across available CPU cores.
pub const DEFAULT_MIN_WEIGHT_PER_CGU: usize = 10_000;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Returns a collision-free temporary file path derived from `base_path` with a process-unique
/// suffix (`<base_path>.<pid>.<seq>.<tag>`).
pub fn unique_temp_path(base_path: &Path, tag: &str) -> PathBuf {
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mut os = OsString::from(base_path.as_os_str());
    os.push(format!(".{}.{}.{}", pid, seq, tag));
    PathBuf::from(os)
}

/// RAII guard that removes all registered temporary files on drop (including error/panic paths).
#[derive(Default)]
pub struct TempFileGuard {
    paths: Vec<PathBuf>,
}

impl TempFileGuard {
    pub fn new() -> Self {
        Self { paths: Vec::new() }
    }

    pub fn track(&mut self, path: PathBuf) -> PathBuf {
        self.paths.push(path.clone());
        path
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Computes the effective number of CGUs to use for `num_functions` and `total_weight`
/// given an optional user/caller override `requested_cgus`.
pub fn effective_cgu_count(
    num_functions: usize,
    total_weight: usize,
    requested_cgus: Option<usize>,
) -> usize {
    if num_functions <= 1 {
        return 1;
    }
    match requested_cgus {
        Some(n) => n.max(1).min(num_functions),
        None => {
            if num_functions < DEFAULT_MIN_FUNCTIONS_FOR_MULTI_CGU
                || total_weight < DEFAULT_MIN_WEIGHT_PER_CGU * 2
            {
                1
            } else {
                let threads = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1);
                let weight_cgus = (total_weight / DEFAULT_MIN_WEIGHT_PER_CGU).max(1);
                weight_cgus.min(threads).min(num_functions).max(1)
            }
        }
    }
}

/// Heuristic compilation weight for a MIR function combining basic block count and statement count.
pub fn function_weight(func: &MirFunction) -> usize {
    let stmt_count: usize = func.blocks.iter().map(|bb| bb.stmts.len()).sum();
    1 + func.blocks.len() * 4 + stmt_count
}

/// Deterministically partitions `functions` into `N` CGUs balanced by function count and
/// basic block weight.
///
/// Each returned inner `Vec<usize>` contains sorted indices into `functions`.
/// Every index in `0..functions.len()` appears in exactly one CGU.
pub fn partition_functions(
    functions: &[MirFunction],
    requested_cgus: Option<usize>,
) -> Vec<Vec<usize>> {
    if functions.is_empty() {
        return vec![Vec::new()];
    }

    let mut weighted: Vec<(usize, usize)> = functions
        .iter()
        .enumerate()
        .map(|(idx, f)| (idx, function_weight(f)))
        .collect();
    let total_weight: usize = weighted.iter().map(|(_, w)| *w).sum();

    let n_cgus = effective_cgu_count(functions.len(), total_weight, requested_cgus);
    if n_cgus <= 1 {
        return vec![(0..functions.len()).collect()];
    }

    // Sort function indices by descending weight, tie-breaking deterministically by original index.
    weighted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut bins: Vec<Vec<usize>> = vec![Vec::new(); n_cgus];
    let mut bin_weights: Vec<usize> = vec![0; n_cgus];

    // Greedy LPT assignment balancing weight first, then function count, then bin index.
    for (idx, weight) in weighted {
        let mut best_bin = 0;
        for b in 1..n_cgus {
            let cand_key = (bin_weights[b], bins[b].len(), b);
            let best_key = (bin_weights[best_bin], bins[best_bin].len(), best_bin);
            if cand_key < best_key {
                best_bin = b;
            }
        }
        bins[best_bin].push(idx);
        bin_weights[best_bin] += weight;
    }

    // Sort indices within each CGU ascending for deterministic source-order emission.
    for bin in &mut bins {
        bin.sort_unstable();
    }

    bins
}

/// Deterministically partitions `functions` into `N` contiguous CGUs balanced by cumulative
/// `function_weight`. Preserving contiguous source/module order keeps intra-module call chains
/// in the same CGU so LLVM can mark them `internal`, inline them, and dead-strip the callees.
pub fn partition_functions_contiguous(
    functions: &[MirFunction],
    requested_cgus: Option<usize>,
) -> Vec<Vec<usize>> {
    if functions.is_empty() {
        return vec![Vec::new()];
    }

    let weights: Vec<usize> = functions.iter().map(function_weight).collect();
    let total_weight: usize = weights.iter().sum();
    let n_cgus = effective_cgu_count(functions.len(), total_weight, requested_cgus);
    if n_cgus <= 1 {
        return vec![(0..functions.len()).collect()];
    }

    let mut bins: Vec<Vec<usize>> = Vec::with_capacity(n_cgus);
    let mut start = 0usize;
    let mut remaining_weight = total_weight;

    for bin_idx in 0..n_cgus {
        let bins_left = n_cgus - bin_idx;
        if bins_left == 1 {
            bins.push((start..functions.len()).collect());
            break;
        }
        let max_end = functions.len() - (bins_left - 1);
        let target = remaining_weight.div_ceil(bins_left);
        let mut acc = 0usize;
        let mut end = start;
        while end < max_end {
            acc += weights[end];
            end += 1;
            if acc >= target {
                break;
            }
        }
        bins.push((start..end).collect());
        remaining_weight = remaining_weight.saturating_sub(acc);
        start = end;
    }

    bins
}

#[cfg(test)]
mod tests {
    use super::*;
    use ichor_mir::{BasicBlock, MirStmt, Terminator};
    use ichor_ir_types::Type;

    fn make_dummy_fn(name: &str, num_blocks: usize, stmts_per_block: usize) -> MirFunction {
        let blocks = (0..num_blocks)
            .map(|id| BasicBlock {
                id,
                stmts: (0..stmts_per_block)
                    .map(|_| MirStmt::BoundsCheck {
                        index: ichor_mir::Operand::ConstInt(0, Type::I64),
                        len: 1,
                    })
                    .collect(),
                terminator: Terminator::Return(None),
                is_loop_header: false,
                loop_latch_target: None,
            })
            .collect();
        MirFunction {
            name: name.to_string(),
            params: Vec::new(),
            return_type: Type::Unit,
            multiversion: None,
            fast_math: false,
            locals: Vec::new(),
            blocks,
        }
    }

    #[test]
    fn small_program_falls_back_to_single_cgu() {
        let fns: Vec<MirFunction> = (0..10)
            .map(|i| make_dummy_fn(&format!("f{}", i), 2, 3))
            .collect();
        let total_weight: usize = fns.iter().map(function_weight).sum();
        assert_eq!(effective_cgu_count(fns.len(), total_weight, None), 1);
        let parts = partition_functions(&fns, None);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0], (0..10).collect::<Vec<_>>());
    }

    #[test]
    fn weight_based_auto_cgu_avoids_over_splitting_and_scales_for_large_builds() {
        // 32 light functions: >= DEFAULT_MIN_FUNCTIONS_FOR_MULTI_CGU, but low total weight -> 1 CGU.
        let light_fns: Vec<MirFunction> = (0..32)
            .map(|i| make_dummy_fn(&format!("light_{}", i), 2, 4))
            .collect();
        let light_weight: usize = light_fns.iter().map(function_weight).sum();
        assert!(light_weight < DEFAULT_MIN_WEIGHT_PER_CGU * 2);
        assert_eq!(effective_cgu_count(light_fns.len(), light_weight, None), 1);
        assert_eq!(partition_functions(&light_fns, None).len(), 1);

        // Explicit override must still be honored even for light workloads.
        assert_eq!(effective_cgu_count(light_fns.len(), light_weight, Some(4)), 4);
        assert_eq!(partition_functions(&light_fns, Some(4)).len(), 4);

        // Heavy workload scales up to available parallelism (at least 2 on multi-core hosts).
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let heavy_weight = DEFAULT_MIN_WEIGHT_PER_CGU * 2;
        assert_eq!(
            effective_cgu_count(64, heavy_weight, None),
            2usize.min(threads)
        );
        let very_heavy_weight = DEFAULT_MIN_WEIGHT_PER_CGU * 16;
        assert_eq!(
            effective_cgu_count(64, very_heavy_weight, None),
            threads.min(16).min(64)
        );
    }

    #[test]
    fn medium_workload_stays_single_cgu_by_default_and_honors_override() {
        // Mirrors synthetic_10m_200f: 201 functions (~6,207 total weight).
        let mut fns: Vec<MirFunction> = (0..200)
            .map(|i| make_dummy_fn(&format!("mod_fn_{}", i), 4, 3))
            .collect();
        fns.push(make_dummy_fn("main", 1, 402));
        let total_weight: usize = fns.iter().map(function_weight).sum();
        assert_eq!(total_weight, 6_207);

        // Automatic mode keeps medium workloads on 1 CGU for whole-program internal linkage.
        assert_eq!(effective_cgu_count(fns.len(), total_weight, None), 1);
        assert_eq!(partition_functions(&fns, None).len(), 1);
        assert_eq!(partition_functions_contiguous(&fns, None).len(), 1);

        // Explicit override still forces multi-CGU splitting.
        assert_eq!(effective_cgu_count(fns.len(), total_weight, Some(4)), 4);
        assert_eq!(partition_functions(&fns, Some(4)).len(), 4);
        assert_eq!(partition_functions_contiguous(&fns, Some(4)).len(), 4);
    }

    #[test]
    fn partitioning_is_deterministic_and_covers_all_functions() {
        let fns: Vec<MirFunction> = (0..32)
            .map(|i| make_dummy_fn(&format!("f{}", i), 1 + (i % 7), 1 + (i % 5)))
            .collect();
        let p1 = partition_functions(&fns, Some(4));
        let p2 = partition_functions(&fns, Some(4));
        assert_eq!(p1, p2, "partitioning must be deterministic");
        assert_eq!(p1.len(), 4);

        let mut seen: Vec<usize> = p1.iter().flatten().copied().collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..32).collect::<Vec<_>>());

        // Each bin should be sorted ascending
        for bin in &p1 {
            assert!(!bin.is_empty());
            let mut sorted = bin.clone();
            sorted.sort_unstable();
            assert_eq!(bin, &sorted);
        }
    }

    #[test]
    fn partitioning_balances_basic_block_weights() {
        // 4 heavy functions (20 blocks each) and 12 light functions (1 block each) across 4 CGUs.
        let mut fns = Vec::new();
        for i in 0..4 {
            fns.push(make_dummy_fn(&format!("heavy_{}", i), 20, 10));
        }
        for i in 0..12 {
            fns.push(make_dummy_fn(&format!("light_{}", i), 1, 1));
        }
        let parts = partition_functions(&fns, Some(4));
        assert_eq!(parts.len(), 4);
        let weights: Vec<usize> = parts
            .iter()
            .map(|bin| bin.iter().map(|&idx| function_weight(&fns[idx])).sum())
            .collect();
        let min_w = *weights.iter().min().unwrap();
        let max_w = *weights.iter().max().unwrap();
        assert_eq!(
            min_w, max_w,
            "symmetric heavy+light workload should balance evenly: {:?}",
            weights
        );
    }

    #[test]
    fn temp_file_guard_cleans_up_on_drop() {
        let base = std::env::temp_dir().join("ichor_cgu_guard_test");
        let p1 = unique_temp_path(&base, "cgu0.ll");
        let p2 = unique_temp_path(&base, "cgu1.ll");
        assert_ne!(p1, p2);
        {
            let mut guard = TempFileGuard::new();
            std::fs::write(&p1, "test1").unwrap();
            std::fs::write(&p2, "test2").unwrap();
            guard.track(p1.clone());
            guard.track(p2.clone());
            assert!(p1.exists() && p2.exists());
        }
        assert!(!p1.exists() && !p2.exists());
    }

    #[test]
    fn contiguous_partitioning_is_deterministic_contiguous_and_complete() {
        let fns: Vec<MirFunction> = (0..32)
            .map(|i| make_dummy_fn(&format!("f{}", i), 1 + (i % 5), 1 + (i % 4)))
            .collect();
        let p1 = partition_functions_contiguous(&fns, Some(4));
        let p2 = partition_functions_contiguous(&fns, Some(4));
        assert_eq!(p1, p2);
        assert_eq!(p1.len(), 4);

        let mut expected = 0usize;
        for bin in &p1 {
            assert!(!bin.is_empty());
            for &idx in bin {
                assert_eq!(idx, expected, "indices must be strictly contiguous");
                expected += 1;
            }
        }
        assert_eq!(expected, fns.len());
    }
}
