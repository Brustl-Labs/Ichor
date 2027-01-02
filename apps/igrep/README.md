# `igrep` — Fast Ripgrep/bgrep-Compatible Search CLI in Ichor

`igrep` is a fast, native, feature-competitive CLI search tool written in [Ichor](../../README.md), implementing a ripgrep (`rg`) / `bgrep`-compatible interface with `.gitignore` awareness, a pure-Ichor Thompson NFA regex engine, SIMD-accelerated literal scanning, and fused multicore directory traversal + search.

## Highlights

- **Single tiny native binary**: **175.5 KiB** (`ichor build apps/igrep --release`) — **20.4x smaller** than `bgrep 0.1.10` (3.50 MiB).
- **100% exact output & exit-code parity** with `bgrep 0.1.10` across all benchmarked repository workloads.
- **Fast multicore search**: Beats `ripgrep 14.1.0` across all 7 workloads on the Ichor repository (1.3x–2.7x faster) and is competitive with / faster than `bgrep 0.1.10` (1.34x faster on `--files`, 1.03x on `-l`, 0.96x on common literals, 0.93x geometric mean across all 7 workloads).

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
| `regex.ichor` | Pure-Ichor Thompson NFA regex compiler & matcher with literal & prefix-prefilter extraction |
| `search.ichor` | Zero-per-line-allocation buffer scanner (`memmem`/`memmem_ci` whole-buffer scan, binary NUL check, context lines, `-o`, `--json`) |
| `buf.ichor` | Growable byte buffers, `I64Vec`, `StrList` (with in-place quicksort), and JSON escaping helpers |

Minimal POSIX/C11 helpers were added to `runtime/ichor_rt.c` and exposed via `std/sys/ffi.ichor`: directory iteration (`ichor_rt_dir_open`/`next`/`close`), path metadata (`ichor_rt_is_dir`, `ichor_rt_is_symlink`, `ichor_rt_isatty`), byte/substring scanning (`ichor_rt_memchr`, `ichor_rt_memrchr`, `ichor_rt_memcmp`, `ichor_rt_memmem`, `ichor_rt_memmem_ci`, `ichor_rt_count_byte`), and a lightweight POSIX `pthread` worker runner (`ichor_rt_parallel_run`).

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
- **Corpus**: `/app/Ichor` (862 searchable files, 9.23 MiB)
- **igrep**: `igrep 0.1.0 (Ichor)` — **175.5 KiB** (`179,664` bytes)
- **bgrep**: `0.1.10` (`linux-x64`, AVX2) — **3.50 MiB** (`3,671,080` bytes, SHA-256 `b477dbabfda82428...`)
- **rg (reference)**: `ripgrep 14.1.0`

| Workload | Lines | Parity | `igrep` med (IQR / p95) | `bgrep 0.1.10` med (IQR / p95) | `igrep` vs `bgrep` | `rg` med |
| --- | ---: | :---: | ---: | ---: | ---: | ---: |
| File enumeration (`--files .`) | 862 | exact | 4.77 ms (0.23 / 5.19) | 6.38 ms (0.65 / 6.89) | **1.34x** | 12.98 ms |
| Common literal (`-F 'fn ' .`) | 8516 | exact | 10.23 ms (0.89 / 10.87) | 9.83 ms (0.99 / 11.56) | **0.96x** | 18.37 ms |
| Rare literal (`-F 'ichor_rt_memmem' .`) | 14 | exact | 10.93 ms (1.37 / 11.99) | 9.84 ms (1.57 / 11.94) | **0.90x** | 16.82 ms |
| Case-insensitive literal (`-F -i 'capability' .`) | 385 | exact | 12.99 ms (1.00 / 14.20) | 9.24 ms (0.96 / 11.00) | **0.71x** | 16.92 ms |
| Regex (`'fn [a-z_]+\(' .`) | 7321 | exact | 13.71 ms (0.68 / 16.83) | 10.04 ms (1.21 / 11.27) | **0.73x** | 18.44 ms |
| Count per file (`-F -c 'unsafe' .`) | 160 | exact | 10.04 ms (0.51 / 10.76) | 9.42 ms (0.69 / 10.29) | **0.94x** | 16.22 ms |
| Matching files (`-F -l 'unsafe' .`) | 160 | exact | 10.11 ms (1.03 / 11.43) | 10.45 ms (0.87 / 11.45) | **1.03x** | 16.86 ms |

- **Geometric mean speedup (`igrep` vs `bgrep 0.1.10`)**: **0.93x**
- **Binary size ratio (`bgrep / igrep`)**: **20.4x smaller** (`175.5 KiB` vs `3.50 MiB`)
