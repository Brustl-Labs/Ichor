#!/usr/bin/env python3
"""Statistical analysis module: median, p95, 95% bootstrap CI, speedup ratio,
statistical winner decision, and wall-clock regression gate.
"""

from __future__ import annotations

import math
import random
from dataclasses import dataclass, field
from typing import Any, Dict, List, Optional, Sequence, Tuple

HIGH_VARIANCE_IQR_RATIO_PCT = 10.0
HIGH_VARIANCE_CV_PCT = 15.0


def percentile(sorted_vals: Sequence[float], p: float) -> float:
    """Linear-interpolated percentile p in [0.0, 1.0] over a sorted sequence."""
    n = len(sorted_vals)
    if n == 0:
        raise ValueError("Cannot compute percentile of empty samples")
    if n == 1:
        return float(sorted_vals[0])
    pos = p * (n - 1)
    lo = int(pos)
    hi = min(lo + 1, n - 1)
    frac = pos - lo
    return float(sorted_vals[lo] + frac * (sorted_vals[hi] - sorted_vals[lo]))


def _median_sorted(sorted_vals: Sequence[float]) -> float:
    n = len(sorted_vals)
    mid = n // 2
    if n % 2 == 1:
        return float(sorted_vals[mid])
    return 0.5 * (float(sorted_vals[mid - 1]) + float(sorted_vals[mid]))


def bootstrap_median_ci95(
    samples: Sequence[float],
    resamples: int = 2000,
    seed: int = 20260101,
) -> Tuple[float, float]:
    """Compute a deterministic 95% percentile bootstrap confidence interval for the median."""
    if not samples:
        raise ValueError("Cannot compute bootstrap CI of empty samples")
    vals = [float(x) for x in samples]
    n = len(vals)
    if n == 1:
        return vals[0], vals[0]

    rng = random.Random(seed)
    boot_medians = []
    for _ in range(resamples):
        draw = [vals[rng.randrange(n)] for _ in range(n)]
        draw.sort()
        boot_medians.append(_median_sorted(draw))
    boot_medians.sort()
    return percentile(boot_medians, 0.025), percentile(boot_medians, 0.975)


def bootstrap_ratio_ci95(
    ichor_samples: Sequence[float],
    competitor_samples: Sequence[float],
    resamples: int = 2000,
    seed: int = 20260101,
) -> Tuple[float, float]:
    """Compute a deterministic 95% bootstrap CI for competitor_median / ichor_median.

    Values > 1.0 indicate Ichor is faster than the competitor.
    """
    if not ichor_samples or not competitor_samples:
        raise ValueError("Sample sequences must be non-empty")

    a = [float(x) for x in ichor_samples]
    b = [float(x) for x in competitor_samples]
    na, nb = len(a), len(b)
    rng = random.Random(seed)

    ratios = []
    for _ in range(resamples):
        da = [a[rng.randrange(na)] for _ in range(na)]
        db = [b[rng.randrange(nb)] for _ in range(nb)]
        da.sort()
        db.sort()
        med_a = _median_sorted(da)
        med_b = _median_sorted(db)
        if med_a > 0.0:
            ratios.append(med_b / med_a)
    if not ratios:
        return 0.0, 0.0
    ratios.sort()
    return percentile(ratios, 0.025), percentile(ratios, 0.975)


@dataclass
class SampleSummary:
    n: int
    median_ms: float
    p95_ms: float
    mean_ms: float
    min_ms: float
    max_ms: float
    iqr_ms: float
    ci95_low_ms: float
    ci95_high_ms: float
    variance_ms2: float = 0.0
    stddev_ms: float = 0.0
    cv_pct: float = 0.0
    iqr_ratio_pct: float = 0.0
    high_variance: bool = False

    def to_dict(self) -> Dict[str, Any]:
        return {
            "n": self.n,
            "median_ms": round(self.median_ms, 4),
            "p95_ms": round(self.p95_ms, 4),
            "mean_ms": round(self.mean_ms, 4),
            "min_ms": round(self.min_ms, 4),
            "max_ms": round(self.max_ms, 4),
            "iqr_ms": round(self.iqr_ms, 4),
            "iqr_ratio_pct": round(self.iqr_ratio_pct, 4),
            "variance_ms2": round(self.variance_ms2, 6),
            "stddev_ms": round(self.stddev_ms, 4),
            "cv_pct": round(self.cv_pct, 4),
            "ci95_ms": [round(self.ci95_low_ms, 4), round(self.ci95_high_ms, 4)],
            "high_variance": self.high_variance,
        }


