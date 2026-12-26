#!/usr/bin/env python3
"""Mandatory SHA-256 / CRC-32 output parity gate for benchmark runs."""

from __future__ import annotations

import hashlib
import zlib
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Dict, Optional


class ParityGateError(RuntimeError):
    """Raised when a target fails mandatory output parity verification."""

    def __init__(
        self,
        suite_id: str,
        target: str,
        method: str,
        expected: str,
        actual: Optional[str],
        reason: str,
    ) -> None:
        self.suite_id = suite_id
        self.target = target
        self.method = method
        self.expected = expected
        self.actual = actual
        self.reason = reason
        super().__init__(
            f"PARITY GATE FAILED [{suite_id}/{target}] ({method}): {reason} "
            f"(expected={expected}, actual={actual})"
        )


@dataclass
class ParityResult:
    suite_id: str
    target: str
    method: str
    source: str
    expected_digest: str
    actual_digest: str
    output_bytes: int
    passed: bool

    def to_dict(self) -> Dict[str, Any]:
        return {
            "suite_id": self.suite_id,
            "target": self.target,
            "method": self.method,
            "source": self.source,
            "expected_digest": self.expected_digest,
            "actual_digest": self.actual_digest,
            "output_bytes": self.output_bytes,
            "passed": self.passed,
        }


def compute_digest(data: bytes, method: str) -> str:
    """Compute lowercase hex digest using sha256 or crc32."""
    m = method.lower()
    if m == "sha256":
        return hashlib.sha256(data).hexdigest()
    if m == "crc32":
        return f"{zlib.crc32(data) & 0xFFFFFFFF:08x}"
    raise ValueError(f"Unsupported parity method: {method!r} (expected 'sha256' or 'crc32')")


def verify_parity(
    suite_id: str,
    target: str,
    method: str,
    source: str,
    expected_digest: str,
    returncode: int,
    stdout_bytes: Optional[bytes] = None,
    output_file: Optional[Path] = None,
) -> ParityResult:
    """Verify target output against expected SHA-256 or CRC-32 digest.

    Raises ParityGateError on non-zero exit code, missing/empty output, or digest mismatch.
    """
    expected_norm = expected_digest.strip().lower()

    if returncode != 0:
        raise ParityGateError(
            suite_id=suite_id,
            target=target,
            method=method,
            expected=expected_norm,
            actual=None,
            reason=f"process exited with non-zero code {returncode}",
        )

    if source == "stdout":
        if stdout_bytes is None or len(stdout_bytes) == 0:
            raise ParityGateError(
                suite_id=suite_id,
                target=target,
                method=method,
                expected=expected_norm,
                actual=None,
                reason="stdout output is missing or empty",
            )
        payload = stdout_bytes
    elif source == "file":
        if output_file is None or not output_file.is_file():
            raise ParityGateError(
                suite_id=suite_id,
                target=target,
                method=method,
                expected=expected_norm,
                actual=None,
                reason=f"expected output file is missing: {output_file}",
            )
        payload = output_file.read_bytes()
        if len(payload) == 0:
            raise ParityGateError(
                suite_id=suite_id,
                target=target,
                method=method,
                expected=expected_norm,
                actual=None,
                reason=f"expected output file is empty: {output_file}",
            )
    else:
        raise ValueError(f"Unsupported parity source: {source!r}")

    actual_digest = compute_digest(payload, method)
    if actual_digest != expected_norm:
        raise ParityGateError(
            suite_id=suite_id,
            target=target,
            method=method,
            expected=expected_norm,
            actual=actual_digest,
            reason="output digest mismatch",
        )

    return ParityResult(
        suite_id=suite_id,
        target=target,
        method=method.lower(),
        source=source,
        expected_digest=expected_norm,
        actual_digest=actual_digest,
        output_bytes=len(payload),
        passed=True,
    )
