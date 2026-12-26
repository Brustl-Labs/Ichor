#!/usr/bin/env python3
"""
Deterministic dual-language (.ichor and .rs) multi-module workload generator
and custom workload loader for compile-speed benchmarking.

All Ichor source files are strictly validated to use the `.ichor` extension.
"""

from __future__ import annotations

import json
import shutil
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Optional, Tuple

DEFAULT_WORKLOAD_NAME = "synthetic_10m_200f"
DEFAULT_NUM_MODULES = 10
DEFAULT_FUNCTIONS_PER_MODULE = 20
ICHOR_EXTENSION = ".ichor"
CUSTOM_WORKLOADS_DIR = Path(__file__).resolve().parent / "workloads"


@dataclass
class MaterializedWorkload:
    """A materialized pair of equivalent .ichor and .rs projects on disk."""

    name: str
    num_modules: int
    num_functions: int
    ichor_dir: Path
    ichor_entry: Path
    ichor_files: List[Path]
    ichor_loc: int
    rust_dir: Path
    rust_entry: Path
    rust_files: List[Path]
    rust_loc: int
    mutation_ichor_file: Path
    mutation_rust_file: Path
    mutation_marker_ichor: str
    mutation_marker_rust: str

    def apply_single_fn_mutation(self, revision: int) -> None:
        """
        Deterministically mutates a single function body in both `.ichor` and
        `.rs` projects while preserving identical runtime semantics for parity.
        """
        delta = revision + 1
        _replace_marked_line(
            self.mutation_ichor_file,
            self.mutation_marker_ichor,
            f"    let mut acc = x + {delta}; // {self.mutation_marker_ichor}",
        )
        _replace_marked_line(
            self.mutation_rust_file,
            self.mutation_marker_rust,
            f"    let mut acc = x + {delta}; // {self.mutation_marker_rust}",
        )


def _replace_marked_line(path: Path, marker: str, replacement_line: str) -> None:
    lines = path.read_text(encoding="utf-8").splitlines()
    replaced = False
    new_lines: List[str] = []
    for line in lines:
        if marker in line:
            new_lines.append(replacement_line)
            replaced = True
        else:
            new_lines.append(line)
    if not replaced:
        raise ValueError(f"Mutation marker {marker!r} not found in {path}")
    path.write_text("\n".join(new_lines) + "\n", encoding="utf-8")


def validate_ichor_files(files: List[Path]) -> None:
    """Enforces that every Ichor benchmark source file uses the `.ichor` extension."""
    if not files:
        raise ValueError("Ichor workload must contain at least one `.ichor` file")
    for path in files:
        if path.suffix != ICHOR_EXTENSION:
            raise ValueError(
                f"Invalid Ichor benchmark source file `{path}`: "
                f"all Ichor source files must use the `{ICHOR_EXTENSION}` extension"
            )


def _count_loc(files: List[Path]) -> int:
    total = 0
    for f in files:
        text = f.read_text(encoding="utf-8")
        total += text.count("\n") + (0 if text.endswith("\n") else 1)
    return total