def summarize_samples(
    samples: Sequence[float],
    resamples: int = 2000,
    seed: int = 20260101,
) -> SampleSummary:
    """Compute summary statistics including median, mean, p95, IQR, variance, stddev, CV%, 95% CI, and high-variance flag."""
    if not samples:
        raise ValueError("Cannot summarize empty sample list")
    ordered = sorted(float(x) for x in samples)
    n = len(ordered)
    q1 = percentile(ordered, 0.25)
    med = percentile(ordered, 0.50)
    q3 = percentile(ordered, 0.75)
    p95 = percentile(ordered, 0.95)
    mean = sum(ordered) / n
    iqr = q3 - q1
    variance = (
        sum((x - mean) ** 2 for x in ordered) / (n - 1) if n > 1 else 0.0
    )
    stddev = math.sqrt(variance)
    cv_pct = (stddev / mean) * 100.0 if mean > 0.0 else 0.0
    iqr_ratio_pct = (iqr / med) * 100.0 if med > 0.0 else 0.0
    high_variance = (
        iqr_ratio_pct > HIGH_VARIANCE_IQR_RATIO_PCT or cv_pct > HIGH_VARIANCE_CV_PCT
    )
    ci_lo, ci_hi = bootstrap_median_ci95(ordered, resamples=resamples, seed=seed)
    return SampleSummary(
        n=n,
        median_ms=med,
        p95_ms=p95,
        mean_ms=mean,
        min_ms=ordered[0],
        max_ms=ordered[-1],
        iqr_ms=iqr,
        ci95_low_ms=ci_lo,
        ci95_high_ms=ci_hi,
        variance_ms2=variance,
        stddev_ms=stddev,
        cv_pct=cv_pct,
        iqr_ratio_pct=iqr_ratio_pct,
        high_variance=high_variance,
    )


@dataclass
class ComparisonResult:
    competitor: str
    ichor_median_ms: float
    competitor_median_ms: float
    speedup_ratio: float
    speedup_ci95_low: float
    speedup_ci95_high: float
    winner: str
    inconclusive: bool = False
    high_variance_warning: bool = False
    flags: List[str] = field(default_factory=list)

    def to_dict(self) -> Dict[str, Any]:
        return {
            "competitor": self.competitor,
            "ichor_median_ms": round(self.ichor_median_ms, 4),
            "competitor_median_ms": round(self.competitor_median_ms, 4),
            "speedup_ratio": round(self.speedup_ratio, 4),
            "speedup_ci95": [
                round(self.speedup_ci95_low, 4),
                round(self.speedup_ci95_high, 4),
            ],
            "winner": self.winner,
            "inconclusive": self.inconclusive,
            "high_variance_warning": self.high_variance_warning,
            "flags": list(self.flags),
        }


def compare_against_competitor(
    ichor_samples: Sequence[float],
    competitor_samples: Sequence[float],
    competitor_name: str,
    resamples: int = 2000,
    seed: int = 20260101,
) -> ComparisonResult:
    """Compute speedup ratio (competitor / ichor), 95% bootstrap CI, winner, and variance/inconclusive flags."""
    ichor_summary = summarize_samples(ichor_samples, resamples=resamples, seed=seed)
    comp_summary = summarize_samples(competitor_samples, resamples=resamples, seed=seed)
    ichor_ordered = sorted(float(x) for x in ichor_samples)
    comp_ordered = sorted(float(x) for x in competitor_samples)
    ichor_med = _median_sorted(ichor_ordered)
    comp_med = _median_sorted(comp_ordered)
    ratio = (comp_med / ichor_med) if ichor_med > 0.0 else 0.0
    ci_lo, ci_hi = bootstrap_ratio_ci95(
        ichor_ordered, comp_ordered, resamples=resamples, seed=seed
    )

    if ci_lo > 1.0:
        winner = "ichor"
    elif ci_hi < 1.0:
        winner = competitor_name
    else:
        winner = "tie"

    inconclusive = winner == "tie"
    high_variance_warning = ichor_summary.high_variance or comp_summary.high_variance
    flags: List[str] = []
    if inconclusive:
        flags.append("inconclusive")
    if high_variance_warning:
        flags.append("high_variance")

    return ComparisonResult(
        competitor=competitor_name,
        ichor_median_ms=ichor_med,
        competitor_median_ms=comp_med,
        speedup_ratio=ratio,
        speedup_ci95_low=ci_lo,
        speedup_ci95_high=ci_hi,
        winner=winner,
        inconclusive=inconclusive,
        high_variance_warning=high_variance_warning,
        flags=flags,
    )


