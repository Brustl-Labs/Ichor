/// Summary statistics computed over a non-empty set of runtime samples (in milliseconds).
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeStats {
    pub n: usize,
    pub median_ms: f64,
    pub q1_ms: f64,
    pub q3_ms: f64,
    pub iqr_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
    pub samples_ms: Vec<f64>,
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

/// Compute median, Q1, Q3, IQR (`Q3 - Q1`), min, and max from raw sample durations (ms).
pub fn compute_runtime_stats(samples_ms: &[f64]) -> Option<RuntimeStats> {
    if samples_ms.is_empty() {
        return None;
    }
    let mut ordered: Vec<f64> = samples_ms.to_vec();
    ordered.sort_by(|a, b| a.total_cmp(b));
    let q1_ms = percentile(&ordered, 0.25);
    let median_ms = percentile(&ordered, 0.50);
    let q3_ms = percentile(&ordered, 0.75);
    let iqr_ms = q3_ms - q1_ms;
    let min_ms = ordered[0];
    let max_ms = ordered[ordered.len() - 1];
    Some(RuntimeStats {
        n: ordered.len(),
        median_ms,
        q1_ms,
        q3_ms,
        iqr_ms,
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
