//! P1.2: On-demand real style preview (current + adjacent tiers) and safe
//! single-draft repolish modes.
//!
//! Guarantees:
//! - Strictly side-effect free: NEVER writes `learning.json`, `config.toml`, or `stats.json`.
//! - Never auto-pastes or modifies `original_text`.
//! - Respects remote opt-in boundaries: remote endpoints receive ONLY `matched_terms`
//!   and NEVER personal examples, custom prompts, manual filler/keep lists, or aliases.
//! - Short-circuits suspected hotword-list echoes BEFORE calling any polish provider.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::config::{Conciseness, Config, StyleConfig};
use crate::learning::LearningStore;
use crate::pipeline::run_pipeline_with_context;
use crate::polish::{PolishDegradeReason, PolishProvider, PolishStatus};
use crate::scene::{detect_hotword_list_echo, select_hotwords};

/// Actionable repolish preset triggered directly on an expanded draft.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftRepolishMode {
    /// Trim fillers and redundancy more tightly while keeping all independent requirements.
    Tighter,
    /// Smooth phrasing naturally while preserving personal tone and subjective judgments.
    Natural,
    /// Keep original wording and order; remove only pure hesitation fillers outside quotes.
    Verbatim,
    /// Reorganize long text into concise semantic paragraphs/lists without inventing conclusions.
    List,
    /// Fix only obvious typos, canonical casing, punctuation, and spacing.
    FixOnly,
    /// Restore raw ASR `original_text` immediately without calling any model.
    RestoreOriginal,
}

impl DraftRepolishMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tighter => "tighter",
            Self::Natural => "natural",
            Self::Verbatim => "verbatim",
            Self::List => "list",
            Self::FixOnly => "fix_only",
            Self::RestoreOriginal => "restore_original",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tighter => "再精简",
            Self::Natural => "自然些",
            Self::Verbatim => "保留原话",
            Self::List => "列清单",
            Self::FixOnly => "只纠错",
            Self::RestoreOriginal => "恢复原文",
        }
    }
}

/// Build an ephemeral [`StyleConfig`] for one draft repolish action without mutating config.
pub fn build_repolish_style(base: &StyleConfig, mode: DraftRepolishMode) -> StyleConfig {
    let mut style = base.clone();
    match mode {
        DraftRepolishMode::Tighter => {
            style.conciseness = Conciseness::Concise;
        }
        DraftRepolishMode::Natural => {
            style.conciseness = Conciseness::Natural;
        }
        DraftRepolishMode::Verbatim => {
            style.conciseness = Conciseness::Verbatim;
            style.semantic_formatting = false;
            style.auto_lists = false;
            style.auto_paragraphs = false;
        }
        DraftRepolishMode::List => {
            style.conciseness = Conciseness::Structured;
            style.list_mode = true;
            style.semantic_formatting = true;
            style.auto_lists = true;
        }
        DraftRepolishMode::FixOnly => {
            style.conciseness = Conciseness::Verbatim;
            style.fix_only_mode = true;
            style.semantic_formatting = false;
            style.clean_fillers = false;
            style.dedupe_repetition = false;
            style.allow_reorder = false;
            style.merge_self_corrections = false;
            style.auto_lists = false;
            style.auto_paragraphs = false;
        }
        DraftRepolishMode::RestoreOriginal => {}
    }
    style
}

/// Strip personal style fields before sending any request to a remote (non-loopback) endpoint.
pub fn sanitize_style_for_remote(style: &StyleConfig) -> StyleConfig {
    let mut out = style.clone();
    out.custom_prompt = None;
    out.remove_fillers.clear();
    out.keep_words.clear();
    out.examples.clear();
    out.adapted_fillers.clear();
    out.adapted_layouts.clear();
    out
}

/// Return the current tier plus its immediate adjacent tier(s) (2–3 tiers total)
/// so real previews run strictly on demand instead of hitting all 5 tiers unnecessarily.
pub fn adjacent_conciseness_tiers(current: Conciseness) -> Vec<Conciseness> {
    match current {
        Conciseness::Verbatim => vec![Conciseness::Verbatim, Conciseness::Light],
        Conciseness::Light => vec![
            Conciseness::Verbatim,
            Conciseness::Light,
            Conciseness::Natural,
        ],
        Conciseness::Natural => vec![
            Conciseness::Light,
            Conciseness::Natural,
            Conciseness::Concise,
        ],
        Conciseness::Concise => vec![
            Conciseness::Natural,
            Conciseness::Concise,
            Conciseness::Structured,
        ],
        Conciseness::Structured => vec![Conciseness::Concise, Conciseness::Structured],
    }
}

