//! Convenience runner combining Layer 1 (glossary), Layer 2 (polish), and Layer 3 (risk).

use std::fmt;

use crate::config::{GlossaryConfig, StyleConfig};
use crate::context_disambig::ContextPreferenceCache;
use crate::glossary::{
    apply_layer1_with_style, find_canonical_multiword_term_spans, find_protected_spans,
    find_structural_protected_spans,
};
use crate::learning::LearningStore;
use crate::polish::{
    PolishDegradeReason, PolishProvider, PolishStatus, polish_with_fallback_styled_with_aliases,
};
use crate::risk::{ChangeDirection, RiskAssessment, RiskKind, assess_risk};
use crate::scene::{
    DictationScene, DisambiguationOption, build_polish_alias_hints_for_sentence,
    build_polish_terms_for_sentence, find_disambiguation_options_with_context,
};

/// Complete result of running the 3-layer text pipeline on one ASR transcript.
#[derive(Clone, PartialEq, Eq)]
pub struct PipelineResult {
    pub original_text: String,
    /// Layer 1 text using explicit **manual** `config.toml` aliases only (risk-check baseline).
    pub manual_baseline_text: String,
    pub layer1_text: String,
    pub candidate_text: String,
    pub matched_terms: Vec<String>,
    pub applied_aliases: usize,
    pub scene: DictationScene,
    pub polish_status: PolishStatus,
    pub degrade_reason: Option<PolishDegradeReason>,
    pub risk: RiskAssessment,
    pub disambiguations: Vec<DisambiguationOption>,
}

impl fmt::Debug for PipelineResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PipelineResult")
            .field("original_chars", &self.original_text.chars().count())
            .field("candidate_chars", &self.candidate_text.chars().count())
            .field("matched_terms_count", &self.matched_terms.len())
            .field("applied_aliases", &self.applied_aliases)
            .field("scene", &self.scene)
            .field("polish_status", &self.polish_status)
            .field("degrade_reason", &self.degrade_reason)
            .field("risk_flagged", &self.risk.is_flagged())
            .field("disambiguations_count", &self.disambiguations.len())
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
    run_pipeline_with_context(
        raw_asr,
        glossary,
        glossary,
        None,
        glossary.scene,
        provider,
        style,
        allow_full_glossary_hints,
    )
}

/// Run the full P1.1-aware 3-layer pipeline:
/// - `manual_glossary` provides the explicit user-configured risk-check baseline so
///   automatic rules inside `effective_glossary` can NEVER bypass Layer 3 risk checks.
/// - `scene` and `learning` guide local loopback term/alias hint selection within budgets.
/// - Remote endpoints (`allow_full_glossary_hints = false`) receive ONLY `matched_terms`
///   and NO aliases.
#[allow(clippy::too_many_arguments)]
pub fn run_pipeline_with_context(
    raw_asr: &str,
    manual_glossary: &GlossaryConfig,
    effective_glossary: &GlossaryConfig,
    learning: Option<&LearningStore>,
    scene: DictationScene,
    provider: Option<&dyn PolishProvider>,
    style: &StyleConfig,
    allow_full_glossary_hints: bool,
) -> PipelineResult {
    run_pipeline_with_context_prefs(
        raw_asr,
        manual_glossary,
        effective_glossary,
        learning,
        None,
        scene,
        provider,
        style,
        allow_full_glossary_hints,
    )
}

/// Full pipeline variant accepting an ephemeral in-memory [`ContextPreferenceCache`]
/// for per-occurrence contextual ranking of multi-target personal disambiguations.
#[allow(clippy::too_many_arguments)]
pub fn run_pipeline_with_context_prefs(
    raw_asr: &str,
    manual_glossary: &GlossaryConfig,
    effective_glossary: &GlossaryConfig,
    learning: Option<&LearningStore>,
    context_prefs: Option<&ContextPreferenceCache>,
    scene: DictationScene,
    provider: Option<&dyn PolishProvider>,
    style: &StyleConfig,
    allow_full_glossary_hints: bool,
) -> PipelineResult {
    // Layer explicitly adopted local style adaptations BEFORE Layer 1 so even
    // no-LLM / degraded runs apply safe context-gated adopted filler preferences.
    let effective_style = if allow_full_glossary_hints {
        match learning {
            Some(store) => store.apply_style_adaptation(style),
            None => style.clone(),
        }
    } else {
        crate::repolish::sanitize_style_for_remote(style)
    };
    let manual_baseline = apply_layer1_with_style(raw_asr, manual_glossary, &effective_style);
    let layer1 = if effective_glossary == manual_glossary {
        manual_baseline.clone()
    } else {
        apply_layer1_with_style(raw_asr, effective_glossary, &effective_style)
    };
    let polish_terms = if allow_full_glossary_hints {
        build_polish_terms_for_sentence(
            &layer1.matched_terms,
            effective_glossary,
            learning,
            scene,
            MAX_POLISH_TERMS,
        )
    } else {
        layer1.matched_terms.clone()
    };
    let polish_aliases = if allow_full_glossary_hints {
        build_polish_alias_hints_for_sentence(
            raw_asr,
            effective_glossary,
            scene,
            MAX_POLISH_ALIAS_HINTS,
        )
    } else {
        Vec::new()
    };
    let polish = polish_with_fallback_styled_with_aliases(
        &layer1.text,
        &polish_terms,
        &polish_aliases,
        provider,
        &effective_style,
    );
    let mut degrade_reason = polish.degrade_reason();
    let mut candidate_text = polish.text().to_owned();
    // Deterministic guards ensuring disabled advanced switches and protected spans
    // (fences, inline backticks, explicit quotes, paths, URLs, dotted identifiers/calls)
    // cannot be silently broken by an LLM ignoring prompt instructions.
    if degrade_reason.is_none()
        && violates_disabled_style_switches(&layer1.text, &candidate_text, style)
    {
        degrade_reason = Some(PolishDegradeReason::RejectedDrift);
        candidate_text = layer1.text.clone();
    }
    if degrade_reason.is_none()
        && violates_protected_spans(&layer1.text, &candidate_text, effective_glossary, scene)
    {
        degrade_reason = Some(PolishDegradeReason::ProtectedSpanChanged);
        candidate_text = layer1.text.clone();
    }
    let polish_status = PolishStatus::from_pipeline(degrade_reason, &layer1.text, &candidate_text);
    // Compare against the **manual** baseline (raw ASR + explicit user config aliases only)
    // so automatic rules learned in `learning.json` and Layer 2 edits BOTH undergo Layer 3 risk checks.
    let risk = assess_risk(&manual_baseline.text, &candidate_text);
    let disambiguations = find_disambiguation_options_with_context(
        &candidate_text,
        effective_glossary,
        scene,
        learning,
        context_prefs,
    );

    PipelineResult {
        original_text: raw_asr.to_owned(),
        manual_baseline_text: manual_baseline.text,
        layer1_text: layer1.text,
        candidate_text,
        matched_terms: layer1.matched_terms,
        applied_aliases: layer1.applied_aliases,
        scene,
        polish_status,
        degrade_reason,
        risk,
        disambiguations,
    }
}

