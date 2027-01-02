# `igrep` — Fast Ripgrep/bgrep-Compatible Search CLI in Ichor

`igrep` is a fast, native, feature-competitive CLI search tool written in [Ichor](../../README.md), implementing a ripgrep (`rg`) / `bgrep`-compatible interface with `.gitignore` awareness, a pure-Ichor Thompson NFA regex engine, SIMD-accelerated literal scanning, and fused multicore directory traversal + search.

## Highlights

- **Single tiny native binary**: **204.9 KiB** (`ichor build apps/igrep --release`) — **17.5x smaller** than `bgrep 0.1.10` (3.50 MiB).
- **100% exact output & exit-code parity** with `bgrep 0.1.10` across all benchmarked repository workloads.
- **Fast multicore search**: Wins **7/7** workloads against `bgrep 0.1.10` (**1.21x geometric mean speedup**, up to **1.40x** on `--files` and **1.23x** on regex) and beats `ripgrep 14.1.0` by **2.0x–3.2x** across all 7 workloads on the Ichor repository.

## Building & Running

```bash
# Build release binary
ichor build apps/igrep --release -o /tmp/igrep

# Search the current repository
/tmp/igrep "fn [a-z_]+\(" .

# Fixed-string case-insensitive search with line numbers
/tmp/igrep -F -i -n capability .

# List searchable files respecting .gitignore
/tmp/igrep --files .
```

## Architecture

`apps/igrep/src/` is organized into focused Ichor modules:

| Module | Responsibility |
| --- | --- |
| `main.ichor` | Entry point, stdin/file/directory dispatch, parallel worker pool, JSON summary |
| `cli.ichor` | `rg`/`bgrep`-compatible CLI flag parser (`-F`, `-i`, `-S`, `-w`, `-x`, `-v`, `-A`/`-B`/`-C`, `-g`, `-t`, `--json`, etc.) |
| `walker.ichor` | Recursive directory walker + `openat`/`getdents64` batch traversal with dynamic work-stealing directory & large-dir file queues |
| `gitignore.ichor` | Hierarchical `.gitignore`, `.ignore`, and `.git/info/exclude` matcher with `openat` loading, O(1) literal/`*.ext` fast paths, and byte prechecks |
| `glob.ichor` | Glob matcher (`*`, `**`, `?`, `[...]`, `{a,b}`) and built-in file-type registry (`-t`/`-T`) |
| `regex.ichor` | Pure-Ichor Thompson NFA regex compiler & matcher with literal-prefix boundary analysis, hoisted-bitmap anchored suffix fast-path, and O(1) state-vector swapping |
| `search.ichor` | Zero-per-line-allocation buffer scanner (`openat` relative opens, runtime-dispatched AVX2/SSE2 `memmem`/`memmem_ci` whole-buffer scan, lazy binary NUL check, lazy `memrchr` line-start lookup, batched output formatting, context lines, `-o`, `--json`) |
| `buf.ichor` | Growable byte buffers, `I64Vec`, `StrList` (with in-place quicksort), and inline integer/JSON formatting helpers |

Minimal POSIX/C11 helpers were added to `runtime/ichor_rt.c` and exposed via `std/sys/ffi.ichor`: `openat` + `getdents64` batch directory reading (`ichor_rt_openat`, `ichor_rt_dir_read_batch`, with portable `opendir`/`readdir` fallback), path metadata (`ichor_rt_is_dir`, `ichor_rt_is_symlink`, `ichor_rt_isatty`), runtime-dispatched `AVX2` / portable `SSE2` / `NEON` / 64-bit SWAR byte/substring scanners (`ichor_rt_memchr`, `ichor_rt_memrchr`, `ichor_rt_memcmp`, `ichor_rt_memmem`, `ichor_rt_memmem_ci`, `ichor_rt_count_byte`), and a lightweight POSIX `pthread` worker runner (`ichor_rt_parallel_run`).

## Supported CLI Flags

