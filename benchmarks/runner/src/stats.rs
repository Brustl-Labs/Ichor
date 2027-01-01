/// Thresholds for flagging high-variance measurements.
pub const HIGH_VARIANCE_IQR_RATIO_PCT: f64 = 10.0;
pub const HIGH_VARIANCE_CV_PCT: f64 = 15.0;
pub const DEFAULT_BOOTSTRAP_RESAMPLES: usize = 2000;
pub const DEFAULT_BOOTSTRAP_SEED: u64 = 20260101;

/// Summary statistics computed over a non-empty set of runtime samples (in milliseconds).
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeStats {
    pub n: usize,
    pub median_ms: f64,
    pub mean_ms: f64,
    pub q1_ms: f64,
    pub q3_ms: f64,
    pub iqr_ms: f64,
    pub iqr_ratio_pct: f64,
    pub p95_ms: f64,
    pub variance_ms2: f64,
    pub stddev_ms: f64,
    pub cv_pct: f64,
    pub ci95_low_ms: f64,
    pub ci95_high_ms: f64,
    pub high_variance: bool,
    pub min_ms: f64,
    pub max_ms: f64,
    pub samples_ms: Vec<f64>,
}

/// Statistical comparison of two sample distributions (ratio = numerator_median / denominator_median).
#[derive(Debug, Clone, PartialEq)]
pub struct RatioStats {
    pub ratio: f64,
    pub ci95_low: f64,
    pub ci95_high: f64,
    pub inconclusive: bool,
    pub high_variance: bool,
    pub verdict: String, // "ichor_faster" | "competitor_faster" | "inconclusive"
}

/// Deterministic xorshift64* PRNG (zero external dependencies) for reproducible bootstrap CIs.
struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9e3779b97f4a7c15
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }

    fn gen_index(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

/// Linear-interpolated percentile `p` in `[0.0, 1.0]` over a sorted slice.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    assert!(!sorted.is_empty(), "cannot compute percentile of empty slice");
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = p.clamp(0.0, 1.0) * ((sorted.len() - 1) as f64);
    let lo = pos.floor() as usize;
    let hi = (lo + 1).min(sorted.len() - 1);
    let frac = pos - (lo as f64);
    sorted[lo] + frac * (sorted[hi] - sorted[lo])
}

fn median_sorted(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    let mid = n / 2;
    if n % 2 == 1 {
        sorted[mid]
    } else {
        0.5 * (sorted[mid - 1] + sorted[mid])
    }
}

/// Compute deterministic 95% percentile bootstrap confidence interval for the median.
pub fn bootstrap_median_ci95(samples: &[f64], resamples: usize, seed: u64) -> (f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    if samples.len() == 1 || resamples == 0 {
        return (samples[0], samples[0]);
    }
    let n = samples.len();
    let mut rng = XorShift64::new(seed);
    let mut draw = vec![0.0_f64; n];
    let mut boot_medians = Vec::with_capacity(resamples);
    for _ in 0..resamples {
        for slot in draw.iter_mut() {
            *slot = samples[rng.gen_index(n)];
        }
        draw.sort_by(|a, b| a.total_cmp(b));
        boot_medians.push(median_sorted(&draw));
    }
    boot_medians.sort_by(|a, b| a.total_cmp(b));
    (
        percentile(&boot_medians, 0.025),
        percentile(&boot_medians, 0.975),
    )
}

/// Compute deterministic 95% percentile bootstrap CI for `ichor_median / competitor_median`.
/// Values `< 1.0` indicate Ichor is faster than the competitor.
pub fn bootstrap_ratio_ci95(
    ichor_samples: &[f64],
    competitor_samples: &[f64],
    resamples: usize,
    seed: u64,
) -> Option<(f64, f64)> {
    if ichor_samples.is_empty() || competitor_samples.is_empty() || resamples == 0 {
        return None;
    }
    let na = ichor_samples.len();
    let nb = competitor_samples.len();
    let mut rng = XorShift64::new(seed);
    let mut da = vec![0.0_f64; na];
    let mut db = vec![0.0_f64; nb];
    let mut ratios = Vec::with_capacity(resamples);
    for _ in 0..resamples {
        for slot in da.iter_mut() {
            *slot = ichor_samples[rng.gen_index(na)];
        }
        for slot in db.iter_mut() {
            *slot = competitor_samples[rng.gen_index(nb)];
        }
        da.sort_by(|a, b| a.total_cmp(b));
        db.sort_by(|a, b| a.total_cmp(b));
        let med_a = median_sorted(&da);
        let med_b = median_sorted(&db);
        if med_b > 0.0 && med_a.is_finite() && med_b.is_finite() {
            ratios.push(med_a / med_b);
        }
    }
    if ratios.is_empty() {
        return None;
    }
    ratios.sort_by(|a, b| a.total_cmp(b));
    Some((percentile(&ratios, 0.025), percentile(&ratios, 0.975)))
}

