use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::json::{parse_json, JsonValue};

#[derive(Debug, Clone)]
pub struct RatioComparison {
    pub metric: String,
    pub baseline: f64,
    pub current: f64,
    pub change_pct: f64,
    pub effective_threshold_pct: f64,
    pub regressed: bool,
}

#[derive(Debug, Clone)]
pub struct WorkloadDelta {
    pub name: String,
    pub baseline_ratio: f64,
    pub current_ratio: f64,
    pub change_pct: f64,
    pub effective_threshold_pct: f64,
    pub regressed: bool,
}

#[derive(Debug, Clone)]
pub struct ComparisonResult {
    pub passed: bool,
    pub threshold_pct: f64,
    pub workload_threshold_pct: f64,
    pub noise_margin_pct: f64,
    pub effective_threshold_pct: f64,
    pub effective_workload_threshold_pct: f64,
    pub geomean_checks: Vec<RatioComparison>,
    pub workload_deltas: Vec<WorkloadDelta>,
}

impl ComparisonResult {
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Baseline Comparison (geomean_threshold={:.2}%, workload_threshold={:.2}%, noise_margin={:.2}% => geomean_limit=+{:.2}%, workload_limit=+{:.2}%)\n",
            self.threshold_pct,
            self.workload_threshold_pct,
            self.noise_margin_pct,
            self.effective_threshold_pct,
            self.effective_workload_threshold_pct
        ));
        if self.geomean_checks.is_empty() {
            out.push_str("  No comparable geometric mean ratios found in both reports.\n");
        } else {
            for chk in &self.geomean_checks {
                let status = if chk.regressed { "REGRESSION" } else { "PASS" };
                out.push_str(&format!(
                    "  [{}] {}: baseline={:.4}x -> current={:.4}x (change={:+.2}%, limit=+{:.2}%)\n",
                    status,
                    chk.metric,
                    chk.baseline,
                    chk.current,
                    chk.change_pct,
                    chk.effective_threshold_pct
                ));
            }
        }

        if !self.workload_deltas.is_empty() {
            out.push_str("\nPer-workload Ichor/Rust ratio deltas:\n");
            for d in &self.workload_deltas {
                let status = if d.regressed { "REGRESSION" } else { "PASS" };
                out.push_str(&format!(
                    "  [{}] {:<14} baseline={:.4}x -> current={:.4}x (change={:+.2}%, limit=+{:.2}%)\n",
                    status,
                    d.name,
                    d.baseline_ratio,
                    d.current_ratio,
                    d.change_pct,
                    d.effective_threshold_pct
                ));
            }
        }
        out.push_str(&format!(
            "Overall gate: {}\n",
            if self.passed { "PASS" } else { "FAIL" }
        ));
        out
    }

    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "\n### Baseline Regression Gate: {}\n\n",
            if self.passed { "PASS" } else { "FAIL" }
        ));
        out.push_str(&format!(
            "- **Geomean threshold**: `{:.2}%` + **Noise margin**: `{:.2}%` = **Effective limit**: `+{:.2}%`\n",
            self.threshold_pct, self.noise_margin_pct, self.effective_threshold_pct
        ));
        out.push_str(&format!(
            "- **Per-workload threshold**: `{:.2}%` + **Noise margin**: `{:.2}%` = **Effective limit**: `+{:.2}%`\n\n",
            self.workload_threshold_pct,
            self.noise_margin_pct,
            self.effective_workload_threshold_pct
        ));
        if !self.geomean_checks.is_empty() {
            out.push_str("| Metric | Baseline | Current | Change | Limit | Status |\n");
            out.push_str("| --- | ---: | ---: | ---: | ---: | :---: |\n");
            for chk in &self.geomean_checks {
                out.push_str(&format!(
                    "| `{}` | {:.4}x | {:.4}x | {:+.2}% | +{:.2}% | {} |\n",
                    chk.metric,
                    chk.baseline,
                    chk.current,
                    chk.change_pct,
                    chk.effective_threshold_pct,
                    if chk.regressed { "FAIL" } else { "PASS" }
                ));
            }
        }
        if !self.workload_deltas.is_empty() {
            out.push_str("\n#### Per-Workload Regression Checks (Ichor/Rust)\n\n");
            out.push_str("| Workload | Baseline | Current | Change | Limit | Status |\n");
            out.push_str("| --- | ---: | ---: | ---: | ---: | :---: |\n");
            for d in &self.workload_deltas {
                out.push_str(&format!(
                    "| `{}` | {:.4}x | {:.4}x | {:+.2}% | +{:.2}% | {} |\n",
                    d.name,
                    d.baseline_ratio,
                    d.current_ratio,
                    d.change_pct,
                    d.effective_threshold_pct,
                    if d.regressed { "FAIL" } else { "PASS" }
                ));
            }
        }
        out
    }
}

