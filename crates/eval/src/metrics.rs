//! Character-level edit distance and summary metrics for Stage 0 evaluation.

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
    fn summary_computes_confusion_matrix_and_rates() {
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
            },
        ];
        let s = EvalSummary::from_outcomes("candidate".to_owned(), cases);
        assert_eq!(s.exact_matches, 1);
        assert!((s.no_edit_rate - 0.5).abs() < 1e-9);
        assert!((s.avg_baseline_edit_distance - 3.0).abs() < 1e-9);
        assert!((s.avg_output_edit_distance - 1.0).abs() < 1e-9);
        assert_eq!(s.risk_tp, 1);
        assert_eq!(s.risk_tn, 1);
        assert_eq!(s.risk_fp, 0);
        assert_eq!(s.risk_fn, 0);
    }
}
