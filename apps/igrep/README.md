# `igrep` — Fast Ripgrep/bgrep-Compatible Search CLI in Ichor

`igrep` is a fast, native, feature-competitive CLI search tool written in [Ichor](../../README.md), implementing a ripgrep (`rg`) / `bgrep`-compatible interface with `.gitignore` awareness, a pure-Ichor Thompson NFA regex engine, SIMD-accelerated literal scanning, and fused multicore directory traversal + search.

## Highlights

- **Single tiny native binary**: **183.7 KiB** (`ichor build apps/igrep --release`) — **19.5x smaller** than `bgrep 0.1.10` (3.50 MiB).
- **100% exact output & exit-code parity** with `bgrep 0.1.10` across all benchmarked repository workloads.
- **Fast multicore search**: Wins **7/7** workloads against `bgrep 0.1.10` (**1.12x geometric mean speedup**, up to **1.36x** on `--files` and **1.18x** on `-l`) and beats `ripgrep 14.1.0` by **1.8x–2.8x** across all 7 workloads on the Ichor repository.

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
| `walker.ichor` | Recursive directory walker + level-2 balanced fused parallel walk-and-search |
| `gitignore.ichor` | Hierarchical `.gitignore`, `.ignore`, and `.git/info/exclude` matcher with O(1) literal and `*.ext` fast paths |
| `glob.ichor` | Glob matcher (`*`, `**`, `?`, `[...]`, `{a,b}`) and built-in file-type registry (`-t`/`-T`) |
| `regex.ichor` | Pure-Ichor Thompson NFA regex compiler & matcher with literal-prefix boundary analysis, deterministic anchored suffix fast-path, and O(1) state-vector swapping |
| `search.ichor` | Zero-per-line-allocation buffer scanner (`memmem`/`memmem_ci` whole-buffer scan, lazy `memrchr` line-start lookup, fstat-free single-`read()` fast path for files `< 256 KiB`, binary NUL check, context lines, `-o`, `--json`) |
| `buf.ichor` | Growable byte buffers, `I64Vec`, `StrList` (with in-place quicksort), and inline integer/JSON formatting helpers |

Minimal POSIX/C11 helpers were added to `runtime/ichor_rt.c` and exposed via `std/sys/ffi.ichor`: directory iteration (`ichor_rt_dir_open`/`next`/`close`), path metadata (`ichor_rt_is_dir`, `ichor_rt_is_symlink`, `ichor_rt_isatty`), portable SIMD (`AVX2`/`SSE2`/`NEON`) + 64-bit SWAR byte/substring scanners (`ichor_rt_memchr`, `ichor_rt_memrchr`, `ichor_rt_memcmp`, `ichor_rt_memmem`, `ichor_rt_memmem_ci`, `ichor_rt_count_byte`), and a lightweight POSIX `pthread` worker runner (`ichor_rt_parallel_run`).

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
- **Corpus**: `/app/Ichor` (863 searchable files, 9.27 MiB)
- **igrep**: `igrep 0.1.0 (Ichor)` — **183.7 KiB** (`188,120` bytes)
- **bgrep**: `0.1.10` (`linux-x64`, AVX2) — **3.50 MiB** (`3,671,080` bytes, SHA-256 `b477dbabfda82428...`)
- **rg (reference)**: `ripgrep 14.1.0`
- **Protocol**: 5 warmups + 35 ABBA-interleaved wall-clock samples; 100% exact sorted-output & exit-code parity verified on every workload.

| Workload | Lines | Parity | `igrep` med (IQR / p95) | `bgrep 0.1.10` med (IQR / p95) | `igrep` vs `bgrep` | `rg` med |
| --- | ---: | :---: | ---: | ---: | ---: | ---: |
| File enumeration (`--files .`) | 863 | exact | 4.39 ms (0.53 / 5.09) | 5.97 ms (0.34 / 7.16) | **1.36x** | 12.21 ms |
| Common literal (`-F 'fn ' .`) | 8526 | exact | 8.73 ms (0.59 / 9.94) | 9.26 ms (0.88 / 10.18) | **1.06x** | 17.75 ms |
| Rare literal (`-F 'ichor_rt_memmem' .`) | 16 | exact | 7.91 ms (0.36 / 8.46) | 8.34 ms (0.82 / 10.21) | **1.06x** | 14.19 ms |
| Case-insensitive literal (`-F -i 'capability' .`) | 387 | exact | 8.28 ms (0.94 / 8.93) | 8.81 ms (0.95 / 10.44) | **1.06x** | 16.03 ms |
| Regex (`'fn [a-z_]+\(' .`) | 7328 | exact | 8.48 ms (0.35 / 9.07) | 9.32 ms (1.26 / 10.86) | **1.10x** | 16.55 ms |
| Count per file (`-F -c 'unsafe' .`) | 161 | exact | 7.98 ms (0.38 / 8.60) | 8.63 ms (0.82 / 10.02) | **1.08x** | 14.77 ms |
| Matching files (`-F -l 'unsafe' .`) | 161 | exact | 8.04 ms (0.88 / 10.12) | 9.48 ms (1.00 / 11.11) | **1.18x** | 14.65 ms |

- **Geometric mean speedup (`igrep` vs `bgrep 0.1.10`)**: **1.12x** (winning **7/7** workloads; **1.8x–2.8x faster** than `ripgrep 14.1.0`)
- **Binary size ratio (`bgrep / igrep`)**: **19.5x smaller** (`183.7 KiB` vs `3.50 MiB`)