/// Verify that Layer 2 did not alter, drop, duplicate, or reorder protected spans present in `base`.
///
/// 1. Backtick code spans (inline `` `...` `` and fenced ```` ```...``` ````) must match
///    as an **exact ordered sequence** (catches edits, drops, reordering, AND extra duplicates).
/// 2. Explicit paired quotes (`“...”` / `「...」` / `"..."`): when `base` already contains
///    quotes, they must remain an **exact ordered sequence** (catches edits, drops,
///    reordering, AND duplicating an existing quote like `“好”` -> `“好”“好”`). When `base`
///    has no quotes, Layer 2 may still legitimately add quotes (`他说：你好。` -> `他说：“你好。”`).
/// 3. Relative order across **all** structural spans (`code` and `quote` together) must be
///    preserved (catches swapping `` `a` `` and `“b”`).
/// 4. Non-structural code/path/URL tokens (`./code`, `src/code.rs`, `C:\src\code\a`,
///    `foo.code()`, `code_v2`, `https://...`) and canonical multi-word terms (`T3 Code`)
///    that existed in `base` must remain exact (complete token, exact multiplicity, exact
///    order) in `candidate` — while newly introduced tokens absent from `base` (such as
///    normal term corrections like `STUB_POLISHED`) are never blocked.
fn violates_protected_spans(
    base: &str,
    candidate: &str,
    glossary: &GlossaryConfig,
    scene: DictationScene,
) -> bool {
    let base_structural = extract_structural_slices(base);
    let cand_structural = extract_structural_slices(candidate);

    let (base_code, base_quotes) = split_code_and_quote(&base_structural);
    let (cand_code, cand_quotes) = split_code_and_quote(&cand_structural);

    if base_code != cand_code {
        return true;
    }
    if !base_quotes.is_empty() && base_quotes != cand_quotes {
        return true;
    }

    // Check combined cross-kind order (`code` vs `quote`).
    if !base_structural.is_empty() {
        let mut ci = 0usize;
        for b in &base_structural {
            let mut matched = false;
            while ci < cand_structural.len() {
                if cand_structural[ci] == *b {
                    ci += 1;
                    matched = true;
                    break;
                }
                ci += 1;
            }
            if !matched {
                return true;
            }
        }
    }

    let base_tokens = extract_ordered_non_structural_tokens(base, glossary, scene);
    if base_tokens.is_empty() {
        return false;
    }
    let base_token_set: std::collections::BTreeSet<&str> =
        base_tokens.iter().map(String::as_str).collect();
    let cand_tokens = extract_ordered_non_structural_tokens(candidate, glossary, scene);
    let filtered_cand: Vec<&str> = cand_tokens
        .iter()
        .map(String::as_str)
        .filter(|t| base_token_set.contains(t))
        .collect();
    let base_refs: Vec<&str> = base_tokens.iter().map(String::as_str).collect();
    filtered_cand != base_refs
}

fn extract_structural_slices(text: &str) -> Vec<&str> {
    find_structural_protected_spans(text)
        .into_iter()
        .map(|(s, e)| &text[s..e])
        .collect()
}

fn split_code_and_quote<'a>(spans: &[&'a str]) -> (Vec<&'a str>, Vec<&'a str>) {
    let mut code_spans = Vec::new();
    let mut quote_spans = Vec::new();
    for &slice in spans {
        if slice.starts_with('`') {
            code_spans.push(slice);
        } else {
            quote_spans.push(slice);
        }
    }
    (code_spans, quote_spans)
}

fn extract_ordered_non_structural_tokens(
    text: &str,
    glossary: &GlossaryConfig,
    scene: DictationScene,
) -> Vec<String> {
    let code_ranges: Vec<(usize, usize)> = find_structural_protected_spans(text)
        .into_iter()
        .filter(|&(s, _)| text[s..].starts_with('`'))
        .collect();

    let mut out = Vec::new();
    let mut cursor = 0usize;
    let mut collect_chunk = |chunk: &str| {
        for line in chunk.split('\n') {
            let mut entries: Vec<(usize, String)> = Vec::new();
            for (ps, pe) in find_protected_spans(line) {
                let tok = &line[ps..pe];
                let is_code_path_url = tok.starts_with("http://")
                    || tok.starts_with("https://")
                    || tok.contains('/')
                    || tok.contains('\\')
                    || tok.contains('_')
                    || (tok.contains('.') && tok.bytes().any(|b| b.is_ascii_alphabetic()))
                    || tok.ends_with("()");
                if is_code_path_url {
                    entries.push((ps, tok.to_owned()));
                }
            }
            for (ts, te) in
                find_canonical_multiword_term_spans(line, &glossary.terms, scene.builtin_terms())
            {
                if !entries
                    .iter()
                    .any(|(s, tok)| ts < *s + tok.len() && te > *s)
                {
                    entries.push((ts, line[ts..te].to_owned()));
                }
            }
            entries.sort_by_key(|(s, _)| *s);
            for (_, tok) in entries {
                out.push(tok);
            }
        }
    };
    for (s, e) in code_ranges {
        if cursor < s {
            collect_chunk(&text[cursor..s]);
        }
        cursor = e;
    }
    if cursor < text.len() {
        collect_chunk(&text[cursor..]);
    }
    out
}