def evaluate_regression_gate(
    ichor_median_ms: float,
    max_regression_pct: float,
    baseline_median_ms: Optional[float] = None,
    *,
    noise_margin_pct: float = 0.0,
    ichor_vs_rust_ratio: Optional[float] = None,
    baseline_ichor_vs_rust_ratio: Optional[float] = None,
    hardware_mismatch: bool = False,
) -> Dict[str, Any]:
    """Evaluate regression gate against an optional historical baseline.

    When both current and baseline `Ichor/Rust` ratios are available, gates on the
    hardware-normalized `Ichor/Rust` ratio so shared CI runners with different clock
    speeds or I/O latency do not trigger false regressions. Falls back to raw
    `ichor_median_ms` comparison when no Rust baseline ratio is available.

    When `hardware_mismatch` is True (baseline recorded on a different CPU model,
    e.g. Intel Xeon AVX2 vs AMD EPYC AVX-512), cross-architecture codegen differences
    can shift the `Ichor/Rust` ratio even when Ichor itself is faster; in that case
    the gate passes if either `ichor_vs_rust_ratio` or `ichor_median_ms` is within
    the effective limit.
    """
    effective_limit = float(max_regression_pct) + float(noise_margin_pct)

    has_ratio = (
        ichor_vs_rust_ratio is not None
        and ichor_vs_rust_ratio > 0.0
        and baseline_ichor_vs_rust_ratio is not None
        and baseline_ichor_vs_rust_ratio > 0.0
    )
    has_median = baseline_median_ms is not None and baseline_median_ms > 0.0

    if has_ratio:
        assert ichor_vs_rust_ratio is not None
        assert baseline_ichor_vs_rust_ratio is not None
        ratio_regression_pct = (
            (ichor_vs_rust_ratio - baseline_ichor_vs_rust_ratio)
            / baseline_ichor_vs_rust_ratio
        ) * 100.0
        ratio_passed = ratio_regression_pct <= effective_limit

        if hardware_mismatch and has_median and not ratio_passed:
            assert baseline_median_ms is not None
            median_regression_pct = (
                (ichor_median_ms - baseline_median_ms) / baseline_median_ms
            ) * 100.0
            median_passed = median_regression_pct <= effective_limit
            if median_passed:
                return {
                    "metric": "ichor_median_ms",
                    "max_regression_pct": float(max_regression_pct),
                    "noise_margin_pct": float(noise_margin_pct),
                    "effective_max_regression_pct": round(effective_limit, 4),
                    "baseline_ratio": round(baseline_ichor_vs_rust_ratio, 6),
                    "current_ratio": round(ichor_vs_rust_ratio, 6),
                    "ratio_regression_pct": round(ratio_regression_pct, 4),
                    "baseline_median_ms": round(baseline_median_ms, 4),
                    "observed_regression_pct": round(median_regression_pct, 4),
                    "hardware_mismatch": True,
                    "passed": True,
                    "status": "pass",
                }

        res: Dict[str, Any] = {
            "metric": "ichor_vs_rust_ratio",
            "max_regression_pct": float(max_regression_pct),
            "noise_margin_pct": float(noise_margin_pct),
            "effective_max_regression_pct": round(effective_limit, 4),
            "baseline_ratio": round(baseline_ichor_vs_rust_ratio, 6),
            "current_ratio": round(ichor_vs_rust_ratio, 6),
            "baseline_median_ms": (
                round(baseline_median_ms, 4) if baseline_median_ms is not None else None
            ),
            "observed_regression_pct": round(ratio_regression_pct, 4),
            "passed": ratio_passed,
            "status": "pass" if ratio_passed else "fail",
        }
        if hardware_mismatch:
            res["hardware_mismatch"] = True
        return res

    if not has_median:
        return {
            "metric": "ichor_median_ms",
            "max_regression_pct": float(max_regression_pct),
            "noise_margin_pct": float(noise_margin_pct),
            "effective_max_regression_pct": round(effective_limit, 4),
            "baseline_median_ms": None,
            "observed_regression_pct": None,
            "passed": True,
            "status": "no_baseline",
        }

    assert baseline_median_ms is not None
    regression_pct = ((ichor_median_ms - baseline_median_ms) / baseline_median_ms) * 100.0
    passed = regression_pct <= effective_limit
    return {
        "metric": "ichor_median_ms",
        "max_regression_pct": float(max_regression_pct),
        "noise_margin_pct": float(noise_margin_pct),
        "effective_max_regression_pct": round(effective_limit, 4),
        "baseline_median_ms": round(baseline_median_ms, 4),
        "observed_regression_pct": round(regression_pct, 4),
        "passed": passed,
        "status": "pass" if passed else "fail",
    }
