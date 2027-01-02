//! Character-level edit distance, latency percentiles, and summary metrics for Stage 0 evaluation.

use serde::Serialize;

/// Character-level Levenshtein distance between two UTF-8 strings.
pub fn levenshtein_chars(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let m = a_chars.len();
    let n = b_chars.len();

    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }

    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];

    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[n]
}

/// Nearest-rank percentile (`pct` in `0.0..=100.0`) over a slice of millisecond timings.
pub fn percentile_nearest_rank(values: &[u64], pct: f64) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let clamped = pct.clamp(0.0, 100.0);
    let rank = ((clamped / 100.0) * sorted.len() as f64).ceil() as usize;
    let idx = rank.clamp(1, sorted.len()) - 1;
    Some(sorted[idx])
}

/// Non-sensitive per-case evaluation result (contains no transcript text).
#[derive(Debug, Clone, Serialize)]
pub struct CaseOutcome {
    pub id: String,
    pub category: String,
    pub baseline_edit_distance: usize,
    pub output_edit_distance: usize,
    pub exact_match: bool,
    pub risk_flagged: bool,
    pub expect_risk_flagged: Option<bool>,
    pub risk_findings_count: usize,
    pub degraded: bool,
    #[serde(default)]
    pub expected_term_hits: usize,
    #[serde(default)]
    pub expected_term_total: usize,
    #[serde(default)]
    pub forbidden_term_hits: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_stage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asr_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub polish_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<u64>,
}

/// Aggregate Stage 0 summary across all evaluated cases.
#[derive(Debug, Clone, Serialize)]
pub struct EvalSummary {
    pub mode: String,
    pub total_cases: usize,
    pub exact_matches: usize,
    pub no_edit_rate: f64,
    pub avg_baseline_edit_distance: f64,
    pub avg_output_edit_distance: f64,
    pub risk_flagged_count: usize,
    pub flag_rate: f64,
    pub labeled_risk_cases: usize,
    pub risk_tp: usize,
    pub risk_tn: usize,
    pub risk_fp: usize,
    pub risk_fn: usize,
    pub degraded_count: usize,
    pub expected_term_hits: usize,
    pub expected_term_total: usize,
    /// `None` when denominator is zero ("无样本").
    pub term_accuracy: Option<f64>,
    pub forbidden_term_hits: usize,
    pub layer1_error_count: usize,
    pub layer2_error_count: usize,
    pub avg_asr_ms: Option<f64>,
    pub avg_polish_ms: Option<f64>,
    pub p50_total_ms: Option<u64>,
    pub p95_total_ms: Option<u64>,
    pub cases: Vec<CaseOutcome>,
}