/// Result of running one tier inside a real style preview comparison.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StylePreviewItem {
    pub conciseness: Conciseness,
    pub is_current: bool,
    pub text: String,
    pub diff_summary: String,
    pub elapsed_ms: u64,
    pub polish_status: PolishStatus,
    pub degrade_reason: Option<PolishDegradeReason>,
    pub risk_flagged: bool,
}

/// Complete comparison response returned by [`run_real_style_preview`].
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StylePreviewResponse {
    pub input_text: String,
    pub is_remote: bool,
    pub remote_notice: Option<String>,
    pub items: Vec<StylePreviewItem>,
}

/// Compute a concise, privacy-safe character-delta summary between `base` and `output`,
/// surfacing explicit degrade reasons (e.g. `ProtectedSpanChanged`) when fallback occurred.
pub fn summarize_preview_diff(base: &str, output: &str, degraded: bool) -> String {
    summarize_preview_diff_with_reason(
        base,
        output,
        if degraded {
            Some(PolishDegradeReason::RejectedDrift)
        } else {
            None
        },
    )
}

/// Variant of [`summarize_preview_diff`] that names the specific fallback reason.
pub fn summarize_preview_diff_with_reason(
    base: &str,
    output: &str,
    degrade_reason: Option<PolishDegradeReason>,
) -> String {
    if let Some(reason) = degrade_reason
        && reason != PolishDegradeReason::Disabled
    {
        return match reason {
            PolishDegradeReason::ProtectedSpanChanged => {
                "改写破坏了代码或引语，已保留基础文本".to_owned()
            }
            PolishDegradeReason::Timeout => "整理超时，已保留基础文本".to_owned(),
            PolishDegradeReason::EmptyOutput => "整理输出为空，已保留基础文本".to_owned(),
            PolishDegradeReason::InvalidResponse => "整理输出无效，已保留基础文本".to_owned(),
            PolishDegradeReason::MissingApiKeyEnv => {
                "整理缺少密钥环境变量，已保留基础文本".to_owned()
            }
            PolishDegradeReason::HttpStatus(code) => {
                format!("整理服务异常 ({code})，已保留基础文本")
            }
            PolishDegradeReason::NetworkError => "整理服务不可用，已保留基础文本".to_owned(),
            PolishDegradeReason::RejectedDrift => "已降级，保留基础文本".to_owned(),
            PolishDegradeReason::Disabled => unreachable!(),
        };
    }
    if base == output {
        return "文字未变".to_owned();
    }
    let b_len = base.chars().count();
    let o_len = output.chars().count();
    if o_len < b_len {
        format!("精简 {} 字", b_len - o_len)
    } else if o_len > b_len {
        format!("增加 {} 字", o_len - b_len)
    } else {
        "等长改写".to_owned()
    }
}

/// Validate that a `DraftRepolishMode::List` output did not silently drop explicit
/// enumerated items or collapse an explicit multi-item sequence into one line.
pub fn validate_list_repolish_output(input: &str, output: &str) -> bool {
    let expected = count_explicit_list_markers(input);
    if expected < 2 {
        return !output.trim().is_empty();
    }
    let non_empty_lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty_lines.len() < expected {
        return false;
    }
    let list_lines = non_empty_lines
        .iter()
        .filter(|line| {
            line.starts_with("- ")
                || line.starts_with("* ")
                || line.starts_with("• ")
                || line.chars().next().is_some_and(|c| c.is_ascii_digit())
                    && (line.contains(". ") || line.contains("、") || line.contains(".)"))
        })
        .count();
    list_lines >= expected
}

fn count_explicit_list_markers(text: &str) -> usize {
    const CN_SEQ: &[&str] = &["第一", "第二", "第三", "第四", "第五", "第六"];
    let cn_hits = CN_SEQ.iter().filter(|m| text.contains(**m)).count();
    if cn_hits >= 2 {
        return cn_hits;
    }
    const SEQ_WORDS: &[&str] = &["首先", "其次", "再次", "最后"];
    let seq_hits = SEQ_WORDS.iter().filter(|m| text.contains(**m)).count();
    if seq_hits >= 2 {
        return seq_hits;
    }
    let mut num_markers = 0usize;
    for line in text.lines() {
        let t = line.trim_start();
        if t.chars().next().is_some_and(|c| c.is_ascii_digit())
            && (t.contains(". ") || t.contains("、"))
        {
            num_markers += 1;
        }
    }
    num_markers
}

