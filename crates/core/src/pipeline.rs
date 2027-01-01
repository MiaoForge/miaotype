//! Convenience runner combining Layer 1 (glossary), Layer 2 (polish), and Layer 3 (risk).

use std::fmt;

use crate::config::{GlossaryConfig, StyleConfig};
use crate::glossary::apply_layer1;
use crate::polish::{
    PolishDegradeReason, PolishProvider, polish_with_fallback_styled_with_aliases,
};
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

const MAX_POLISH_TERMS: usize = 32;
const MAX_POLISH_ALIAS_HINTS: usize = 24;

/// Run Layer 1 -> Layer 2 (default style, with fallback) -> Layer 3 (ordered-span risk check).
pub fn run_pipeline(
    raw_asr: &str,
    glossary: &GlossaryConfig,
    provider: Option<&dyn PolishProvider>,
) -> PipelineResult {
    run_pipeline_with_style(raw_asr, glossary, provider, &StyleConfig::default())
}

/// Run Layer 1 -> Layer 2 (with explicit [`StyleConfig`] and fallback) -> Layer 3.
pub fn run_pipeline_with_style(
    raw_asr: &str,
    glossary: &GlossaryConfig,
    provider: Option<&dyn PolishProvider>,
    style: &StyleConfig,
) -> PipelineResult {
    run_pipeline_with_options(raw_asr, glossary, provider, style, true)
}