def generate_synthetic_workload(
    dest_root: Path,
    num_modules: int = DEFAULT_NUM_MODULES,
    functions_per_module: int = DEFAULT_FUNCTIONS_PER_MODULE,
    name: Optional[str] = None,
) -> MaterializedWorkload:
    """
    Deterministically generates equivalent multi-module `.ichor` and `.rs`
    projects with `num_modules` modules and `num_modules * functions_per_module`
    functions (default: 10 modules, 200 functions).
    """
    if num_modules < 1 or functions_per_module < 1:
        raise ValueError("num_modules and functions_per_module must be >= 1")

    total_fns = num_modules * functions_per_module
    wl_name = name or f"synthetic_{num_modules}m_{total_fns}f"

    ichor_dir = dest_root / wl_name / "ichor"
    rust_dir = dest_root / wl_name / "rust"
    if ichor_dir.exists():
        shutil.rmtree(ichor_dir)
    if rust_dir.exists():
        shutil.rmtree(rust_dir)
    ichor_dir.mkdir(parents=True, exist_ok=True)
    rust_dir.mkdir(parents=True, exist_ok=True)

    marker = "ICHOR_BENCH_MUTATE_LINE"

    ichor_imports: List[str] = []
    ichor_calls: List[str] = []
    ichor_files: List[Path] = []

    rust_mods: List[str] = []
    rust_calls: List[str] = []
    rust_files: List[Path] = []

    for m in range(num_modules):
        ich_mod_lines: List[str] = []
        rs_mod_lines: List[str] = []

        for f in range(functions_per_module):
            idx = m * functions_per_module + f
            a = (idx % 17) + 1
            b = (idx % 13) + 3
            c = (idx % 7) + 2
            threshold = 50 + (idx % 11) * 10
            is_target = m == 0 and f == 0

            init_suffix = f" // {marker}" if is_target else ""
            ich_mod_lines.append(
                f"fn mod_{m}_fn_{f}(x: i64) -> i64 {{\n"
                f"    let mut acc = x + {a};{init_suffix}\n"
                f"    let y = acc * {b};\n"
                f"    if y > {threshold} {{\n"
                f"        acc = y - {a};\n"
                f"    }} else {{\n"
                f"        acc = y + {b};\n"
                f"    }}\n"
                f"    let z = acc + {c};\n"
                f"    return z;\n"
                f"}}\n"
            )
            rs_mod_lines.append(
                f"pub fn mod_{m}_fn_{f}(x: i64) -> i64 {{\n"
                f"    let mut acc = x + {a};{init_suffix}\n"
                f"    let y = acc * {b};\n"
                f"    if y > {threshold} {{\n"
                f"        acc = y - {a};\n"
                f"    }} else {{\n"
                f"        acc = y + {b};\n"
                f"    }}\n"
                f"    let z = acc + {c};\n"
                f"    z\n"
                f"}}\n"
            )
            arg = idx % 23
            ichor_calls.append(f"    total += mod_{m}_fn_{f}({arg});")
            rust_calls.append(f"    total += mod_{m}::mod_{m}_fn_{f}({arg});")

        ich_mod_path = ichor_dir / f"mod_{m}{ICHOR_EXTENSION}"
        rs_mod_path = rust_dir / f"mod_{m}.rs"
        ich_mod_path.write_text("\n".join(ich_mod_lines), encoding="utf-8")
        rs_mod_path.write_text("\n".join(rs_mod_lines), encoding="utf-8")
        ichor_files.append(ich_mod_path)
        rust_files.append(rs_mod_path)
        ichor_imports.append(f"import mod_{m};")
        rust_mods.append(f"mod mod_{m};")

    ichor_entry = ichor_dir / f"main{ICHOR_EXTENSION}"
    ichor_entry.write_text(
        "\n".join(ichor_imports)
        + "\n\nfn main() {\n"
        + "    let mut total = 0;\n"
        + "\n".join(ichor_calls)
        + "\n    println_i64(total);\n}\n",
        encoding="utf-8",
    )
    ichor_files.append(ichor_entry)

    rust_entry = rust_dir / "main.rs"
    rust_entry.write_text(
        "\n".join(rust_mods)
        + "\n\nfn main() {\n"
        + "    let mut total = 0i64;\n"
        + "\n".join(rust_calls)
        + '\n    println!("{}", total);\n}\n',
        encoding="utf-8",
    )
    rust_files.append(rust_entry)

    validate_ichor_files(ichor_files)

    return MaterializedWorkload(
        name=wl_name,
        num_modules=num_modules,
        num_functions=total_fns,
        ichor_dir=ichor_dir,
        ichor_entry=ichor_entry,
        ichor_files=sorted(ichor_files),
        ichor_loc=_count_loc(ichor_files),
        rust_dir=rust_dir,
        rust_entry=rust_entry,
        rust_files=sorted(rust_files),
        rust_loc=_count_loc(rust_files),
        mutation_ichor_file=ichor_dir / f"mod_0{ICHOR_EXTENSION}",
        mutation_rust_file=rust_dir / "mod_0.rs",
        mutation_marker_ichor=marker,
        mutation_marker_rust=marker,
    )