fn violates_disabled_style_switches(base: &str, candidate: &str, style: &StyleConfig) -> bool {
    // 1. `merge_self_corrections = false`: reject if LLM deleted any number/unit present in base.
    if !style.merge_self_corrections {
        let diff = assess_risk(base, candidate);
        if diff.findings().iter().any(|f| {
            f.kind == RiskKind::NumberOrUnitChanged && f.direction == ChangeDirection::Removed
        }) {
            return true;
        }
    }
    // 2. `clean_fillers = false`: reject if leading hesitation filler was stripped.
    if !style.clean_fillers {
        for filler in ["嗯", "呃", "额"] {
            if base.trim_start().starts_with(filler) && !candidate.trim_start().starts_with(filler)
            {
                return true;
            }
        }
    }
    // 3. `auto_lists = false` (and not explicit `list_mode`): reject newly introduced list lines
    // and reject losing/reordering explicit multi-item ordinals (e.g. `第一…第二…第三…`).
    if !style.auto_lists && !style.list_mode {
        let is_list_line = |l: &str| {
            let t = l.trim_start();
            t.starts_with("- ")
                || t.starts_with("* ")
                || (t.chars().next().is_some_and(|c| c.is_ascii_digit()) && t.contains(". "))
        };
        let base_lists = base.lines().filter(|l| is_list_line(l)).count();
        let cand_lists = candidate.lines().filter(|l| is_list_line(l)).count();
        if cand_lists > base_lists {
            return true;
        }
        if dropped_or_reordered_ordinals(base, candidate) {
            return true;
        }
    }
    // 4. `dedupe_repetition = false`: reject if an obvious adjacent repeated span
    // present in `base` (e.g. `我觉得，我觉得`, `我感觉我感觉`, `code code`) was collapsed.
    !style.dedupe_repetition && collapsed_adjacent_repetition(base, candidate)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OrdinalMarker {
    Zh(u32),
    Digit(u32),
    Keyword(&'static str),
}

fn is_ordinal_prev_boundary(prev: Option<char>) -> bool {
    match prev {
        None => true,
        Some(c) => {
            c.is_whitespace()
                || matches!(
                    c,
                    '，' | ','
                        | '、'
                        | '；'
                        | ';'
                        | '。'
                        | '.'
                        | '：'
                        | ':'
                        | '！'
                        | '!'
                        | '？'
                        | '?'
                        | '“'
                        | '"'
                        | '（'
                        | '('
                )
        }
    }
}

fn is_ordinal_next_boundary(next: Option<char>) -> bool {
    matches!(
        next,
        Some(c)
            if c.is_whitespace()
                || matches!(
                    c,
                    '，' | ',' | '、' | '；' | ';' | '。' | '.' | '：' | ':' | ')' | '）'
                )
    )
}

fn parse_zh_ordinal_value(chars: &[char]) -> Option<(u32, usize)> {
    if chars.is_empty() {
        return None;
    }
    if chars[0].is_ascii_digit() {
        let mut end = 0;
        while end < chars.len() && chars[end].is_ascii_digit() {
            end += 1;
        }
        let s: String = chars[..end].iter().collect();
        return s.parse::<u32>().ok().map(|n| (n, end));
    }
    let digit = |c: char| -> Option<u32> {
        match c {
            '一' => Some(1),
            '二' | '两' => Some(2),
            '三' => Some(3),
            '四' => Some(4),
            '五' => Some(5),
            '六' => Some(6),
            '七' => Some(7),
            '八' => Some(8),
            '九' => Some(9),
            _ => None,
        }
    };
    if chars[0] == '十' {
        if let Some(d) = chars.get(1).copied().and_then(digit) {
            return Some((10 + d, 2));
        }
        return Some((10, 1));
    }
    if let Some(first) = digit(chars[0]) {
        if chars.get(1) == Some(&'十') {
            if let Some(ones) = chars.get(2).copied().and_then(digit) {
                return Some((first * 10 + ones, 3));
            }
            return Some((first * 10, 2));
        }
        return Some((first, 1));
    }
    None
}

fn extract_explicit_ordinals(text: &str) -> Vec<OrdinalMarker> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let prev = if i == 0 { None } else { Some(chars[i - 1]) };
        if !is_ordinal_prev_boundary(prev) {
            i += 1;
            continue;
        }
        // 1. `第<num>[条/点/步/项]<sep>`
        if chars[i] == '第'
            && let Some((num, consumed)) = parse_zh_ordinal_value(&chars[i + 1..])
        {
            let mut end = i + 1 + consumed;
            if matches!(chars.get(end), Some('条' | '点' | '步' | '项')) {
                end += 1;
            }
            if is_ordinal_next_boundary(chars.get(end).copied()) {
                out.push(OrdinalMarker::Zh(num));
                i = end + 1;
                continue;
            }
        }
        // 2. Explicit discourse ordinals `首先/其次/再者/再次/最后<sep>`
        let mut matched_kw = None;
        for kw in ["首先", "其次", "再者", "再次", "最后"] {
            let kw_chars: Vec<char> = kw.chars().collect();
            if i + kw_chars.len() <= chars.len()
                && chars[i..i + kw_chars.len()] == kw_chars[..]
                && is_ordinal_next_boundary(chars.get(i + kw_chars.len()).copied())
            {
                matched_kw = Some((kw, kw_chars.len()));
                break;
            }
        }
        if let Some((kw, len)) = matched_kw {
            out.push(OrdinalMarker::Keyword(kw));
            i += len + 1;
            continue;
        }
        // 3. Explicit ASCII list marker `<digits>[.、)）：:]` (never matching decimals like `1.5`)
        if chars[i].is_ascii_digit() {
            let mut end = i;
            while end < chars.len() && chars[end].is_ascii_digit() {
                end += 1;
            }
            if let Some(delim) = chars.get(end).copied()
                && matches!(delim, '.' | '、' | ')' | '）' | '：' | ':')
                && !(delim == '.' && chars.get(end + 1).is_some_and(|c| c.is_ascii_digit()))
                && let Ok(num) = chars[i..end].iter().collect::<String>().parse::<u32>()
            {
                out.push(OrdinalMarker::Digit(num));
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn dropped_or_reordered_ordinals(base: &str, candidate: &str) -> bool {
    let base_ordinals = extract_explicit_ordinals(base);
    if base_ordinals.len() < 2 {
        return false;
    }
    let cand_ordinals = extract_explicit_ordinals(candidate);
    cand_ordinals != base_ordinals
}

fn is_repetition_sep(c: char) -> bool {
    c.is_whitespace() || matches!(c, '，' | ',' | '、' | '；' | ';')
}

fn is_repetition_unit_char(c: char) -> bool {
    c.is_alphanumeric()
}

fn count_adjacent_pair_occurrences(chars: &[char], unit: &[char]) -> usize {
    let unit_len = unit.len();
    if unit_len < 2 || chars.len() < unit_len * 2 {
        return 0;
    }
    let is_ascii_unit = unit.iter().all(|c| c.is_ascii_alphanumeric());
    let eq_unit = |a: &[char], b: &[char]| -> bool {
        if is_ascii_unit {
            a.iter()
                .zip(b.iter())
                .all(|(x, y)| x.eq_ignore_ascii_case(y))
        } else {
            a == b
        }
    };
    let mut count = 0usize;
    let mut i = 0usize;
    while i + unit_len <= chars.len() {
        if is_ascii_unit && i > 0 && chars[i - 1].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        if eq_unit(&chars[i..i + unit_len], unit) {
            let mut j = i + unit_len;
            while j < chars.len() && is_repetition_sep(chars[j]) {
                j += 1;
            }
            if j + unit_len <= chars.len() && eq_unit(&chars[j..j + unit_len], unit) {
                let after = j + unit_len;
                if !is_ascii_unit || after == chars.len() || !chars[after].is_ascii_alphanumeric() {
                    count += 1;
                }
            }
        }
        i += 1;
    }
    count
}

fn collapsed_adjacent_repetition(base: &str, candidate: &str) -> bool {
    let base_chars: Vec<char> = base.chars().collect();
    let cand_chars: Vec<char> = candidate.chars().collect();
    for i in 0..base_chars.len() {
        if !is_repetition_unit_char(base_chars[i]) {
            continue;
        }
        for unit_len in 2..=8 {
            if i + unit_len > base_chars.len() {
                break;
            }
            let unit = &base_chars[i..i + unit_len];
            if !unit.iter().all(|&c| is_repetition_unit_char(c)) {
                break;
            }
            let is_ascii_unit = unit.iter().all(|c| c.is_ascii_alphanumeric());
            if is_ascii_unit && i > 0 && base_chars[i - 1].is_ascii_alphanumeric() {
                break;
            }
            let mut j = i + unit_len;
            while j < base_chars.len() && is_repetition_sep(base_chars[j]) {
                j += 1;
            }
            if j + unit_len > base_chars.len() {
                continue;
            }
            let second = &base_chars[j..j + unit_len];
            let matched = if is_ascii_unit {
                unit.iter()
                    .zip(second.iter())
                    .all(|(x, y)| x.eq_ignore_ascii_case(y))
                    && (j + unit_len == base_chars.len()
                        || !base_chars[j + unit_len].is_ascii_alphanumeric())
            } else {
                unit == second
            };
            if matched {
                let base_pairs = count_adjacent_pair_occurrences(&base_chars, unit);
                let cand_pairs = count_adjacent_pair_occurrences(&cand_chars, unit);
                if cand_pairs < base_pairs {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Conciseness;
    use crate::polish::{FakePolishProvider, PolishResponse};
    use std::sync::{Arc, Mutex};

    #[test]
    fn polish_terms_includes_unmatched_glossary_entries_and_caps_at_32() {
        let mut terms: Vec<String> = (0..40).map(|i| format!("Term{i}")).collect();
        terms.push("Typeless".to_owned());
        let glossary = GlossaryConfig {
            terms,
            aliases: Default::default(),
            ..Default::default()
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
            ..Default::default()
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
    fn remote_pipeline_strips_personal_style_examples_and_prompts() {
        let style = StyleConfig {
            custom_prompt: Some("PRIVATE_CUSTOM_PROMPT".to_owned()),
            remove_fillers: vec!["PRIVATE_FILLER".to_owned()],
            keep_words: vec!["PRIVATE_KEEP".to_owned()],
            examples: vec![crate::config::StyleExample {
                spoken: "TEST_MARKER_A".to_owned(),
                polished: "TEST_MARKER_B".to_owned(),
                enabled: true,
            }],
            ..StyleConfig::default()
        };
        let captured = Arc::new(Mutex::new(Vec::<(bool, bool, bool, bool)>::new()));
        let cap_clone = Arc::clone(&captured);
        let provider = FakePolishProvider::from_fn(move |req| {
            cap_clone.lock().unwrap().push((
                req.system_prompt.contains("TEST_MARKER_A"),
                req.system_prompt.contains("PRIVATE_CUSTOM_PROMPT"),
                req.system_prompt.contains("PRIVATE_FILLER"),
                req.system_prompt.contains("PRIVATE_KEEP"),
            ));
            Ok(PolishResponse {
                text: req.text.clone(),
            })
        });
        let g = GlossaryConfig::default();
        let _ = run_pipeline_with_options("检查服务", &g, Some(&provider), &style, false);
        let _ = run_pipeline_with_options("检查服务", &g, Some(&provider), &style, true);
        let seen = captured.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        // Remote (`allow_full_glossary_hints = false`) must strip ALL personal style fields.
        assert_eq!(seen[0], (false, false, false, false));
        // Local (`allow_full_glossary_hints = true`) keeps them available.
        assert_eq!(seen[1], (true, true, true, true));
    }

    #[test]
    fn p22_no_llm_adopted_fillers_clean_safely_and_remote_never_leaks_adaptations() {
        let g = GlossaryConfig::default();
        let mut store = LearningStore::default();
        for w in ["就是", "那个", "然后", "我觉得"] {
            assert!(store.adopt_filler_adaptation(w, crate::learning::FillerAdaptLevel::Light));
        }
        assert!(store.adopt_layout_adaptation("split_paragraph"));

        // No-LLM run with adopted fillers cleans standalone fillers and collapses stacked `我觉得`,
        // while keeping semantic `就是`, quotes, negation, and numbers untouched!
        let res = run_pipeline_with_context(
            "呃，就是，那个，我觉得，我觉得这个功能还需要改。",
            &g,
            &g,
            Some(&store),
            DictationScene::General,
            None,
            &StyleConfig::default(),
            true,
        );
        assert_eq!(res.candidate_text, "我觉得这个功能还需要改。");

        let semantic = run_pipeline_with_context(
            "这个就是我要的功能。他说：“嗯，先别动。” timeout 还是 15 秒还是 50 秒。",
            &g,
            &g,
            Some(&store),
            DictationScene::General,
            None,
            &StyleConfig::default(),
            true,
        );
        assert!(semantic.candidate_text.contains("这个就是我要的功能"));
        assert!(semantic.candidate_text.contains("他说：“嗯，先别动。”"));
        assert!(semantic.candidate_text.contains("15 秒"));
        assert!(semantic.candidate_text.contains("50 秒"));

        // Disabled curated example is omitted from local prompt; remote strips everything.
        let style_with_ex = StyleConfig {
            examples: vec![
                crate::config::StyleExample {
                    spoken: "ENABLED_EX".to_owned(),
                    polished: "ENABLED_OUT".to_owned(),
                    enabled: true,
                },
                crate::config::StyleExample {
                    spoken: "DISABLED_EX".to_owned(),
                    polished: "DISABLED_OUT".to_owned(),
                    enabled: false,
                },
            ],
            ..StyleConfig::default()
        };
        let seen = Arc::new(Mutex::new(Vec::<(bool, bool, bool, bool)>::new()));
        let seen_c = Arc::clone(&seen);
        let spy = FakePolishProvider::from_fn(move |req| {
            seen_c.lock().unwrap().push((
                req.system_prompt.contains("ENABLED_EX"),
                req.system_prompt.contains("DISABLED_EX"),
                req.system_prompt.contains("已采纳的口癖偏好"),
                req.system_prompt.contains("已采纳的排版偏好"),
            ));
            Ok(PolishResponse {
                text: req.text.clone(),
            })
        });
        let _ = run_pipeline_with_context(
            "检查服务",
            &g,
            &g,
            Some(&store),
            DictationScene::General,
            Some(&spy),
            &style_with_ex,
            true,
        );
        let _ = run_pipeline_with_context(
            "检查服务",
            &g,
            &g,
            Some(&store),
            DictationScene::General,
            Some(&spy),
            &style_with_ex,
            false,
        );
        let got = seen.lock().unwrap().clone();
        assert_eq!(got[0], (true, false, true, true));
        assert_eq!(got[1], (false, false, false, false));

        // Edge cases for explicitly adopted filler preferences.
        // 1. Light vs Strong MUST differ on an isolated sentence-initial filler.
        let mut light_store = LearningStore::default();
        let mut strong_store = LearningStore::default();
        for f in ["就是", "那个", "然后", "我觉得", "呃"] {
            light_store.adopt_filler_adaptation(f, crate::learning::FillerAdaptLevel::Light);
            strong_store.adopt_filler_adaptation(f, crate::learning::FillerAdaptLevel::Strong);
        }
        let isolated = "然后，先分析这段 code。";
        let out_light = run_pipeline_with_context(
            isolated,
            &g,
            &g,
            Some(&light_store),
            DictationScene::General,
            None,
            &StyleConfig::default(),
            true,
        );
        let out_strong = run_pipeline_with_context(
            isolated,
            &g,
            &g,
            Some(&strong_store),
            DictationScene::General,
            None,
            &StyleConfig::default(),
            true,
        );
        assert_eq!(out_light.candidate_text, "然后，先分析这段 code。");
        assert_eq!(out_strong.candidate_text, "先分析这段 code。");

        // 2. Batch 12: Three-tier visible distinction (`Light` vs `Medium` vs `Strong`)
        //    and strict protection of copula/demonstrative/sequential/negation/correction/unresolved.
        let mut med_store = LearningStore::default();
        for f in ["就是", "那个", "然后", "我觉得", "呃", "怎么说呢"] {
            light_store.adopt_filler_adaptation(f, crate::learning::FillerAdaptLevel::Light);
            med_store.adopt_filler_adaptation(f, crate::learning::FillerAdaptLevel::Medium);
            strong_store.adopt_filler_adaptation(f, crate::learning::FillerAdaptLevel::Strong);
        }
        let trio_input = "就是，这个功能，怎么说呢，先看看。";
        let r_l = run_pipeline_with_context(
            trio_input,
            &g,
            &g,
            Some(&light_store),
            DictationScene::General,
            None,
            &StyleConfig::default(),
            true,
        );
        let r_m = run_pipeline_with_context(
            trio_input,
            &g,
            &g,
            Some(&med_store),
            DictationScene::General,
            None,
            &StyleConfig::default(),
            true,
        );
        let r_s = run_pipeline_with_context(
            trio_input,
            &g,
            &g,
            Some(&strong_store),
            DictationScene::General,
            None,
            &StyleConfig::default(),
            true,
        );
        assert_eq!(r_l.candidate_text, "就是，这个功能，怎么说呢，先看看。");
        assert_eq!(r_m.candidate_text, "这个功能，怎么说呢，先看看。");
        assert_eq!(r_s.candidate_text, "这个功能，先看看。");

        for protected in [
            "明天，就是，周一。",
            "明天，那个，文件不要删。",
            "预算，就是，不能超过 50 元。",
            "不是，那个，是这个。",
            "先保存，然后，重启。",
            "这个就是我要的功能。",
            "改成 15 秒，不，50 秒。",
            "15 秒还是 50 秒，先不定。",
        ] {
            for (name, st) in [
                ("light", &light_store),
                ("medium", &med_store),
                ("strong", &strong_store),
            ] {
                let res = run_pipeline_with_context(
                    protected,
                    &g,
                    &g,
                    Some(st),
                    DictationScene::General,
                    None,
                    &StyleConfig::default(),
                    true,
                );
                assert_eq!(
                    res.candidate_text, protected,
                    "{name} must preserve {protected:?}"
                );
            }
        }

        // 2. `dedupe_repetition = false` MUST preserve `我觉得，我觉得`.
        let no_dedupe = StyleConfig {
            dedupe_repetition: false,
            ..StyleConfig::default()
        };
        let out_nodup = run_pipeline_with_context(
            "我觉得，我觉得这个功能还需要改。",
            &g,
            &g,
            Some(&strong_store),
            DictationScene::General,
            None,
            &no_dedupe,
            true,
        );
        assert_eq!(out_nodup.candidate_text, "我觉得，我觉得这个功能还需要改。");

        // 3. Inline backticks, multi-line quotes, mid-sentence `然后`, and filler-only sentences preserved!
        for untouched in [
            "请照抄 `A，就是，B` 这段。",
            "他说：“第一句。\n那个，就是，第二句。”",
            "先保存，然后，重启。",
            "就是，那个，然后。",
            "我觉得这个结论可能不对。",
        ] {
            let r = run_pipeline_with_context(
                untouched,
                &g,
                &g,
                Some(&strong_store),
                DictationScene::General,
                None,
                &StyleConfig::default(),
                true,
            );
            assert_eq!(
                r.candidate_text, untouched,
                "strong mode must preserve: {untouched}"
            );
        }

        // 4. `extract_removed_fillers` detects duplicate `我觉得` collapse + `呃/嗯/额`,
        //    and NEVER treats deleting a single subjective `我觉得` as a filler removal.
        assert!(
            crate::glossary::extract_removed_fillers(
                "呃，我觉得，我觉得这个结论不对。",
                "我觉得这个结论不对。"
            )
            .contains(&"我觉得".to_owned())
        );
        assert!(
            crate::glossary::extract_removed_fillers("呃，先看日志。", "先看日志。")
                .contains(&"呃".to_owned())
        );
        assert!(
            !crate::glossary::extract_removed_fillers(
                "我觉得这个结论可能不对。",
                "这个结论可能不对。"
            )
            .contains(&"我觉得".to_owned())
        );

        // 5. Loading tampered `learning.json` strips non-allowlisted filler/layout entries.
        let tampered = r#"{"adapted_fillers":{"不要":"strong","就是":"light"},"adapted_layouts":["bogus","split_paragraph"]}"#.as_bytes();
        let loaded = LearningStore::from_json_bytes(tampered).unwrap();
        assert!(!loaded.adapted_fillers.contains_key("不要"));
        assert!(loaded.adapted_fillers.contains_key("就是"));
        assert_eq!(loaded.adapted_layouts, vec!["split_paragraph".to_owned()]);

        // 6. `Conciseness::Verbatim` disables `adapted_layouts` too.
        let verbatim = StyleConfig {
            conciseness: crate::config::Conciseness::Verbatim,
            ..StyleConfig::default()
        };
        assert!(
            store
                .apply_style_adaptation(&verbatim)
                .adapted_layouts
                .is_empty()
        );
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
        assert!(
            !calls[0].contains(&("LMMCP".to_owned(), "llama.cpp".to_owned())),
            "unrelated aliases must not be stuffed into local polish prompt"
        );
        assert!(
            calls[1].is_empty(),
            "remote polish must not receive unmatched aliases"
        );
    }

    #[test]
    fn auto_learned_alias_cannot_bypass_risk_check_against_manual_baseline() {
        let manual = GlossaryConfig {
            terms: vec!["Vivado".to_owned()],
            aliases: [("维瓦多".to_owned(), "Vivado".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        // Simulate an automatic rule present only in `effective` (not manual config).
        let mut effective = manual.clone();
        effective
            .aliases
            .insert("staging".to_owned(), "prod".to_owned());

        // Explicit manual alias alone produces no false risk warning.
        let manual_only = run_pipeline_with_context(
            "打开维瓦多检查",
            &manual,
            &manual,
            None,
            DictationScene::Hardware,
            None,
            &StyleConfig::default(),
            true,
        );
        assert_eq!(manual_only.candidate_text, "打开 Vivado 检查");
        assert_eq!(manual_only.risk, RiskAssessment::Clear);

        // Automatic rewrite differing from manual baseline MUST be flagged by Layer 3!
        let auto_risk = run_pipeline_with_context(
            "只改 staging",
            &manual,
            &effective,
            None,
            DictationScene::AiCoding,
            None,
            &StyleConfig::default(),
            true,
        );
        assert!(
            auto_risk.risk.is_flagged(),
            "auto rule must be diffed against manual baseline, not skipped: {:?}",
            auto_risk.risk
        );
    }

    #[test]
    fn disabled_advanced_switches_hold_across_layer1_prompt_and_post_guard() {
        let g = GlossaryConfig::default();
        let off = StyleConfig {
            clean_fillers: false,
            dedupe_repetition: false,
            merge_self_corrections: false,
            auto_lists: false,
            auto_paragraphs: false,
            ..StyleConfig::default()
        };

        // Layer 1 preserves leading filler and does NOT split numbered enumeration.
        let l1 = run_pipeline_with_style(
            "嗯，第一，保留原文，第二，别动 prod，第三，明天再看。",
            &g,
            None,
            &off,
        );
        assert!(l1.candidate_text.starts_with("嗯"));
        assert!(!l1.candidate_text.contains('\n'));

        // Post-guard rejects LLM deleting `15 秒` when `merge_self_corrections = false`.
        let drop_num = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "改成 50 秒。".to_owned(),
            })
        });
        let res_num = run_pipeline_with_style("改成 15 秒，不，50 秒。", &g, Some(&drop_num), &off);
        assert_eq!(
            res_num.degrade_reason,
            Some(PolishDegradeReason::RejectedDrift)
        );
        assert_eq!(res_num.candidate_text, "改成 15 秒，不，50 秒。");

        // Post-guard rejects LLM stripping leading `嗯` when `clean_fillers = false`.
        let drop_filler = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "好的，收到。".to_owned(),
            })
        });
        let res_filler = run_pipeline_with_style("嗯，好的，收到。", &g, Some(&drop_filler), &off);
        assert_eq!(
            res_filler.degrade_reason,
            Some(PolishDegradeReason::RejectedDrift)
        );
        assert_eq!(res_filler.candidate_text, "嗯，好的，收到。");

        // Post-guard rejects LLM introducing numbered list lines when `auto_lists = false`.
        let force_list = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "1. 保留原文\n2. 别动 prod\n3. 明天再看".to_owned(),
            })
        });
        let res_list = run_pipeline_with_style(
            "第一，保留原文，第二，别动 prod，第三，明天再看。",
            &g,
            Some(&force_list),
            &off,
        );
        assert_eq!(
            res_list.degrade_reason,
            Some(PolishDegradeReason::RejectedDrift)
        );
        assert!(!res_list.candidate_text.contains('\n'));

        // Post-guard rejects LLM dropping or reordering explicit multi-item ordinals
        // when `auto_lists = false` (e.g. replacing `第二` with `呃`).
        let drop_ordinal = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "第一，保留原文，呃，别动 prod，第三，明天再看。".to_owned(),
            })
        });
        let res_drop_ord = run_pipeline_with_style(
            "第一，保留原文，第二，别动 prod，第三，明天再看。",
            &g,
            Some(&drop_ordinal),
            &off,
        );
        assert_eq!(
            res_drop_ord.degrade_reason,
            Some(PolishDegradeReason::RejectedDrift)
        );
        assert_eq!(
            res_drop_ord.candidate_text,
            "第一，保留原文，第二，别动 prod，第三，明天再看。"
        );

        let reorder_ordinal = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "第一，保留原文，第三，明天再看，第二，别动 prod。".to_owned(),
            })
        });
        let res_reorder_ord = run_pipeline_with_style(
            "第一，保留原文，第二，别动 prod，第三，明天再看。",
            &g,
            Some(&reorder_ordinal),
            &off,
        );
        assert_eq!(
            res_reorder_ord.degrade_reason,
            Some(PolishDegradeReason::RejectedDrift)
        );
        assert_eq!(
            res_reorder_ord.candidate_text,
            "第一，保留原文，第二，别动 prod，第三，明天再看。"
        );

        // Post-guard allows preserving all ordinals in order (even with punctuation tweaks)
        // and does not false-trigger on non-ordinal uses like `第一次` / `第二次` or `15 秒`.
        let keep_ordinals = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "第一、保留原文；第二、别动 prod；第三、明天再看。".to_owned(),
            })
        });
        let res_keep_ord = run_pipeline_with_style(
            "第一，保留原文，第二，别动 prod，第三，明天再看。",
            &g,
            Some(&keep_ordinals),
            &off,
        );
        assert_eq!(res_keep_ord.degrade_reason, None);
        assert_eq!(
            res_keep_ord.candidate_text,
            "第一、保留原文；第二、别动 prod；第三、明天再看。"
        );

        let only_auto_lists_off = StyleConfig {
            auto_lists: false,
            ..StyleConfig::default()
        };
        let non_ordinal_use = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "第一次先看日志，另外也确认一下。".to_owned(),
            })
        });
        let res_non_ord = run_pipeline_with_style(
            "第一次先看日志，第二次再确认。",
            &g,
            Some(&non_ordinal_use),
            &only_auto_lists_off,
        );
        assert_eq!(res_non_ord.degrade_reason, None);
        assert!(!dropped_or_reordered_ordinals(
            "第一次先看日志，第二次再确认。",
            "第一次先看日志，另外也确认一下。"
        ));

        // Default `auto_lists = true` and explicit `list_mode = true` remain unaffected.
        let default_style = StyleConfig::default();
        let res_default = run_pipeline_with_style(
            "第一，保留原文，第二，别动 prod，第三，明天再看。",
            &g,
            Some(&drop_ordinal),
            &default_style,
        );
        assert_eq!(res_default.degrade_reason, None);

        // Post-guard rejects LLM merging adjacent repeated phrase when `dedupe_repetition = false`.
        let merge_rep = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "嗯，然后就是我觉得这段 code 可能有问题".to_owned(),
            })
        });
        let res_rep = run_pipeline_with_style(
            "嗯，然后就是我觉得，我觉得这段 code 可能有问题",
            &g,
            Some(&merge_rep),
            &off,
        );
        assert_eq!(
            res_rep.degrade_reason,
            Some(PolishDegradeReason::RejectedDrift)
        );
        assert_eq!(
            res_rep.candidate_text,
            "嗯，然后就是我觉得，我觉得这段 code 可能有问题"
        );

        // Post-guard rejects LLM collapsing glued repetition and ASCII word repetition too.
        let merge_glued = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "我感觉这里慢，code 有问题。".to_owned(),
            })
        });
        let res_glued = run_pipeline_with_style(
            "我感觉我感觉这里慢，code code 有问题。",
            &g,
            Some(&merge_glued),
            &off,
        );
        assert_eq!(
            res_glued.degrade_reason,
            Some(PolishDegradeReason::RejectedDrift)
        );

        // Post-guard allows punctuation-only polish when adjacent repetition is preserved.
        let keep_rep = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "嗯，然后就是我觉得，我觉得这段 code 可能有问题。".to_owned(),
            })
        });
        let res_keep = run_pipeline_with_style(
            "嗯，然后就是我觉得，我觉得这段 code 可能有问题",
            &g,
            Some(&keep_rep),
            &off,
        );
        assert_eq!(res_keep.degrade_reason, None);
        assert_eq!(
            res_keep.candidate_text,
            "嗯，然后就是我觉得，我觉得这段 code 可能有问题。"
        );

        // Prompt has zero self-contradiction when switches are off (and drops conflicting examples).
        let off_with_filler = StyleConfig {
            remove_fillers: vec!["然后就是".to_owned()],
            ..off.clone()
        };
        let p = crate::polish::build_system_prompt(&off_with_filler);
        assert!(p.contains("非默认开关优先"));
        assert!(p.contains("保留全部口癖词"));
        assert!(p.contains("保留全部重复起句与重复词"));
        assert!(p.contains("严禁合并任何口语改口"));
        assert!(p.contains("禁止拆成编号或要点列表"));
        assert!(!p.contains("不要机械保留每个重复的"));
        assert!(!p.contains("去掉引号外的纯犹豫音"));
        assert!(!p.contains("参考示例：口述“呃，怎么说呢"));
        assert!(!p.contains("个人偏好删除的口癖词"));
    }

    #[test]
    fn batch9_layer1_protects_all_check_rs_cases_and_manual_alias_boundaries() {
        let mut g = GlossaryConfig::default();
        g.terms.push("T3 Code".to_owned());
        g.aliases.insert("code".to_owned(), "tool call".to_owned());

        let mut store = LearningStore::default();
        for f in ["就是", "那个", "然后", "我觉得", "呃"] {
            store.filler_removals.insert(f.to_owned(), 4);
            assert!(store.adopt_filler_adaptation(f, crate::learning::FillerAdaptLevel::Strong));
        }
        let style = StyleConfig {
            conciseness: Conciseness::Natural,
            ..StyleConfig::default()
        };

        let cases: &[(&str, &str)] = &[
            ("请照抄 `A，就是，B` 这段。", "请照抄 `A，就是，B` 这段。"),
            (
                "他说：“第一句。\n那个，就是，第二句。”",
                "他说：“第一句。\n那个，就是，第二句。”",
            ),
            (
                "呃，保留 `code  =  15`，然后检查 code。",
                "保留 `code  =  15`，然后检查 tool call。",
            ),
            (
                "请保留“呃，就是，code  15”再改 code。",
                "请保留“呃，就是，code  15”再改 tool call。",
            ),
            (
                "T3 Code 里的 code，src/code.rs、./code、code_v2、foo.code() 和 code。",
                "T3 Code 里的 tool call，src/code.rs、./code、code_v2、foo.code() 和 tool call。",
            ),
            (
                "先检查 code，然后调用 tool call，最后不要提交。",
                "先检查 tool call，然后调用 tool call，最后不要提交。",
            ),
            ("改成 15 秒，不，50 秒。", "改成 15 秒，不，50 秒。"),
            ("15 秒还是 50 秒，先不定。", "15 秒还是 50 秒，先不定。"),
            (
                "他说「那个，code」和 \"code\"。",
                "他说「那个，code」和 \"code\"。",
            ),
            (
                "复制下面的内容：\n```rust\n  let code =  1;\n\n  // 呃，就是，code\n```\n再检查 code。",
                "复制下面的内容：\n```rust\n  let code =  1;\n\n  // 呃，就是，code\n```\n再检查 tool call。",
            ),
            ("保留 `a`、`a` 和 `b`。", "保留 `a`、`a` 和 `b`。"),
            (
                "请先看 https://test.invalid/code?q=code 再修改 code。",
                "请先看 https://test.invalid/code?q=code 再修改 tool call。",
            ),
            (
                "查看 C:\\src\\code\\a 和 /tmp/code，暂时别改。",
                "查看 C:\\src\\code\\a 和 /tmp/code，暂时别改。",
            ),
            (
                "呃，就是，那个，我觉得，我觉得这个功能还需要改。",
                "我觉得这个功能还需要改。",
            ),
        ];

        for (i, (input, expected)) in cases.iter().enumerate() {
            let res = run_pipeline_with_context(
                input,
                &g,
                &g,
                Some(&store),
                DictationScene::default(),
                None,
                &style,
                true,
            );
            assert_eq!(
                res.candidate_text, *expected,
                "case {i} mismatch (adapted) for input: {input:?}"
            );
            assert_eq!(res.original_text, *input);
        }

        // Also verify unadapted Layer 1 keeps Case 0/1/2/3/4/8/9/10/11/12 verbatim boundaries.
        let unadapted = LearningStore::default();
        for &idx in &[0usize, 1, 2, 3, 4, 8, 9, 10, 11, 12] {
            let (input, expected) = cases[idx];
            let res = run_pipeline_with_context(
                input,
                &g,
                &g,
                Some(&unadapted),
                DictationScene::default(),
                None,
                &style,
                true,
            );
            assert_eq!(
                res.candidate_text, expected,
                "case {idx} mismatch (unadapted)"
            );
        }
    }

    #[test]
    fn batch9_post_polish_guard_catches_protected_span_corruption_and_allows_outer_cleanup() {
        let mut g = GlossaryConfig::default();
        g.terms.push("T3 Code".to_owned());
        let style = StyleConfig {
            conciseness: Conciseness::Natural,
            ..StyleConfig::default()
        };

        // 1. Backtick spacing or content change -> ProtectedSpanChanged.
        let bad_bt = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "保留 `code = 15`，然后检查 code。".to_owned(),
            })
        });
        let r_bt = run_pipeline_with_style(
            "呃，保留 `code  =  15`，然后检查 code。",
            &g,
            Some(&bad_bt),
            &style,
        );
        assert_eq!(
            r_bt.degrade_reason,
            Some(PolishDegradeReason::ProtectedSpanChanged)
        );
        assert_eq!(r_bt.polish_status, PolishStatus::RejectedDrift);
        assert_eq!(
            r_bt.polish_status
                .draft_hint(r_bt.degrade_reason)
                .as_deref(),
            Some("改写破坏了代码或引语 · 已保留基础文本")
        );
        assert_eq!(r_bt.candidate_text, "保留 `code  =  15`，然后检查 code。");

        // 2. Fenced code block indentation / blank line dropped -> ProtectedSpanChanged.
        let fence_in =
            "呃，复制：\n```rust\n  let code =  1;\n\n  // 呃，就是，code\n```\n再检查 code。";
        let bad_fence = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "复制：\n```rust\nlet code = 1;\n// 呃，就是，code\n```\n再检查 code。"
                    .to_owned(),
            })
        });
        let r_fence = run_pipeline_with_style(fence_in, &g, Some(&bad_fence), &style);
        assert_eq!(
            r_fence.degrade_reason,
            Some(PolishDegradeReason::ProtectedSpanChanged)
        );

        // 3. Multi-line quote internal newline collapsed -> ProtectedSpanChanged.
        let quote_in = "他说：“第一句。\n那个，就是，第二句。”";
        let bad_quote = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "他说：“第一句。那个，就是，第二句。”".to_owned(),
            })
        });
        let r_quote = run_pipeline_with_style(quote_in, &g, Some(&bad_quote), &style);
        assert_eq!(
            r_quote.degrade_reason,
            Some(PolishDegradeReason::ProtectedSpanChanged)
        );

        // 4. Duplicate span dropped or reordered -> ProtectedSpanChanged.
        let dup_in = "保留 `a`、`a` 和 `b`。";
        for bad_out in ["保留 `a` 和 `b`。", "保留 `b`、`a`、`a`。"] {
            let bad = FakePolishProvider::from_fn(move |_| {
                Ok(PolishResponse {
                    text: bad_out.to_owned(),
                })
            });
            let r = run_pipeline_with_style(dup_in, &g, Some(&bad), &style);
            assert_eq!(
                r.degrade_reason,
                Some(PolishDegradeReason::ProtectedSpanChanged),
                "expected rejection for {bad_out}"
            );
        }

        // 5. Windows path / relative path / member call rewritten -> ProtectedSpanChanged.
        let tok_in = "查看 C:\\src\\code\\a、./code 和 foo.code()。";
        for bad_out in [
            "查看 C:\\src\\tool call\\a、./code 和 foo.code()。",
            "查看 C:\\src\\code\\a、./tool call 和 foo.code()。",
            "查看 C:\\src\\code\\a、./code 和 foo.tool call()。",
        ] {
            let bad = FakePolishProvider::from_fn(move |_| {
                Ok(PolishResponse {
                    text: bad_out.to_owned(),
                })
            });
            let r = run_pipeline_with_style(tok_in, &g, Some(&bad), &style);
            assert_eq!(
                r.degrade_reason,
                Some(PolishDegradeReason::ProtectedSpanChanged),
                "expected rejection for {bad_out}"
            );
        }

        // 6. Normal outer cleanup preserving all protected spans verbatim succeeds cleanly.
        let good = FakePolishProvider::from_fn(|_| {
            Ok(PolishResponse {
                text: "请保留“第一句。\n那个，就是，第二句。”并检查 `code  =  15` 和 foo.code()。"
                    .to_owned(),
            })
        });
        let r_good = run_pipeline_with_style(
            "就是说，请保留“第一句。\n那个，就是，第二句。”并检查 `code  =  15` 和 foo.code()。",
            &g,
            Some(&good),
            &style,
        );
        assert_eq!(r_good.degrade_reason, None);
        assert_eq!(r_good.polish_status, PolishStatus::Polished);
        assert_eq!(
            r_good.candidate_text,
            "请保留“第一句。\n那个，就是，第二句。”并检查 `code  =  15` 和 foo.code()。"
        );
    }

    #[test]
    fn batch9_style_suggestions_list_all_active_override_reasons() {
        let mut store = LearningStore::default();
        store.observe_removed_filler("就是");
        assert!(store.adopt_filler_adaptation("就是", crate::learning::FillerAdaptLevel::Light));
        store.observe_layout_preference("split_paragraph");
        assert!(store.adopt_layout_adaptation("split_paragraph"));

        let style = StyleConfig {
            conciseness: Conciseness::Verbatim,
            clean_fillers: false,
            remove_fillers: vec!["就是".to_owned()],
            semantic_formatting: false,
            auto_paragraphs: false,
            ..StyleConfig::default()
        };
        let sugs = store.build_style_suggestions(&style);
        let filler = sugs.iter().find(|s| s.key == "就是").unwrap();
        let f_note = filler.override_note.as_deref().unwrap();
        assert!(f_note.contains("remove_fillers"));
        assert!(f_note.contains("清理纯口癖"));
        assert!(f_note.contains("原声保留"));

        let layout = sugs.iter().find(|s| s.key == "split_paragraph").unwrap();
        let l_note = layout.override_note.as_deref().unwrap();
        assert!(l_note.contains("原声保留"));
        assert!(l_note.contains("语义排版"));
        assert!(l_note.contains("自动分段"));
    }

    #[test]
    fn batch9_verify_rs_all_16_cases_and_asr_outer_quote_preservation() {
        let mut g = GlossaryConfig::default();
        g.terms.push("T3 Code".to_owned());
        let style = StyleConfig::default();

        // Regression matrix from independent verification.
        let cases: &[(&str, &str, bool)] = &[
            ("保留 `a`、`a` 和 `b`。", "保留 `a` 和 `b`。", true),
            ("保留 `a` 和 `b`。", "保留 `b` 和 `a`。", true),
            ("他说：“别动\n这个”。", "他说：“别动这个”。", true),
            ("请保留 `code` 原样。", "请保留 code 原样。", true),
            ("请保留 /tmp/code 原样。", "请保留 /tmp/tool 原样。", true),
            ("请保留 T3 Code 原样。", "请保留 T3 tool call 原样。", true),
            ("请检查 foo.code() 方法。", "请检查 foo.call() 方法。", true),
            (
                "我觉得，我觉得请保留 `code`。",
                "我觉得请保留 `code`。",
                false,
            ),
            ("他说“好”，然后走了。", "他说“好”，随后走了。", false),
            ("请保留 `a` 和 `b`。", "请保留 `a` 和 `b`、`b`。", true),
            ("保留“第一段”与“第二段”。", "保留“第二段”与“第一段”。", true),
            ("请保留 code_v2 原样。", "请保留 code_v3 原样。", true),
            ("他说：你好。", "他说：“你好。”", false),
            ("请检查 /tmp/code 文件。", "请检查 /tmp/code2 文件。", true),
            (
                "请检查 foo.code() 和 bar.call()。",
                "请检查 bar.call() 和 foo.code()。",
                true,
            ),
            ("请保留 code_v2 原样。", "请保留 code_v22 原样。", true),
            ("保留“好”。", "保留“好”“好”。", true),
            ("保留 `a` 和“b”。", "保留“b”和 `a`。", true),
            ("普通输入文本", "STUB_POLISHED", false),
        ];

        for (i, (src, edited, should_reject)) in cases.iter().copied().enumerate() {
            let fake = FakePolishProvider::from_fn(move |_| {
                Ok(PolishResponse {
                    text: edited.to_owned(),
                })
            });
            let r = run_pipeline_with_style(src, &g, Some(&fake), &style);
            if should_reject {
                assert_eq!(
                    r.degrade_reason,
                    Some(PolishDegradeReason::ProtectedSpanChanged),
                    "verify case {i} should reject: {src:?} -> {edited:?}, got {:?}",
                    r.degrade_reason
                );
            } else {
                assert_eq!(
                    r.degrade_reason, None,
                    "verify case {i} should pass: {src:?} -> {edited:?}, got {:?}",
                    r.degrade_reason
                );
                assert_eq!(r.candidate_text, edited);
            }
        }

        // Agreed ASR full-utterance outer quote unwrap still works, AND internal fillers/spaces
        // inside a full-utterance quote are NEVER cleaned after unwrapping.
        assert_eq!(
            crate::glossary::apply_layer1("“我希望他能够去跑步。”", &g).text,
            "我希望他能够去跑步。"
        );
        assert_eq!(
            crate::glossary::apply_layer1("“呃，就是，code  15”", &g).text,
            "呃，就是，code  15"
        );
    }
}