/// Run Layer 1 -> Layer 2 -> Layer 3 with explicit control over whether unmatched
/// glossary terms may be forwarded to the polish provider.
///
/// Only loopback endpoints should set `allow_full_glossary_hints = true`; remote
/// endpoints must pass `false` so only `layer1.matched_terms` leave the device.
pub fn run_pipeline_with_options(
    raw_asr: &str,
    glossary: &GlossaryConfig,
    provider: Option<&dyn PolishProvider>,
    style: &StyleConfig,
    allow_full_glossary_hints: bool,
) -> PipelineResult {
    let layer1 = apply_layer1(raw_asr, glossary);
    let polish_terms = if allow_full_glossary_hints {
        build_polish_terms(&layer1.matched_terms, &glossary.terms)
    } else {
        layer1.matched_terms.clone()
    };
    let polish_aliases = if allow_full_glossary_hints {
        build_polish_alias_hints(glossary)
    } else {
        Vec::new()
    };
    let polish = polish_with_fallback_styled_with_aliases(
        &layer1.text,
        &polish_terms,
        &polish_aliases,
        provider,
        style,
    );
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

fn build_polish_terms(matched_terms: &[String], all_terms: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(MAX_POLISH_TERMS.min(matched_terms.len() + all_terms.len()));
    for term in matched_terms.iter().chain(all_terms.iter()) {
        if out.len() >= MAX_POLISH_TERMS {
            break;
        }
        let trimmed = term.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn build_polish_alias_hints(glossary: &GlossaryConfig) -> Vec<(String, String)> {
    glossary
        .aliases
        .iter()
        .filter(|(from, to)| !from.trim().is_empty() && !to.trim().is_empty())
        .take(MAX_POLISH_ALIAS_HINTS)
        .map(|(from, to)| (from.trim().to_owned(), to.trim().to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::polish::{FakePolishProvider, PolishResponse};
    use std::sync::{Arc, Mutex};

    #[test]
    fn polish_terms_includes_unmatched_glossary_entries_and_caps_at_32() {
        let mut terms: Vec<String> = (0..40).map(|i| format!("Term{i}")).collect();
        terms.push("Typeless".to_owned());
        let glossary = GlossaryConfig {
            terms,
            aliases: Default::default(),
        };

        let captured = Arc::new(Mutex::new(Vec::<String>::new()));
        let cap_clone = Arc::clone(&captured);
        let provider = FakePolishProvider::from_fn(move |req| {
            *cap_clone.lock().unwrap() = req.terms.clone();
            Ok(PolishResponse {
                text: req.text.clone(),
            })
        });

        let _ = run_pipeline("试一下 Typelise 和 Term39", &glossary, Some(&provider));
        let sent = captured.lock().unwrap().clone();
        assert_eq!(sent.len(), MAX_POLISH_TERMS);
        // Matched term must appear first so high-relevance hints are never evicted by the cap.
        assert_eq!(sent[0], "Term39");
        assert!(sent.contains(&"Term0".to_owned()));
        assert!(!sent.contains(&"Term38".to_owned()));

        // Small glossary forwards unmatched homophone targets like `Typeless`.
        let small = GlossaryConfig {
            terms: vec!["Typeless".to_owned(), "Qwen3".to_owned()],
            aliases: Default::default(),
        };
        let _ = run_pipeline("试一下 Typelise", &small, Some(&provider));
        let sent_small = captured.lock().unwrap().clone();
        assert_eq!(sent_small, vec!["Typeless".to_owned(), "Qwen3".to_owned()]);

        // Remote mode (`allow_full_glossary_hints = false`) MUST only send matched terms.
        let _ = run_pipeline_with_options(
            "检查一下 Qwen3",
            &small,
            Some(&provider),
            &StyleConfig::default(),
            false,
        );
        let sent_remote = captured.lock().unwrap().clone();
        assert_eq!(sent_remote, vec!["Qwen3".to_owned()]);
    }

    #[test]
    fn layer1_filler_and_list_formatting_preserve_original_and_pass_risk_clear() {
        let g = GlossaryConfig::default();

        let numbered = run_pipeline("有两点：第一，检查日志。第二，别改配置。", &g, None);
        assert_eq!(
            numbered.original_text,
            "有两点：第一，检查日志。第二，别改配置。"
        );
        assert_eq!(
            numbered.candidate_text,
            "有两点：\n1. 检查日志。\n2. 别改配置。"
        );
        assert_eq!(numbered.risk, RiskAssessment::Clear);

        let bullets = run_pipeline("首先，检查日志。其次，别改配置。最后，跑测试。", &g, None);
        assert_eq!(
            bullets.candidate_text,
            "- 检查日志。\n- 别改配置。\n- 跑测试。"
        );
        assert_eq!(bullets.risk, RiskAssessment::Clear);

        let filler = run_pipeline("呃，我感觉现在确实好很多。", &g, None);
        assert_eq!(filler.original_text, "呃，我感觉现在确实好很多。");
        assert_eq!(filler.candidate_text, "我感觉现在确实好很多。");
        assert_eq!(filler.risk, RiskAssessment::Clear);

        let corr = run_pipeline("改成 15 秒，呃不，50 秒", &g, None);
        assert_eq!(corr.candidate_text, "改成 15 秒，呃不，50 秒");
        assert_eq!(corr.risk, RiskAssessment::Clear);

        let alt = run_pipeline("15 秒还是 50 秒，先不定", &g, None);
        assert_eq!(alt.candidate_text, "15 秒还是 50 秒，先不定");
        assert_eq!(alt.risk, RiskAssessment::Clear);
    }

    #[test]
    fn loopback_pipeline_forwards_alias_hints_but_remote_omits_them() {
        let mut glossary = GlossaryConfig::default();
        glossary.terms.push("Hyprland".to_owned());
        glossary
            .aliases
            .insert("海普兰".to_owned(), "Hyprland".to_owned());
        glossary
            .aliases
            .insert("LMMCP".to_owned(), "llama.cpp".to_owned());

        let seen = Arc::new(Mutex::new(Vec::<Vec<(String, String)>>::new()));
        let seen_clone = Arc::clone(&seen);
        let provider = crate::polish::FakePolishProvider::from_fn(move |req| {
            seen_clone.lock().unwrap().push(req.aliases.clone());
            Ok(crate::polish::PolishResponse {
                text: req.text.clone(),
            })
        });

        let _ = run_pipeline_with_options(
            "我们在海婆兰上跑一下",
            &glossary,
            Some(&provider),
            &StyleConfig::default(),
            true,
        );
        let _ = run_pipeline_with_options(
            "我们在海婆兰上跑一下",
            &glossary,
            Some(&provider),
            &StyleConfig::default(),
            false,
        );

        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].contains(&("海普兰".to_owned(), "Hyprland".to_owned())));
        assert!(calls[0].contains(&("LMMCP".to_owned(), "llama.cpp".to_owned())));
        assert!(
            calls[1].is_empty(),
            "remote polish must not receive unmatched aliases"
        );
    }
}
