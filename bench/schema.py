#!/usr/bin/env python3
"""Schema validator for bench/manifest.json and bench/toolchains.json.

Zero external dependencies (Python standard library only).
"""

from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

ALLOWED_DOMAINS = {
    "data_structures_aggregation",
    "zero_copy_io_streaming",
    "lightweight_concurrency_async",
    "memory_alloc_traversal",
}

ALLOWED_STATUSES = {"ready", "pending", "skipped"}
ALLOWED_PARITY_METHODS = {"sha256", "crc32"}
ALLOWED_PARITY_SOURCES = {"stdout", "file"}
ALLOWED_TARGETS = {"ichor", "rust", "blood"}

_SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
_CRC32_RE = re.compile(r"^[0-9a-f]{8}$")


class SchemaValidationError(ValueError):
    """Raised when a manifest or toolchain lock file fails schema validation."""

    def __init__(self, errors: List[str]) -> None:
        self.errors = errors
        msg = "Manifest schema validation failed:\n" + "\n".join(
            f"  - {e}" for e in errors
        )
        super().__init__(msg)


def _check_non_empty_str(val: Any, path: str, errors: List[str]) -> bool:
    if not isinstance(val, str) or not val.strip():
        errors.append(f"{path} must be a non-empty string")
        return False
    return True


def _check_cmd_list(val: Any, path: str, errors: List[str]) -> None:
    if not isinstance(val, list) or not val:
        errors.append(f"{path} must be a non-empty list of strings")
        return
    for i, item in enumerate(val):
        if not isinstance(item, str) or not item:
            errors.append(f"{path}[{i}] must be a non-empty string")


def validate_toolchain_lock(data: Any) -> List[str]:
    """Validate bench/toolchains.json content and return a list of error strings."""
    errors: List[str] = []
    if not isinstance(data, dict):
        return ["toolchain lock root must be a JSON object"]

    _check_non_empty_str(data.get("schema_version"), "schema_version", errors)

    toolchains = data.get("toolchains")
    if not isinstance(toolchains, dict) or not toolchains:
        errors.append("toolchains must be a non-empty object")
        return errors

    for required_tc in ("ichor", "rust", "blood"):
        if required_tc not in toolchains:
            errors.append(f"toolchains.{required_tc} is required")

    for name, cfg in toolchains.items():
        prefix = f"toolchains.{name}"
        if not isinstance(cfg, dict):
            errors.append(f"{prefix} must be an object")
            continue
        _check_non_empty_str(cfg.get("locked_version"), f"{prefix}.locked_version", errors)
        _check_non_empty_str(cfg.get("version_regex"), f"{prefix}.version_regex", errors)
        _check_cmd_list(cfg.get("version_cmd"), f"{prefix}.version_cmd", errors)
        mode = cfg.get("enforcement", "warn")
        if mode not in ("warn", "strict"):
            errors.append(f"{prefix}.enforcement must be 'warn' or 'strict'")
        policy = cfg.get("release_policy")
        if policy is not None and policy not in ("locked", "latest"):
            errors.append(f"{prefix}.release_policy must be 'locked' or 'latest'")
        releases_url = cfg.get("releases_url")
        if releases_url is not None:
            _check_non_empty_str(releases_url, f"{prefix}.releases_url", errors)

    return errors


