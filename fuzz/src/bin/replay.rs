//! Deterministic in-process corpus and regression replay runner for all Ichor fuzz targets.
//!
//! Usage:
//!   ichor-fuzz-replay [--target=<name>|all] [--fuzz-dir=<path>] [--smoke-runs=<N>]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ichor_fuzz::mutator::{mutate_ichor_bytes, XorShift64};
use ichor_fuzz::{find_target, ALL_TARGETS, MAX_FUZZ_INPUT_LEN};

fn collect_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name == ".gitkeep" || name == "README.md" {
                    continue;
                }
            }
            files.push(path);
        }
    }
    files.sort();
    files
}

fn main() {
    let mut target_filter: Option<String> = None;
    let mut fuzz_dir = PathBuf::from("fuzz");
    let mut smoke_runs: usize = 0;

    for arg in std::env::args().skip(1) {
        if let Some(t) = arg.strip_prefix("--target=") {
            if t != "all" {
                target_filter = Some(t.to_string());
            }
        } else if let Some(d) = arg.strip_prefix("--fuzz-dir=") {
            fuzz_dir = PathBuf::from(d);
        } else if let Some(n) = arg.strip_prefix("--smoke-runs=") {
            smoke_runs = n.parse().unwrap_or_else(|_| {
                eprintln!("error: invalid --smoke-runs value `{}`", n);
                std::process::exit(2);
            });
        } else if arg == "--list" {
            for t in ALL_TARGETS {
                println!(
                    "{}\tstructure_aware={}",
                    t.name, t.structure_aware
                );
            }
            return;
        } else {
            eprintln!("unknown argument: {}", arg);
            eprintln!("usage: ichor-fuzz-replay [--target=<name>|all] [--fuzz-dir=<path>] [--smoke-runs=<N>] [--list]");
            std::process::exit(2);
        }
    }

    let targets: Vec<_> = if let Some(name) = target_filter {
        match find_target(&name) {
            Some(t) => vec![t],
            None => {
                eprintln!("error: unknown fuzz target `{}`", name);
                std::process::exit(2);
            }
        }
    } else {
        ALL_TARGETS.iter().collect()
    };

    let start = Instant::now();
    let mut total_inputs = 0usize;

    for target in targets {
        let t_start = Instant::now();
        let corpus_dir = fuzz_dir.join("corpus").join(target.name);
        let reg_dir = fuzz_dir.join("regressions").join(target.name);

        let corpus_files = collect_files(&corpus_dir);
        let reg_files = collect_files(&reg_dir);

        let mut seeds: Vec<Vec<u8>> = Vec::new();
        for path in corpus_files.iter().chain(reg_files.iter()) {
            let bytes = fs::read(path).unwrap_or_else(|e| {
                eprintln!("error: failed to read `{}`: {}", path.display(), e);
                std::process::exit(1);
            });
            let bounded = &bytes[..bytes.len().min(MAX_FUZZ_INPUT_LEN)];
            (target.run)(bounded);
            seeds.push(bounded.to_vec());
            total_inputs += 1;
        }

        if smoke_runs > 0 {
            let mut rng = XorShift64::new(0x1C40_0000_0000_0001 ^ (target.name.len() as u64));
            for i in 0..smoke_runs {
                let base: &[u8] = if !seeds.is_empty() {
                    &seeds[i % seeds.len()]
                } else {
                    b""
                };
                let mutated = if target.structure_aware {
                    mutate_ichor_bytes(base, 2048, rng.next_u64())
                } else {
                    let mut buf = base.to_vec();
                    if buf.is_empty() {
                        let len = 1 + rng.next_range(32);
                        for _ in 0..len {
                            buf.push(rng.next_u8());
                        }
                    } else {
                        let idx = rng.next_range(buf.len());
                        buf[idx] ^= 1u8 << rng.next_range(8);
                        if rng.next_range(3) == 0 && buf.len() < 1024 {
                            buf.push(rng.next_u8());
                        }
                    }
                    buf
                };
                (target.run)(&mutated);
                total_inputs += 1;
            }
        }

        println!(
            "[ok] {:24} corpus={:<3} regressions={:<3} smoke={:<5} ({:.2}ms)",
            target.name,
            corpus_files.len(),
            reg_files.len(),
            smoke_runs,
            t_start.elapsed().as_secs_f64() * 1000.0
        );
    }

    println!(
        "replayed {} total input(s) cleanly in {:.2}ms",
        total_inputs,
        start.elapsed().as_secs_f64() * 1000.0
    );
}