pub fn load_report_json(path: &Path) -> Result<JsonValue, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read JSON report {}: {}", path.display(), e))?;
    parse_json(&raw)
        .map_err(|e| format!("failed to parse JSON report {}: {}", path.display(), e))
}

pub fn compare_reports(
    baseline: &JsonValue,
    current: &JsonValue,
    threshold_pct: f64,
    noise_margin_pct: f64,
    workload_threshold_pct: Option<f64>,
) -> Result<ComparisonResult, String> {
    if !threshold_pct.is_finite() || threshold_pct < 0.0 {
        return Err("threshold_pct must be a non-negative finite number".to_string());
    }
    if !noise_margin_pct.is_finite() || noise_margin_pct < 0.0 {
        return Err("noise_margin_pct must be a non-negative finite number".to_string());
    }
    let wl_threshold_pct = workload_threshold_pct.unwrap_or(threshold_pct);
    if !wl_threshold_pct.is_finite() || wl_threshold_pct < 0.0 {
        return Err("workload_threshold_pct must be a non-negative finite number".to_string());
    }
    let effective_threshold_pct = threshold_pct + noise_margin_pct;
    let effective_workload_threshold_pct = wl_threshold_pct + noise_margin_pct;

    let base_summary = baseline
        .get("summary")
        .ok_or_else(|| "baseline JSON missing 'summary' object".to_string())?;
    let cur_summary = current
        .get("summary")
        .ok_or_else(|| "current JSON missing 'summary' object".to_string())?;

    let mut geomean_checks = Vec::new();
    for metric in ["geomean_ichor_vs_rust", "geomean_ichor_vs_blood"] {
        let base_val = base_summary.get(metric).and_then(|v| v.as_f64());
        let cur_val = cur_summary.get(metric).and_then(|v| v.as_f64());
        if let (Some(b), Some(c)) = (base_val, cur_val) {
            if b > 0.0 && c > 0.0 {
                let change_pct = ((c - b) / b) * 100.0;
                let regressed = change_pct > effective_threshold_pct;
                geomean_checks.push(RatioComparison {
                    metric: metric.to_string(),
                    baseline: b,
                    current: c,
                    change_pct,
                    effective_threshold_pct,
                    regressed,
                });
            }
        }
    }

    let base_wl_ratios = extract_workload_rust_ratios(baseline);
    let cur_wl_ratios = extract_workload_rust_ratios(current);
    let mut workload_deltas = Vec::new();
    for (name, b) in &base_wl_ratios {
        if let Some(&c) = cur_wl_ratios.get(name) {
            if *b > 0.0 && c > 0.0 {
                let change_pct = ((c - *b) / *b) * 100.0;
                let regressed = change_pct > effective_workload_threshold_pct;
                workload_deltas.push(WorkloadDelta {
                    name: name.clone(),
                    baseline_ratio: *b,
                    current_ratio: c,
                    change_pct,
                    effective_threshold_pct: effective_workload_threshold_pct,
                    regressed,
                });
            }
        }
    }

    let passed = !geomean_checks.iter().any(|c| c.regressed)
        && !workload_deltas.iter().any(|d| d.regressed);
    Ok(ComparisonResult {
        passed,
        threshold_pct,
        workload_threshold_pct: wl_threshold_pct,
        noise_margin_pct,
        effective_threshold_pct,
        effective_workload_threshold_pct,
        geomean_checks,
        workload_deltas,
    })
}

