#!/usr/bin/env python3
"""Deterministic, offline, fixed-seed dataset generators for Ichor benchmarks.

All generators use an explicit 31-bit LCG (max intermediate value < 2.4e18 < i64::MAX)
so that Ichor, Rust, C, and Blood implementations can reproduce or consume the exact
same deterministic dataset without network access or platform-specific PRNG divergence.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
from typing import Any, Callable, Dict, Tuple

LCG_MUL = 1103515245
LCG_INC = 12345
LCG_MASK = 2147483647  # 2^31 - 1


def lcg_next(state: int) -> int:
    """Advance the cross-language 31-bit LCG deterministically."""
    return (state * LCG_MUL + LCG_INC) & LCG_MASK


def file_sha256(path: Path) -> str:
    """Compute lowercase SHA-256 hex digest of a file."""
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def generate_1brc_stations(seed: int, params: Dict[str, Any], out_path: Path) -> str:
    """Generate deterministic 1BRC-style station temperature readings.

    Format: `<station_id>;<temp_tenths>\n`
    where station_id is in [0, num_stations - 1] and temp_tenths is in [-500, 499].
    """
    num_records = int(params.get("num_records", 200000))
    num_stations = int(params.get("num_stations", 256))
    out_path.parent.mkdir(parents=True, exist_ok=True)

    state = seed & LCG_MASK
    lines = []
    for _ in range(num_records):
        state = lcg_next(state)
        station_id = state % num_stations
        state = lcg_next(state)
        temp_tenths = (state % 1000) - 500
        lines.append(f"S{station_id:03d};{temp_tenths}\n")

    out_path.write_text("".join(lines), encoding="utf-8", newline="\n")
    return file_sha256(out_path)


def generate_cli_logs(seed: int, params: Dict[str, Any], out_path: Path) -> str:
    """Generate deterministic structured CLI/HTTP log lines for zero-copy streaming.

    Format: `<level_code> <status_code> <payload_bytes>\n`
    where level_code is 0 (INFO), 1 (WARN), 2 (ERROR), 3 (DEBUG).
    """
    num_lines = int(params.get("num_lines", 150000))
    out_path.parent.mkdir(parents=True, exist_ok=True)

    levels = ("INFO", "WARN", "ERR ", "DBG ")
    statuses = (200, 201, 204, 301, 400, 404, 500, 503)

    state = seed & LCG_MASK
    lines = []
    for idx in range(num_lines):
        state = lcg_next(state)
        lvl_idx = state & 3
        state = lcg_next(state)
        status = statuses[state & 7]
        state = lcg_next(state)
        nbytes = (state % 4096) + 64
        lines.append(f"{levels[lvl_idx]} id={idx} st={status} sz={nbytes}\n")

    out_path.write_text("".join(lines), encoding="utf-8", newline="\n")
    return file_sha256(out_path)


def generate_task_graph(seed: int, params: Dict[str, Any], out_path: Path) -> str:
    """Generate deterministic task descriptors for concurrency/scheduler benchmarks.

    Format: `<task_id> <work_iters> <task_seed>\n`
    """
    num_tasks = int(params.get("num_tasks", 2048))
    min_work = int(params.get("min_work", 200))
    max_work = int(params.get("max_work", 1200))
    out_path.parent.mkdir(parents=True, exist_ok=True)

    span = max(1, max_work - min_work + 1)
    state = seed & LCG_MASK
    lines = []
    for task_id in range(num_tasks):
        state = lcg_next(state)
        work = min_work + (state % span)
        state = lcg_next(state)
        task_seed = state
        lines.append(f"{task_id} {work} {task_seed}\n")

    out_path.write_text("".join(lines), encoding="utf-8", newline="\n")
    return file_sha256(out_path)


def generate_arena_graph(seed: int, params: Dict[str, Any], out_path: Path) -> str:
    """Generate deterministic arena/tree node specifications.

    Format: `<node_id> <parent_id> <weight>\n`
    """
    num_nodes = int(params.get("num_nodes", 4096))
    rounds = int(params.get("rounds", 60))
    out_path.parent.mkdir(parents=True, exist_ok=True)

    state = seed & LCG_MASK
    lines = [f"# nodes={num_nodes} rounds={rounds} seed={seed}\n"]
    for node_id in range(num_nodes):
        parent = -1 if node_id == 0 else (node_id - 1) // 2
        state = lcg_next(state)
        weight = (state % 1024) + 1
        lines.append(f"{node_id} {parent} {weight}\n")

    out_path.write_text("".join(lines), encoding="utf-8", newline="\n")
    return file_sha256(out_path)


def generate_json_events(seed: int, params: Dict[str, Any], out_path: Path) -> str:
    """Generate deterministic NDJSON structured event records.

    Format: `{"id":<id>,"v":<val>,"ok":<0|1>}\n`
    """
    num_records = int(params.get("num_records", 80000))
    out_path.parent.mkdir(parents=True, exist_ok=True)

    state = seed & LCG_MASK
    lines = []
    for _ in range(num_records):
        state = lcg_next(state)
        rec_id = state % 10000
        state = lcg_next(state)
        val = state % 65536
        state = lcg_next(state)
        ok = state & 1
        lines.append(f'{{"id":{rec_id},"v":{val},"ok":{ok}}}\n')

    out_path.write_text("".join(lines), encoding="utf-8", newline="\n")
    return file_sha256(out_path)


GENERATORS: Dict[str, Callable[[int, Dict[str, Any], Path], str]] = {
    "1brc_stations": generate_1brc_stations,
    "cli_logs": generate_cli_logs,
    "task_graph": generate_task_graph,
    "arena_graph": generate_arena_graph,
    "json_events": generate_json_events,
}


def ensure_dataset(
    dataset_id: str,
    dataset_cfg: Dict[str, Any],
    repo_root: Path,
    force: bool = False,
) -> Tuple[Path, str]:
    """Generate a deterministic dataset if missing or mismatched, and verify SHA-256."""
    gen_name = dataset_cfg["generator"]
    if gen_name not in GENERATORS:
        raise ValueError(f"Unknown dataset generator: {gen_name!r}")

    out_path = repo_root / dataset_cfg["output_path"]
    expected_sha = dataset_cfg.get("expected_sha256")

    if not force and out_path.is_file():
        existing_sha = file_sha256(out_path)
        if expected_sha is None or existing_sha == expected_sha.lower():
            return out_path, existing_sha

    actual_sha = GENERATORS[gen_name](
        int(dataset_cfg["seed"]),
        dict(dataset_cfg.get("params", {})),
        out_path,
    )
    if expected_sha is not None and actual_sha != expected_sha.lower():
        raise RuntimeError(
            f"Dataset '{dataset_id}' SHA-256 mismatch: expected {expected_sha}, got {actual_sha}"
        )
    return out_path, actual_sha


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Generate deterministic offline benchmark datasets from bench/manifest.json"
    )
    parser.add_argument(
        "--manifest",
        type=Path,
        default=Path(__file__).resolve().parent / "manifest.json",
        help="Path to bench/manifest.json",
    )
    parser.add_argument(
        "--dataset",
        action="append",
        help="Specific dataset ID(s) to generate (default: all)",
    )
    parser.add_argument(
        "--all",
        action="store_true",
        help="Generate all datasets defined in the manifest",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="Regenerate datasets even if they already exist",
    )
    args = parser.parse_args()

    manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    repo_root = args.manifest.resolve().parent.parent
    datasets = manifest.get("datasets", {})
    selected = args.dataset if args.dataset else list(datasets.keys())

    for ds_id in selected:
        if ds_id not in datasets:
            raise SystemExit(f"Unknown dataset_id: {ds_id}")
        path, sha = ensure_dataset(ds_id, datasets[ds_id], repo_root, force=args.force)
        print(f"{ds_id}: {path.relative_to(repo_root)} sha256={sha}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
