//! Convenience runner combining Layer 1 (glossary), Layer 2 (polish), and Layer 3 (risk).

use std::fmt;

use crate::config::GlossaryConfig;
use crate::glossary::apply_layer1;
use crate::polish::{PolishDegradeReason, PolishProvider, polish_with_fallback};
use crate::risk::{RiskAssessment, assess_risk};

/// Complete result of running the 3-layer text pipeline on one ASR transcript.
#[derive(Clone, PartialEq, Eq)]
pub struct PipelineResult {
    pub original_text: String,
    pub layer1_text: String,
    pub candidate_text: String,
    pub matched_terms: Vec<String>,
    pub applied_aliases: usize,
    pub degrade_reason: Option<PolishDegradeReason>,
    pub risk: RiskAssessment,
}

impl fmt::Debug for PipelineResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PipelineResult")
            .field("original_chars", &self.original_text.chars().count())
            .field("candidate_chars", &self.candidate_text.chars().count())
            .field("matched_terms_count", &self.matched_terms.len())
            .field("applied_aliases", &self.applied_aliases)
            .field("degrade_reason", &self.degrade_reason)
            .field("risk_flagged", &self.risk.is_flagged())
            .finish()
    }
}

/// Run Layer 1 -> Layer 2 (with fallback) -> Layer 3 (ordered-span risk check).
pub fn run_pipeline(
    raw_asr: &str,
    glossary: &GlossaryConfig,
    provider: Option<&dyn PolishProvider>,
) -> PipelineResult {
    let layer1 = apply_layer1(raw_asr, glossary);
    let polish = polish_with_fallback(&layer1.text, &layer1.matched_terms, provider);
    let degrade_reason = polish.degrade_reason();
    let candidate_text = polish.text().to_owned();
    // Compare Layer 2 output against Layer 1 output so explicit user-configured
    // glossary aliases do not trigger spurious risk warnings.
    let risk = assess_risk(&layer1.text, &candidate_text);

    PipelineResult {
        original_text: raw_asr.to_owned(),
        layer1_text: layer1.text,
        candidate_text,
        matched_terms: layer1.matched_terms,
        applied_aliases: layer1.applied_aliases,
        degrade_reason,
        risk,
    }
}