def discover_custom_workloads(workloads_dir: Path = CUSTOM_WORKLOADS_DIR) -> List[str]:
    """Lists names of custom workloads present under `benchmarks/compile_speed/workloads/`."""
    if not workloads_dir.is_dir():
        return []
    names: List[str] = []
    for entry in sorted(workloads_dir.iterdir()):
        if entry.is_dir() and (entry / "ichor").is_dir() and (entry / "rust").is_dir():
            names.append(entry.name)
    return names


def load_custom_workload(
    name: str,
    dest_root: Path,
    workloads_dir: Path = CUSTOM_WORKLOADS_DIR,
) -> MaterializedWorkload:
    """
    Copies a custom workload from `workloads_dir/<name>/` into `dest_root` so
    incremental mutations never modify tracked source files.
    """
    src_root = workloads_dir / name
    if not src_root.is_dir():
        raise FileNotFoundError(f"Custom workload `{name}` not found under {workloads_dir}")

    src_ichor = src_root / "ichor"
    src_rust = src_root / "rust"
    if not src_ichor.is_dir() or not src_rust.is_dir():
        raise ValueError(
            f"Custom workload `{name}` must contain both `ichor/` and `rust/` directories"
        )

    dst_root = dest_root / name
    if dst_root.exists():
        shutil.rmtree(dst_root)
    shutil.copytree(src_root, dst_root)

    ichor_dir = dst_root / "ichor"
    rust_dir = dst_root / "rust"

    ichor_files = sorted(p for p in ichor_dir.rglob("*") if p.is_file())
    validate_ichor_files(ichor_files)

    rust_files = sorted(p for p in rust_dir.rglob("*.rs") if p.is_file())
    if not rust_files:
        raise ValueError(f"Custom workload `{name}` has no `.rs` files in `rust/`")

    meta_path = dst_root / "workload.json"
    meta: Dict[str, object] = {}
    if meta_path.is_file():
        meta = json.loads(meta_path.read_text(encoding="utf-8"))

    ichor_entry = ichor_dir / str(meta.get("ichor_entry", f"main{ICHOR_EXTENSION}"))
    rust_entry = rust_dir / str(meta.get("rust_entry", "main.rs"))
    if not ichor_entry.is_file():
        raise FileNotFoundError(f"Missing Ichor entry file: {ichor_entry}")
    if not rust_entry.is_file():
        raise FileNotFoundError(f"Missing Rust entry file: {rust_entry}")

    mutation_ichor = ichor_dir / str(meta.get("mutation_ichor_file", f"mod_0{ICHOR_EXTENSION}"))
    mutation_rust = rust_dir / str(meta.get("mutation_rust_file", "mod_0.rs"))
    marker = str(meta.get("mutation_marker", "ICHOR_BENCH_MUTATE_LINE"))

    return MaterializedWorkload(
        name=name,
        num_modules=int(meta.get("num_modules", max(1, len(ichor_files) - 1))),
        num_functions=int(meta.get("num_functions", 0)),
        ichor_dir=ichor_dir,
        ichor_entry=ichor_entry,
        ichor_files=ichor_files,
        ichor_loc=_count_loc(ichor_files),
        rust_dir=rust_dir,
        rust_entry=rust_entry,
        rust_files=rust_files,
        rust_loc=_count_loc(rust_files),
        mutation_ichor_file=mutation_ichor,
        mutation_rust_file=mutation_rust,
        mutation_marker_ichor=marker,
        mutation_marker_rust=marker,
    )


def materialize_workload(
    name: str,
    dest_root: Path,
    num_modules: int = DEFAULT_NUM_MODULES,
    functions_per_module: int = DEFAULT_FUNCTIONS_PER_MODULE,
    workloads_dir: Path = CUSTOM_WORKLOADS_DIR,
) -> MaterializedWorkload:
    """Materializes either the built-in synthetic workload or a named custom workload."""
    if name == DEFAULT_WORKLOAD_NAME:
        return generate_synthetic_workload(
            dest_root=dest_root,
            num_modules=num_modules,
            functions_per_module=functions_per_module,
            name=DEFAULT_WORKLOAD_NAME,
        )
    return load_custom_workload(name=name, dest_root=dest_root, workloads_dir=workloads_dir)