fn extract_workload_rust_ratios(report: &JsonValue) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    if let Some(workloads) = report.get("workloads").and_then(|v| v.as_array()) {
        for wl in workloads {
            let name = wl.get("name").and_then(|v| v.as_str());
            let ratio = wl
                .get("ratios")
                .and_then(|r| r.get("ichor_vs_rust"))
                .and_then(|v| v.as_f64());
            if let (Some(n), Some(r)) = (name, ratio) {
                out.insert(n.to_string(), r);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_report(rust_gm: f64, blood_gm: Option<f64>) -> JsonValue {
        sample_report_with_workloads(rust_gm, blood_gm, &[])
    }

    fn sample_report_with_workloads(
        rust_gm: f64,
        blood_gm: Option<f64>,
        workloads: &[(&str, f64)],
    ) -> JsonValue {
        let wl_json = workloads
            .iter()
            .map(|(name, ratio)| {
                JsonValue::obj(vec![
                    ("name", JsonValue::str_val(*name)),
                    (
                        "ratios",
                        JsonValue::obj(vec![("ichor_vs_rust", JsonValue::num(*ratio))]),
                    ),
                ])
            })
            .collect();
        JsonValue::obj(vec![
            ("schema_version", JsonValue::str_val("1.0.0")),
            (
                "summary",
                JsonValue::obj(vec![
                    ("geomean_ichor_vs_rust", JsonValue::num(rust_gm)),
                    ("geomean_ichor_vs_blood", JsonValue::opt_num(blood_gm)),
                ]),
            ),
            ("workloads", JsonValue::Array(wl_json)),
        ])
    }

    #[test]
    fn test_compare_passes_within_threshold_and_noise_margin() {
        let base = sample_report(1.00, Some(0.80));
        let cur = sample_report(1.12, Some(0.85)); // +12% <= 10% + 5%
        let res = compare_reports(&base, &cur, 10.0, 5.0, None).unwrap();
        assert!(res.passed);
        assert_eq!(res.geomean_checks.len(), 2);
        assert!(!res.geomean_checks[0].regressed);
    }

    #[test]
    fn test_compare_fails_on_regression_above_effective_threshold() {
        let base = sample_report(1.00, None);
        let cur = sample_report(1.20, None); // +20% > 10% + 5%
        let res = compare_reports(&base, &cur, 10.0, 5.0, None).unwrap();
        assert!(!res.passed);
        assert!(res.geomean_checks[0].regressed);
    }

    #[test]
    fn test_compare_fails_on_single_regressed_workload_even_when_geomean_passes() {
        let base = sample_report_with_workloads(
            1.00,
            Some(0.90),
            &[("sum_loop", 1.00), ("vec_fma", 1.00), ("sieve", 1.00)],
        );
        // sum_loop regresses +18% (> 7% + 3% = 10%), while vec_fma & sieve improve so geomean passes (+1%)
        let cur = sample_report_with_workloads(
            1.01,
            Some(0.90),
            &[("sum_loop", 1.18), ("vec_fma", 0.90), ("sieve", 0.95)],
        );
        let res = compare_reports(&base, &cur, 5.0, 3.0, Some(7.0)).unwrap();
        assert!(!res.geomean_checks.iter().any(|c| c.regressed));
        assert!(
            !res.passed,
            "single regressed workload must fail compare_reports even when geomean passes"
        );
        let sum_delta = res
            .workload_deltas
            .iter()
            .find(|d| d.name == "sum_loop")
            .unwrap();
        assert!(sum_delta.regressed);
        assert!((sum_delta.effective_threshold_pct - 10.0).abs() < 1e-9);

        let text = res.render_text();
        assert!(text.contains("[REGRESSION] sum_loop"));
        assert!(text.contains("[PASS] sieve"));
        assert!(text.contains("Overall gate: FAIL"));

        let md = res.render_markdown();
        assert!(md.contains("Per-Workload Regression Checks"));
        assert!(md.contains("| `sum_loop` |"));
        assert!(md.contains("| FAIL |"));
        assert!(md.contains("| PASS |"));
    }

    #[test]
    fn test_compare_uses_explicit_workload_threshold_pct() {
        let base = sample_report_with_workloads(1.00, None, &[("func_calls", 1.00)]);
        let cur = sample_report_with_workloads(1.00, None, &[("func_calls", 1.09)]); // +9%
        // With workload threshold 7% + noise 3% = 10%, +9% passes
        let pass_res = compare_reports(&base, &cur, 5.0, 3.0, Some(7.0)).unwrap();
        assert!(pass_res.passed);
        // With workload threshold 5% + noise 3% = 8%, +9% fails
        let fail_res = compare_reports(&base, &cur, 5.0, 3.0, Some(5.0)).unwrap();
        assert!(!fail_res.passed);
        assert!(fail_res.workload_deltas[0].regressed);
    }
}