/// Run an on-demand real style preview across the current tier and its adjacent tier(s)
/// using a fixed input text.
///
/// Strictly read-only: NEVER writes `learning.json`, `config.toml`, or `stats.json`.
pub fn run_real_style_preview(
    input_text: &str,
    config: &Config,
    learning: Option<&LearningStore>,
    provider: Option<&dyn PolishProvider>,
    cancel_flag: Option<&AtomicBool>,
) -> Result<StylePreviewResponse, String> {
    let trimmed = input_text.trim();
    if trimmed.is_empty() {
        return Err("预览文本不能为空".to_owned());
    }

    let is_remote = config.polish.as_ref().is_some_and(|p| p.is_remote());
    if is_remote && !config.polish.as_ref().is_some_and(|p| p.allow_remote) {
        return Err("远端整理未获授权，请在配置中显式开启 allow_remote".to_owned());
    }
    let remote_notice = if is_remote && config.polish.as_ref().is_some_and(|p| p.enabled) {
        Some("将发送到已授权的远端整理服务（不含个人示例、提示词或未命中词表）".to_owned())
    } else {
        None
    };

    let actual_hotwords = select_hotwords(
        &config.glossary,
        learning,
        config.glossary.scene,
        None,
        config.glossary.hotword_budget,
    );
    // Short-circuit suspected hotword-list echo BEFORE calling any provider.
    if detect_hotword_list_echo(trimmed, &actual_hotwords) {
        return Err("输入疑似为热词表回显，已跳过整理预览以防外发或误改".to_owned());
    }

    let effective_glossary = match learning {
        Some(store) if !is_remote => store.effective_glossary(&config.glossary),
        _ => config.glossary.clone(),
    };
    let tiers = adjacent_conciseness_tiers(config.style.conciseness);
    let mut items = Vec::with_capacity(tiers.len());

    for tier in tiers {
        if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
            return Err("已取消预览".to_owned());
        }
        let mut tier_style = if is_remote {
            sanitize_style_for_remote(&config.style)
        } else {
            config.style.clone()
        };
        tier_style.conciseness = tier;

        let started = Instant::now();
        let res = run_pipeline_with_context(
            trimmed,
            &config.glossary,
            &effective_glossary,
            if is_remote { None } else { learning },
            config.glossary.scene,
            provider,
            &tier_style,
            !is_remote,
        );
        let elapsed_ms = started.elapsed().as_millis() as u64;
        if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
            return Err("已取消预览".to_owned());
        }
        let diff_summary = summarize_preview_diff_with_reason(
            &res.layer1_text,
            &res.candidate_text,
            res.degrade_reason,
        );

        items.push(StylePreviewItem {
            conciseness: tier,
            is_current: tier == config.style.conciseness,
            text: res.candidate_text,
            diff_summary,
            elapsed_ms,
            polish_status: res.polish_status,
            degrade_reason: res.degrade_reason,
            risk_flagged: res.risk.is_flagged(),
        });
    }

    Ok(StylePreviewResponse {
        input_text: trimmed.to_owned(),
        is_remote,
        remote_notice,
        items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{PolishConfig, StyleExample, StylePreset};
    use crate::polish::{FakePolishProvider, PolishResponse};
    use std::sync::{Arc, Mutex};

    #[test]
    fn adjacent_tiers_cover_only_current_and_neighbors() {
        assert_eq!(
            adjacent_conciseness_tiers(Conciseness::Verbatim),
            vec![Conciseness::Verbatim, Conciseness::Light]
        );
        assert_eq!(
            adjacent_conciseness_tiers(Conciseness::Light),
            vec![
                Conciseness::Verbatim,
                Conciseness::Light,
                Conciseness::Natural
            ]
        );
        assert_eq!(
            adjacent_conciseness_tiers(Conciseness::Structured),
            vec![Conciseness::Concise, Conciseness::Structured]
        );
    }

    #[test]
    fn remote_preview_strips_personal_records_and_unmatched_terms() {
        let mut cfg = Config {
            polish: Some(PolishConfig {
                enabled: true,
                endpoint: "https://example.com/v1".to_owned(),
                model: "remote".to_owned(),
                api_key_env: None,
                api_key: None,
                timeout_ms: 5_000,
                allow_remote: true,
            }),
            ..Config::default()
        };
        cfg.style.preset = StylePreset::AiPrompt;
        cfg.style.custom_prompt = Some("SECRET_PERSONAL_PROMPT".to_owned());
        cfg.style.remove_fillers = vec!["SECRET_FILLER".to_owned()];
        cfg.style.keep_words = vec!["SECRET_KEEP".to_owned()];
        cfg.style.examples = vec![StyleExample {
            spoken: "SECRET_SPOKEN".to_owned(),
            polished: "SECRET_POLISHED".to_owned(),
            enabled: true,
        }];
        cfg.glossary.terms = vec!["MatchedTerm".to_owned(), "UnmatchedSecret".to_owned()];
        cfg.glossary
            .aliases
            .insert("secret_alias".to_owned(), "UnmatchedSecret".to_owned());

        let captured = Arc::new(Mutex::new(Vec::<(
            String,
            Vec<String>,
            Vec<(String, String)>,
        )>::new()));
        let cap_clone = Arc::clone(&captured);
        let provider = FakePolishProvider::from_fn(move |req| {
            cap_clone.lock().unwrap().push((
                req.system_prompt.clone(),
                req.terms.clone(),
                req.aliases.clone(),
            ));
            Ok(PolishResponse {
                text: req.text.clone(),
            })
        });

        let resp = run_real_style_preview(
            "检查 MatchedTerm，先分析，暂时不要改",
            &cfg,
            None,
            Some(&provider),
            None,
        )
        .expect("preview succeeds");

        assert!(resp.is_remote);
        assert!(resp.remote_notice.is_some());
        assert_eq!(resp.items.len(), 3);
        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 3);
        for (prompt, terms, aliases) in calls.iter() {
            assert!(!prompt.contains("SECRET_PERSONAL_PROMPT"));
            assert!(!prompt.contains("SECRET_FILLER"));
            assert!(!prompt.contains("SECRET_KEEP"));
            assert!(!prompt.contains("SECRET_SPOKEN"));
            assert_eq!(terms, &vec!["MatchedTerm".to_owned()]);
            assert!(aliases.is_empty());
        }
    }

    #[test]
    fn preview_short_circuits_hotword_echo_and_honors_cancel() {
        let mut cfg = Config::default();
        cfg.glossary.terms = vec![
            "T3 Code".to_owned(),
            "code".to_owned(),
            "tool call".to_owned(),
        ];
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let provider = FakePolishProvider::from_fn(move |req| {
            c.fetch_add(1, Ordering::AcqRel);
            Ok(PolishResponse {
                text: req.text.clone(),
            })
        });

        // Echo input MUST be rejected before touching provider.
        let err =
            run_real_style_preview("T3 Code code tool call", &cfg, None, Some(&provider), None)
                .unwrap_err();
        assert!(err.contains("回显"));
        assert_eq!(calls.load(Ordering::Acquire), 0);

        // Pre-cancelled flag stops immediately before calling provider.
        let cancel = AtomicBool::new(true);
        let err2 = run_real_style_preview(
            "这是一句正常的话",
            &cfg,
            None,
            Some(&provider),
            Some(&cancel),
        )
        .unwrap_err();
        assert!(err2.contains("取消"));
        assert_eq!(calls.load(Ordering::Acquire), 0);
    }

    #[test]
    fn preview_disabled_model_returns_disabled_status_without_fake_rewrite() {
        let cfg = Config::default();
        let resp = run_real_style_preview("呃，我觉得先分析一下", &cfg, None, None, None).unwrap();
        assert!(!resp.items.is_empty());
        assert!(
            resp.items
                .iter()
                .all(|item| item.polish_status == PolishStatus::Disabled)
        );
    }

    #[test]
    fn fix_only_system_instruction_survives_remote_sanitization() {
        let base = StyleConfig::default();
        let fix_style = build_repolish_style(&base, DraftRepolishMode::FixOnly);
        let sanitized = sanitize_style_for_remote(&fix_style);
        assert!(sanitized.fix_only_mode);
        let prompt = crate::polish::build_system_prompt(&sanitized);
        assert!(prompt.contains("只纠错"));
        assert!(prompt.contains("绝不删减任何口癖"));

        let list_style = build_repolish_style(&base, DraftRepolishMode::List);
        let sanitized_list = sanitize_style_for_remote(&list_style);
        assert!(sanitized_list.list_mode);
        let list_prompt = crate::polish::build_system_prompt(&sanitized_list);
        assert!(list_prompt.contains("最高优先级（列清单模式）"));
        assert!(list_prompt.contains("保留原文"));

        // Deterministic list validator catches dropped first item or prose collapse.
        assert!(!validate_list_repolish_output(
            "第一，导出日志，第二，别改阈值，第三，周五复查。",
            "别改阈值；周五复查。"
        ));
        assert!(!validate_list_repolish_output(
            "第一，导出日志，第二，别改阈值，第三，周五复查。",
            "1. 别改阈值\n2. 周五复查"
        ));
        assert!(validate_list_repolish_output(
            "第一，导出日志，第二，别改阈值，第三，周五复查。",
            "1. 导出日志\n2. 别改阈值\n3. 周五复查"
        ));
        assert_eq!(
            summarize_preview_diff("基础文本", "基础文本", true),
            "已降级，保留基础文本"
        );
        assert_eq!(
            summarize_preview_diff_with_reason(
                "基础文本",
                "基础文本",
                Some(PolishDegradeReason::ProtectedSpanChanged)
            ),
            "改写破坏了代码或引语，已保留基础文本"
        );
    }
}