/// Compare Ichor vs competitor sample distributions (`ichor / competitor` ratio + 95% CI + verdict).
pub fn compare_ratio_stats(ichor: &RuntimeStats, competitor: &RuntimeStats) -> Option<RatioStats> {
    let ratio = safe_ratio(ichor.median_ms, competitor.median_ms)?;
    let (ci95_low, ci95_high) = bootstrap_ratio_ci95(
        &ichor.samples_ms,
        &competitor.samples_ms,
        DEFAULT_BOOTSTRAP_RESAMPLES,
        DEFAULT_BOOTSTRAP_SEED,
    )?;
    let high_variance = ichor.high_variance || competitor.high_variance;
    let inconclusive = ci95_low <= 1.0 && ci95_high >= 1.0;
    let verdict = if inconclusive {
        "inconclusive".to_string()
    } else if ci95_high < 1.0 {
        "ichor_faster".to_string()
    } else {
        "competitor_faster".to_string()
    };
    Some(RatioStats {
        ratio,
        ci95_low,
        ci95_high,
        inconclusive,
        high_variance,
        verdict,
    })
}

/// Compute median, mean, Q1, Q3, IQR, p95, sample variance, stddev, CV%, 95% bootstrap CI,
/// high-variance flag, min, and max from raw sample durations (ms).
pub fn compute_runtime_stats(samples_ms: &[f64]) -> Option<RuntimeStats> {
    if samples_ms.is_empty() {
        return None;
    }
    let mut ordered: Vec<f64> = samples_ms.to_vec();
    ordered.sort_by(|a, b| a.total_cmp(b));
    let n = ordered.len();
    let q1_ms = percentile(&ordered, 0.25);
    let median_ms = percentile(&ordered, 0.50);
    let q3_ms = percentile(&ordered, 0.75);
    let p95_ms = percentile(&ordered, 0.95);
    let iqr_ms = q3_ms - q1_ms;
    let min_ms = ordered[0];
    let max_ms = ordered[n - 1];
    let mean_ms = ordered.iter().sum::<f64>() / (n as f64);
    let variance_ms2 = if n > 1 {
        ordered
            .iter()
            .map(|&x| {
                let d = x - mean_ms;
                d * d
            })
            .sum::<f64>()
            / ((n - 1) as f64)
    } else {
        0.0
    };
    let stddev_ms = variance_ms2.sqrt();
    let cv_pct = if mean_ms > 0.0 {
        (stddev_ms / mean_ms) * 100.0
    } else {
        0.0
    };
    let iqr_ratio_pct = if median_ms > 0.0 {
        (iqr_ms / median_ms) * 100.0
    } else {
        0.0
    };
    let (ci95_low_ms, ci95_high_ms) = bootstrap_median_ci95(
        &ordered,
        DEFAULT_BOOTSTRAP_RESAMPLES,
        DEFAULT_BOOTSTRAP_SEED,
    );
    let high_variance =
        iqr_ratio_pct > HIGH_VARIANCE_IQR_RATIO_PCT || cv_pct > HIGH_VARIANCE_CV_PCT;

    Some(RuntimeStats {
        n,
        median_ms,
        mean_ms,
        q1_ms,
        q3_ms,
        iqr_ms,
        iqr_ratio_pct,
        p95_ms,
        variance_ms2,
        stddev_ms,
        cv_pct,
        ci95_low_ms,
        ci95_high_ms,
        high_variance,
        min_ms,
        max_ms,
        samples_ms: samples_ms.to_vec(),
    })
}

/// Compute the geometric mean of strictly positive finite ratios.
/// Returns `None` if `values` is empty or contains any non-positive/non-finite value.
pub fn geometric_mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut log_sum = 0.0_f64;
    for &v in values {
        if !v.is_finite() || v <= 0.0 {
            return None;
        }
        log_sum += v.ln();
    }
    Some((log_sum / (values.len() as f64)).exp())
}