impl EvalSummary {
    pub fn from_outcomes(mode: String, cases: Vec<CaseOutcome>) -> Self {
        let total = cases.len();
        let exact_matches = cases.iter().filter(|c| c.exact_match).count();
        let baseline_sum: usize = cases.iter().map(|c| c.baseline_edit_distance).sum();
        let output_sum: usize = cases.iter().map(|c| c.output_edit_distance).sum();
        let risk_flagged_count = cases.iter().filter(|c| c.risk_flagged).count();
        let degraded_count = cases.iter().filter(|c| c.degraded).count();
        let expected_term_hits: usize = cases.iter().map(|c| c.expected_term_hits).sum();
        let expected_term_total: usize = cases.iter().map(|c| c.expected_term_total).sum();
        let term_accuracy = if expected_term_total == 0 {
            None
        } else {
            Some(expected_term_hits as f64 / expected_term_total as f64)
        };
        let forbidden_term_hits: usize = cases.iter().map(|c| c.forbidden_term_hits).sum();
        let layer1_error_count = cases
            .iter()
            .filter(|c| c.error_stage.as_deref() == Some("layer1"))
            .count();
        let layer2_error_count = cases
            .iter()
            .filter(|c| c.error_stage.as_deref() == Some("layer2"))
            .count();

        let (mut labeled, mut tp, mut tn, mut fp, mut fn_cnt) = (0usize, 0, 0, 0, 0);
        for c in &cases {
            if let Some(expected) = c.expect_risk_flagged {
                labeled += 1;
                match (expected, c.risk_flagged) {
                    (true, true) => tp += 1,
                    (false, false) => tn += 1,
                    (false, true) => fp += 1,
                    (true, false) => fn_cnt += 1,
                }
            }
        }

        let asr_vals: Vec<u64> = cases.iter().filter_map(|c| c.asr_ms).collect();
        let polish_vals: Vec<u64> = cases.iter().filter_map(|c| c.polish_ms).collect();
        let total_vals: Vec<u64> = cases.iter().filter_map(|c| c.total_ms).collect();

        let avg_asr_ms = if asr_vals.is_empty() {
            None
        } else {
            Some(asr_vals.iter().sum::<u64>() as f64 / asr_vals.len() as f64)
        };
        let avg_polish_ms = if polish_vals.is_empty() {
            None
        } else {
            Some(polish_vals.iter().sum::<u64>() as f64 / polish_vals.len() as f64)
        };
        let p50_total_ms = percentile_nearest_rank(&total_vals, 50.0);
        let p95_total_ms = percentile_nearest_rank(&total_vals, 95.0);

        let denom = if total == 0 { 1.0 } else { total as f64 };
        Self {
            mode,
            total_cases: total,
            exact_matches,
            no_edit_rate: exact_matches as f64 / denom,
            avg_baseline_edit_distance: baseline_sum as f64 / denom,
            avg_output_edit_distance: output_sum as f64 / denom,
            risk_flagged_count,
            flag_rate: risk_flagged_count as f64 / denom,
            labeled_risk_cases: labeled,
            risk_tp: tp,
            risk_tn: tn,
            risk_fp: fp,
            risk_fn: fn_cnt,
            degraded_count,
            expected_term_hits,
            expected_term_total,
            term_accuracy,
            forbidden_term_hits,
            layer1_error_count,
            layer2_error_count,
            avg_asr_ms,
            avg_polish_ms,
            p50_total_ms,
            p95_total_ms,
            cases,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levenshtein_counts_unicode_chars_correctly() {
        assert_eq!(levenshtein_chars("", ""), 0);
        assert_eq!(levenshtein_chars("十五秒", "15 秒"), 3);
        assert_eq!(levenshtein_chars("staging", "staging"), 0);
        assert_eq!(levenshtein_chars("abc", "axc"), 1);
    }

    #[test]
    fn percentile_nearest_rank_computes_p50_and_p95() {
        assert_eq!(percentile_nearest_rank(&[], 50.0), None);
        assert_eq!(percentile_nearest_rank(&[42], 50.0), Some(42));
        assert_eq!(percentile_nearest_rank(&[42], 95.0), Some(42));

        let unsorted = vec![500, 100, 900, 300, 700, 200, 800, 400, 1000, 600];
        assert_eq!(percentile_nearest_rank(&unsorted, 50.0), Some(500));
        assert_eq!(percentile_nearest_rank(&unsorted, 95.0), Some(1000));

        let twenty: Vec<u64> = (1..=20).map(|v| v * 10).collect();
        assert_eq!(percentile_nearest_rank(&twenty, 50.0), Some(100));
        assert_eq!(percentile_nearest_rank(&twenty, 95.0), Some(190));
    }

    #[test]
    fn summary_computes_confusion_matrix_rates_and_latencies() {
        let cases = vec![
            CaseOutcome {
                id: "1".to_owned(),
                category: "a".to_owned(),
                baseline_edit_distance: 4,
                output_edit_distance: 0,
                exact_match: true,
                risk_flagged: false,
                expect_risk_flagged: Some(false),
                risk_findings_count: 0,
                degraded: false,
                expected_term_hits: 2,
                expected_term_total: 2,
                forbidden_term_hits: 0,
                error_stage: None,
                asr_ms: Some(400),
                polish_ms: Some(100),
                total_ms: Some(500),
            },
            CaseOutcome {
                id: "2".to_owned(),
                category: "b".to_owned(),
                baseline_edit_distance: 2,
                output_edit_distance: 2,
                exact_match: false,
                risk_flagged: true,
                expect_risk_flagged: Some(true),
                risk_findings_count: 1,
                degraded: false,
                expected_term_hits: 0,
                expected_term_total: 1,
                forbidden_term_hits: 0,
                error_stage: Some("layer2".to_owned()),
                asr_ms: Some(600),
                polish_ms: Some(200),
                total_ms: Some(800),
            },
        ];
        let s = EvalSummary::from_outcomes("wav-pipeline".to_owned(), cases);
        assert_eq!(s.exact_matches, 1);
        assert!((s.no_edit_rate - 0.5).abs() < 1e-9);
        assert!((s.avg_baseline_edit_distance - 3.0).abs() < 1e-9);
        assert!((s.avg_output_edit_distance - 1.0).abs() < 1e-9);
        assert_eq!(s.risk_tp, 1);
        assert_eq!(s.risk_tn, 1);
        assert_eq!(s.risk_fp, 0);
        assert_eq!(s.risk_fn, 0);
        assert!((s.avg_asr_ms.unwrap() - 500.0).abs() < 1e-9);
        assert!((s.avg_polish_ms.unwrap() - 150.0).abs() < 1e-9);
        assert_eq!(s.p50_total_ms, Some(500));
        assert_eq!(s.p95_total_ms, Some(800));
        assert_eq!(s.expected_term_hits, 2);
        assert_eq!(s.expected_term_total, 3);
        assert_eq!(s.layer2_error_count, 1);
        assert_eq!(s.layer1_error_count, 0);
    }
}