- **Pattern & matching**: `-F`/`--fixed-strings`, `-e`/`--regexp`, `-i`/`--ignore-case`, `-s`/`--case-sensitive`, `-S`/`--smart-case`, `-w`/`--word-regexp`, `-x`/`--line-regexp`, `-v`/`--invert-match`
- **Output modes**: `-n`/`--line-number`, `-N`/`--no-line-number`, `-H`/`--with-filename`, `-I`/`--no-filename`, `-c`/`--count`, `-l`/`--files-with-matches`, `--files-without-match`, `--files`, `-m`/`--max-count`, `-A`/`-B`/`-C` context lines, `-o`/`--only-matching`, `-q`/`--quiet`, `--json` (ripgrep JSONL schema)
- **Filtering & traversal**: `-.`/`--hidden`, `--no-ignore`, `-u`/`-uu`/`-uuu`, `-a`/`--text`, `-g`/`--glob`, `-G`/`--iglob`, `-t`/`--type`, `-T`/`--type-not`, `-d`/`--max-depth`, `--sort path`, `--sortr path`, `--sort-files`, `-j`/`--threads`
- **Standard conventions**: `--` end-of-options, stdin streaming when no paths are passed on a non-TTY or `-` is given, `-h`/`--help`, `-V`/`--version`, exit codes `0` (match), `1` (no match), `2` (error).

## Testing

```bash
python3 apps/igrep/tests/test_igrep.py
```

Pass `--bgrep-bin /path/to/bgrep` to also run the full-repository parity checks against `bgrep 0.1.10`.

## Benchmarks: `igrep` vs `bgrep 0.1.10`

Reproduce with:

```bash
python3 benchmarks/bench_igrep.py --samples 35 --warmup 5 --include-rg
```

The harness automatically downloads the official `bgrep 0.1.10` binary from `https://anoma.ly/release/bgrep/cli/stable.json`, verifies its SHA-256 checksum, verifies 100% exact exit-code and sorted-output parity on every workload, and runs 5 warmups + 35 ABBA-interleaved timed samples.

### Measured Results

- **Host**: `Linux x86_64` (4 logical CPUs, AVX2)
- **Corpus**: `/app/Ichor` (863 searchable files, 9.34 MiB)
- **igrep**: `igrep 0.1.0 (Ichor)` — **204.9 KiB** (`209,784` bytes)
- **bgrep**: `0.1.10` (`linux-x64`, AVX2) — **3.50 MiB** (`3,671,080` bytes, SHA-256 `b477dbabfda82428...`)
- **rg (reference)**: `ripgrep 14.1.0`
- **Protocol**: 5 warmups + 35 ABBA-interleaved wall-clock samples; 100% exact sorted-output & exit-code parity verified on every workload.

| Workload | Lines | Parity | `igrep` med (IQR / p95) | `bgrep 0.1.10` med (IQR / p95) | `igrep` vs `bgrep` | `rg` med |
| --- | ---: | :---: | ---: | ---: | ---: | ---: |
| File enumeration (`--files .`) | 863 | exact | 4.22 ms (0.51 / 4.98) | 5.91 ms (0.51 / 6.67) | **1.40x** | 13.31 ms |
| Common literal (`-F 'fn ' .`) | 8544 | exact | 7.79 ms (0.51 / 8.92) | 9.09 ms (1.02 / 10.57) | **1.17x** | 17.76 ms |
| Rare literal (`-F 'ichor_rt_memmem' .`) | 20 | exact | 7.90 ms (0.68 / 9.11) | 9.49 ms (1.21 / 10.72) | **1.20x** | 15.78 ms |
| Case-insensitive literal (`-F -i 'capability' .`) | 387 | exact | 7.70 ms (0.46 / 8.90) | 8.74 ms (0.84 / 11.02) | **1.13x** | 15.99 ms |
| Regex (`'fn [a-z_]+\(' .`) | 7344 | exact | 8.09 ms (0.59 / 9.65) | 9.96 ms (1.63 / 12.13) | **1.23x** | 18.32 ms |
| Count per file (`-F -c 'unsafe' .`) | 162 | exact | 7.72 ms (0.82 / 9.39) | 9.09 ms (1.71 / 11.07) | **1.18x** | 16.25 ms |
| Matching files (`-F -l 'unsafe' .`) | 162 | exact | 8.40 ms (1.01 / 9.39) | 10.10 ms (1.00 / 11.55) | **1.20x** | 16.62 ms |

- **Geometric mean speedup (`igrep` vs `bgrep 0.1.10`)**: **1.21x** (winning **7/7** workloads; **2.0x–3.2x faster** than `ripgrep 14.1.0`)
- **Binary size ratio (`bgrep / igrep`)**: **17.5x smaller** (`204.9 KiB` vs `3.50 MiB`)