def validate_manifest(
    data: Any,
    repo_root: Optional[Path] = None,
    check_files_exist: bool = False,
) -> List[str]:
    """Validate bench/manifest.json content and return a list of error strings."""
    errors: List[str] = []
    if not isinstance(data, dict):
        return ["manifest root must be a JSON object"]

    _check_non_empty_str(data.get("schema_version"), "schema_version", errors)
    _check_non_empty_str(
        data.get("toolchain_lock_file"), "toolchain_lock_file", errors
    )

    # runner_defaults
    defaults = data.get("runner_defaults")
    if not isinstance(defaults, dict):
        errors.append("runner_defaults must be an object")
    else:
        for int_key, min_val in (
            ("warmup_iters", 0),
            ("abba_blocks", 1),
            ("cpu_core", 0),
            ("bootstrap_resamples", 100),
            ("bootstrap_seed", 0),
        ):
            val = defaults.get(int_key)
            if not isinstance(val, int) or isinstance(val, bool) or val < min_val:
                errors.append(
                    f"runner_defaults.{int_key} must be an integer >= {min_val}"
                )
        reg = defaults.get("default_max_regression_pct")
        if not isinstance(reg, (int, float)) or isinstance(reg, bool) or reg <= 0:
            errors.append(
                "runner_defaults.default_max_regression_pct must be a number > 0"
            )
        if "sessions" in defaults:
            sess = defaults["sessions"]
            if not isinstance(sess, int) or isinstance(sess, bool) or sess < 1:
                errors.append("runner_defaults.sessions must be an integer >= 1")

    # domains
    domains = data.get("domains")
    if not isinstance(domains, dict):
        errors.append("domains must be an object")
    else:
        for req_domain in sorted(ALLOWED_DOMAINS):
            if req_domain not in domains:
                errors.append(f"domains.{req_domain} is required")
            elif not isinstance(domains[req_domain], dict):
                errors.append(f"domains.{req_domain} must be an object")
            else:
                _check_non_empty_str(
                    domains[req_domain].get("title"),
                    f"domains.{req_domain}.title",
                    errors,
                )
                _check_non_empty_str(
                    domains[req_domain].get("description"),
                    f"domains.{req_domain}.description",
                    errors,
                )

    # datasets
    datasets = data.get("datasets")
    dataset_ids = set()
    if not isinstance(datasets, dict) or not datasets:
        errors.append("datasets must be a non-empty object")
    else:
        for ds_id, ds in datasets.items():
            prefix = f"datasets.{ds_id}"
            dataset_ids.add(ds_id)
            if not isinstance(ds, dict):
                errors.append(f"{prefix} must be an object")
                continue
            _check_non_empty_str(ds.get("generator"), f"{prefix}.generator", errors)
            seed = ds.get("seed")
            if not isinstance(seed, int) or isinstance(seed, bool) or seed < 0:
                errors.append(f"{prefix}.seed must be a non-negative integer")
            _check_non_empty_str(ds.get("output_path"), f"{prefix}.output_path", errors)
            params = ds.get("params")
            if not isinstance(params, dict):
                errors.append(f"{prefix}.params must be an object")
            ds_sha = ds.get("expected_sha256")
            if ds_sha is not None and (
                not isinstance(ds_sha, str) or not _SHA256_RE.match(ds_sha.lower())
            ):
                errors.append(
                    f"{prefix}.expected_sha256 must be a 64-char hex sha256 digest"
                )

    # suites
    suites = data.get("suites")
    if not isinstance(suites, list) or not suites:
        errors.append("suites must be a non-empty list")
        return errors

    seen_ids = set()
    covered_domains = set()

    for idx, suite in enumerate(suites):
        prefix = f"suites[{idx}]"
        if not isinstance(suite, dict):
            errors.append(f"{prefix} must be an object")
            continue

        suite_id = suite.get("id")
        if _check_non_empty_str(suite_id, f"{prefix}.id", errors):
            if suite_id in seen_ids:
                errors.append(f"{prefix}.id '{suite_id}' is duplicated")
            seen_ids.add(suite_id)

        _check_non_empty_str(suite.get("name"), f"{prefix}.name", errors)

        domain = suite.get("domain")
        if domain not in ALLOWED_DOMAINS:
            errors.append(
                f"{prefix}.domain must be one of {sorted(ALLOWED_DOMAINS)}, got {domain!r}"
            )
        else:
            covered_domains.add(domain)

        status = suite.get("status")
        if status not in ALLOWED_STATUSES:
            errors.append(
                f"{prefix}.status must be one of {sorted(ALLOWED_STATUSES)}, got {status!r}"
            )
        elif status in ("pending", "skipped"):
            _check_non_empty_str(
                suite.get("status_reason"), f"{prefix}.status_reason", errors
            )

        ds_id = suite.get("dataset_id")
        if not isinstance(ds_id, str) or ds_id not in dataset_ids:
            errors.append(
                f"{prefix}.dataset_id {ds_id!r} must reference a defined dataset"
            )

        max_reg = suite.get("max_regression_pct")
        if (
            not isinstance(max_reg, (int, float))
            or isinstance(max_reg, bool)
            or max_reg <= 0
        ):
            errors.append(f"{prefix}.max_regression_pct must be a number > 0")

        # parity
        parity = suite.get("parity")
        if not isinstance(parity, dict):
            errors.append(f"{prefix}.parity must be an object")
        else:
            method = parity.get("method")
            if method not in ALLOWED_PARITY_METHODS:
                errors.append(
                    f"{prefix}.parity.method must be 'sha256' or 'crc32', got {method!r}"
                )
            source = parity.get("source")
            if source not in ALLOWED_PARITY_SOURCES:
                errors.append(
                    f"{prefix}.parity.source must be 'stdout' or 'file', got {source!r}"
                )
            if source == "file":
                _check_non_empty_str(
                    parity.get("output_file"), f"{prefix}.parity.output_file", errors
                )
            expected = parity.get("expected")
            if not isinstance(expected, str):
                errors.append(f"{prefix}.parity.expected must be a hex digest string")
            elif method == "sha256" and not _SHA256_RE.match(expected.lower()):
                errors.append(
                    f"{prefix}.parity.expected must be a 64-char hex sha256 digest"
                )
            elif method == "crc32" and not _CRC32_RE.match(expected.lower()):
                errors.append(
                    f"{prefix}.parity.expected must be an 8-char hex crc32 digest"
                )

        # targets
        targets = suite.get("targets")
        if not isinstance(targets, dict) or not targets:
            errors.append(f"{prefix}.targets must be a non-empty object")
        else:
            if "ichor" not in targets:
                errors.append(f"{prefix}.targets.ichor is required")
            if "rust" not in targets:
                errors.append(f"{prefix}.targets.rust is required")
            ready_with_dataset: List[str] = []
            ready_without_dataset: List[str] = []
            for t_name, t_cfg in targets.items():
                t_prefix = f"{prefix}.targets.{t_name}"
                if t_name not in ALLOWED_TARGETS:
                    errors.append(
                        f"{t_prefix} is not in allowed targets {sorted(ALLOWED_TARGETS)}"
                    )
                    continue
                if not isinstance(t_cfg, dict):
                    errors.append(f"{t_prefix} must be an object")
                    continue
                t_status = t_cfg.get("status")
                if t_status not in ALLOWED_STATUSES:
                    errors.append(
                        f"{t_prefix}.status must be one of {sorted(ALLOWED_STATUSES)}"
                    )
                src = t_cfg.get("source")
                if _check_non_empty_str(src, f"{t_prefix}.source", errors):
                    if t_name == "ichor" and not src.endswith(".ichor"):
                        errors.append(
                            f"{t_prefix}.source must use the .ichor extension, got {src!r}"
                        )
                    if check_files_exist and repo_root is not None:
                        if not (repo_root / src).is_file():
                            errors.append(
                                f"{t_prefix}.source file does not exist: {src}"
                            )
                if t_status == "ready":
                    _check_cmd_list(
                        t_cfg.get("build_cmd"), f"{t_prefix}.build_cmd", errors
                    )
                    run_cmd = t_cfg.get("run_cmd")
                    _check_cmd_list(run_cmd, f"{t_prefix}.run_cmd", errors)
                    if isinstance(run_cmd, list) and all(
                        isinstance(arg, str) and arg for arg in run_cmd
                    ):
                        if any("{dataset}" in arg for arg in run_cmd):
                            ready_with_dataset.append(t_name)
                        else:
                            ready_without_dataset.append(t_name)

            if ready_with_dataset and ready_without_dataset:
                errors.append(
                    f"{prefix}.targets: asymmetric {{dataset}} usage in run_cmd across ready targets "
                    f"(with {{dataset}}: {sorted(ready_with_dataset)}, "
                    f"without {{dataset}}: {sorted(ready_without_dataset)})"
                )
            elif (
                status == "ready"
                and isinstance(ds_id, str)
                and ds_id in dataset_ids
                and ready_without_dataset
            ):
                errors.append(
                    f"{prefix}.targets: ready suite with dataset_id {ds_id!r} requires {{dataset}} "
                    f"in run_cmd for all ready targets (missing on: {sorted(ready_without_dataset)})"
                )

    missing_domains = sorted(ALLOWED_DOMAINS - covered_domains)
    if missing_domains:
        errors.append(
            f"manifest must cover all 4 core domains; missing: {missing_domains}"
        )

    return errors


def load_and_validate_manifest(
    manifest_path: Path,
    repo_root: Optional[Path] = None,
    check_files_exist: bool = True,
) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    """Load and validate both manifest.json and its referenced toolchains.json."""
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    errors = validate_manifest(
        manifest, repo_root=repo_root, check_files_exist=check_files_exist
    )
    if errors:
        raise SchemaValidationError(errors)

    root = repo_root if repo_root is not None else manifest_path.parent.parent
    tc_path = root / manifest["toolchain_lock_file"]
    if not tc_path.is_file():
        raise SchemaValidationError(
            [f"toolchain_lock_file does not exist: {manifest['toolchain_lock_file']}"]
        )
    tc_data = json.loads(tc_path.read_text(encoding="utf-8"))
    tc_errors = validate_toolchain_lock(tc_data)
    if tc_errors:
        raise SchemaValidationError(tc_errors)

    return manifest, tc_data