/// Safe division `numerator / denominator`, returning `None` if denominator <= 0 or non-finite.
pub fn safe_ratio(numerator: f64, denominator: f64) -> Option<f64> {
    if !numerator.is_finite() || !denominator.is_finite() || denominator <= 0.0 || numerator <= 0.0 {
        return None;
    }
    Some(numerator / denominator)
}

/// Deterministic FNV-1a 64-bit checksum formatted as 16-character lowercase hex.
pub fn fnv1a_64_hex(bytes: &[u8]) -> String {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x00000100000001B3;
    let mut hash = FNV_OFFSET_BASIS;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    format!("{:016x}", hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_runtime_stats_odd_and_even() {
        let stats = compute_runtime_stats(&[50.0, 10.0, 30.0, 20.0, 40.0]).unwrap();
        assert_eq!(stats.n, 5);
        assert!((stats.median_ms - 30.0).abs() < 1e-9);
        assert!((stats.q1_ms - 20.0).abs() < 1e-9);
        assert!((stats.q3_ms - 40.0).abs() < 1e-9);
        assert!((stats.iqr_ms - 20.0).abs() < 1e-9);
        assert!((stats.min_ms - 10.0).abs() < 1e-9);
        assert!((stats.max_ms - 50.0).abs() < 1e-9);

        let even = compute_runtime_stats(&[10.0, 20.0, 30.0, 40.0]).unwrap();
        assert!((even.median_ms - 25.0).abs() < 1e-9);
        assert!((even.q1_ms - 17.5).abs() < 1e-9);
        assert!((even.q3_ms - 32.5).abs() < 1e-9);
        assert!((even.iqr_ms - 15.0).abs() < 1e-9);
        assert!((even.mean_ms - 25.0).abs() < 1e-9);
        assert!(even.variance_ms2 > 0.0);
        assert!(even.stddev_ms > 0.0);
        assert!(even.ci95_low_ms <= even.median_ms && even.median_ms <= even.ci95_high_ms);
    }

    #[test]
    fn test_high_variance_and_ratio_inconclusive_flags() {
        let low_var = compute_runtime_stats(&[
            10.0, 10.1, 9.9, 10.0, 10.05, 9.95, 10.0, 10.02, 9.98, 10.01,
        ])
        .unwrap();
        assert!(!low_var.high_variance);
        assert!(low_var.cv_pct < 5.0);

        let high_var = compute_runtime_stats(&[
            5.0, 20.0, 8.0, 25.0, 6.0, 22.0, 7.0, 19.0, 9.0, 24.0,
        ])
        .unwrap();
        assert!(high_var.high_variance);

        let slower = compute_runtime_stats(&[
            20.0, 20.1, 19.9, 20.0, 20.05, 19.95, 20.0, 20.02, 19.98, 20.01,
        ])
        .unwrap();
        let clear = compare_ratio_stats(&low_var, &slower).unwrap();
        assert!(!clear.inconclusive);
        assert_eq!(clear.verdict, "ichor_faster");
        assert!(clear.ci95_high < 1.0);

        let tie = compare_ratio_stats(&low_var, &low_var).unwrap();
        assert!(tie.inconclusive);
        assert_eq!(tie.verdict, "inconclusive");
    }

    #[test]
    fn test_geometric_mean() {
        assert_eq!(geometric_mean(&[]), None);
        assert_eq!(geometric_mean(&[1.0, 0.0]), None);
        assert_eq!(geometric_mean(&[1.0, -2.0]), None);
        let gm = geometric_mean(&[0.5, 2.0]).unwrap();
        assert!((gm - 1.0).abs() < 1e-9);
        let gm2 = geometric_mean(&[1.0, 4.0, 16.0]).unwrap();
        assert!((gm2 - 4.0).abs() < 1e-9);
    }

    #[test]
    fn test_fnv1a_64_hex_deterministic() {
        assert_eq!(fnv1a_64_hex(b""), "cbf29ce484222325");
        assert_eq!(fnv1a_64_hex(b"1952672704"), fnv1a_64_hex(b"1952672704"));
        assert_ne!(fnv1a_64_hex(b"1952672704"), fnv1a_64_hex(b"1952672705"));
    }
}
