//! P1.1: Dictation scenes, budgeted hotword selection, sentence-scoped hint
//! selection, and conservative per-occurrence contextual disambiguation.
//!
//! Safety guarantees:
//! - Never reads window titles or body text.
//! - Never performs global cross-term swaps between valid English terms
//!   (such as `code` <-> `tool call`).
//! - Respects protected spans (URLs, paths, versions, code identifiers) and
//!   existing quoted text verbatim.
//! - Disambiguation produces byte-range-addressed clickable options so the
//!   user chooses per occurrence without silently mutating global rules.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::config::GlossaryConfig;
use crate::glossary::{
    find_canonical_multiword_term_spans, find_protected_spans, find_structural_protected_spans,
};
use crate::learning::{LearningStore, normalize_learning_key};

/// Default maximum number of hotwords forwarded to the ASR engine on load/config reload.
pub const DEFAULT_HOTWORD_BUDGET: usize = 48;
/// Upper bound accepted by `config.toml` validation for `glossary.hotword_budget`.
pub const MAX_HOTWORD_BUDGET: usize = 256;

/// Built-in dictation scenes selectable by the user.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictationScene {
    /// General-purpose mixed Chinese/English dictation (default).
    #[default]
    General,
    /// AI coding & agent tooling workflows.
    AiCoding,
    /// Linux desktop, shell, Wayland, and system engineering workflows.
    Linux,
    /// Digital/FPGA/embedded hardware development workflows.
    Hardware,
}

const AI_CODING_SCENE_TERMS: &[&str] = &[
    "T3 Code",
    "code",
    "tool call",
    "Qwen3",
    "MCP",
    "LLM",
    "API",
    "PR",
    "Git",
    "Rust",
    "TypeScript",
    "JSON",
    "staging",
    "prod",
];

const LINUX_SCENE_TERMS: &[&str] = &[
    "Wayland",
    "Hyprland",
    "PipeWire",
    "systemd",
    "AT-SPI2",
    "D-Bus",
    "GTK4",
    "wl-copy",
    "XDG",
    "bash",
    "hyprctl",
    "Layer-Shell",
];

const HARDWARE_SCENE_TERMS: &[&str] = &[
    "SystemVerilog",
    "Verilog",
    "Vivado",
    "FPGA",
    "XDC",
    "RTL",
    "AXI",
    "SPI",
    "I2C",
    "UART",
    "synthesis",
    "timing",
];

impl DictationScene {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "general" => Some(Self::General),
            "ai_coding" | "ai-coding" | "aicoding" => Some(Self::AiCoding),
            "linux" => Some(Self::Linux),
            "hardware" => Some(Self::Hardware),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::AiCoding => "ai_coding",
            Self::Linux => "linux",
            Self::Hardware => "hardware",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "通用",
            Self::AiCoding => "AI 编程",
            Self::Linux => "Linux",
            Self::Hardware => "硬件开发",
        }
    }

    /// Canonical built-in scene terms used for Layer 2 / polish matching & scene classification.
    /// Empty for `General` to avoid injecting unrequested vocabulary.
    pub fn builtin_terms(self) -> &'static [&'static str] {
        match self {
            Self::General => &[],
            Self::AiCoding => AI_CODING_SCENE_TERMS,
            Self::Linux => LINUX_SCENE_TERMS,
            Self::Hardware => HARDWARE_SCENE_TERMS,
        }
    }

    /// Conservative built-in hotwords auto-injected into ASR (capped at 3 per scene)
    /// to prevent small ASR models (e.g. Qwen3-ASR 0.6B INT8) from echoing long hotword lists.
    /// Additional terms in [`Self::builtin_terms`] are used only for polish matching.
    pub fn builtin_asr_hotwords(self) -> &'static [&'static str] {
        match self {
            Self::General => &[],
            Self::AiCoding => &["T3 Code", "code", "tool call"],
            Self::Linux => &["Wayland", "Hyprland", "PipeWire"],
            Self::Hardware => &["SystemVerilog", "Vivado", "XDC"],
        }
    }

    /// Returns true if `term` belongs to this scene's canonical vocabulary.
    pub fn contains_term(self, term: &str) -> bool {
        let key = normalize_learning_key(term);
        self.builtin_terms()
            .iter()
            .any(|t| normalize_learning_key(t) == key)
    }
}

impl fmt::Display for DictationScene {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Safe, byte-range-addressed clickable disambiguation option for a single occurrence.
///
/// Clicking applies ONLY to `[byte_start, byte_end)` and never creates a global alias.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisambiguationOption {
    pub byte_start: usize,
    pub byte_end: usize,
    pub original: String,
    pub candidates: Vec<String>,
    pub context: String,
    pub reason: String,
}

/// Returns `true` if `term` matches any explicit non-general scene vocabulary.
fn term_belongs_to_any_specific_scene(term: &str) -> bool {
    DictationScene::AiCoding.contains_term(term)
        || DictationScene::Linux.contains_term(term)
        || DictationScene::Hardware.contains_term(term)
}

/// Select hotwords within `budget` by combining:
/// 1. Terms matched in `text_hint` (when provided for sentence-level selection),
/// 2. User manual scene-aligned terms ranked by `(hits DESC, last_used_ms DESC)`,
/// 3. Reserved slots for general/non-scene manual terms so high-frequency terms
///    cannot crowd out other legitimate user words,
/// 4. Active non-conflicting auto-learned rule targets (when `learning` is supplied),
/// 5. Built-in scene canonical terms (only for non-`General` scenes) if budget remains.
pub fn select_hotwords(
    manual_glossary: &GlossaryConfig,
    learning: Option<&LearningStore>,
    scene: DictationScene,
    text_hint: Option<&str>,
    budget: usize,
) -> Vec<String> {
    if budget == 0 {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::with_capacity(budget.min(64));
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let push_unique = |out: &mut Vec<String>, seen: &mut BTreeSet<String>, term: &str| {
        if out.len() >= budget {
            return;
        }
        let trimmed = term.trim();
        if trimmed.is_empty() {
            return;
        }
        let key = normalize_learning_key(trimmed);
        if seen.insert(key) {
            out.push(trimmed.to_owned());
        }
    };

    // Build effective term pool without mutating manual config.
    let mut manual_terms: Vec<(usize, String)> = manual_glossary
        .terms
        .iter()
        .enumerate()
        .filter(|(_, t)| !t.trim().is_empty())
        .map(|(idx, t)| (idx, t.trim().to_owned()))
        .collect();

    // Sort helper: higher hit count, then more recent usage, then original declaration order.
    let score_term =
        |term: &str, orig_idx: usize| -> (std::cmp::Reverse<u64>, std::cmp::Reverse<u64>, usize) {
            let usage = learning.and_then(|s| s.term_usage.get(term));
            let hits = usage.map_or(0, |u| u.hits);
            let last_used = usage.map_or(0, |u| u.last_used_ms);
            (
                std::cmp::Reverse(hits),
                std::cmp::Reverse(last_used),
                orig_idx,
            )
        };

    // Tier 1: Terms matching current sentence text hint (case-insensitive boundary hit).
    if let Some(hint) = text_hint.filter(|s| !s.trim().is_empty()) {
        for (_, term) in &manual_terms {
            if contains_term_loose(hint, term) {
                push_unique(&mut out, &mut seen, term);
            }
        }
        if let Some(store) = learning {
            let eff = store.effective_glossary(manual_glossary);
            for term in &eff.terms {
                if contains_term_loose(hint, term) {
                    push_unique(&mut out, &mut seen, term);
                }
            }
        }
    }

    // Partition manual terms into scene-priority vs general/reserve so frequent
    // scene words cannot starve unrelated general user vocabulary.
    let mut scene_manual: Vec<(usize, String)> = Vec::new();
    let mut reserve_manual: Vec<(usize, String)> = Vec::new();
    for (idx, term) in manual_terms.drain(..) {
        if seen.contains(&normalize_learning_key(&term)) {
            continue;
        }
        if scene == DictationScene::General {
            if term_belongs_to_any_specific_scene(&term) {
                reserve_manual.push((idx, term));
            } else {
                scene_manual.push((idx, term));
            }
        } else if scene.contains_term(&term) {
            scene_manual.push((idx, term));
        } else {
            reserve_manual.push((idx, term));
        }
    }
    scene_manual.sort_by_key(|(idx, t)| score_term(t, *idx));
    reserve_manual.sort_by_key(|(idx, t)| score_term(t, *idx));

    let remaining = budget.saturating_sub(out.len());
    // Reserve up to 1/3 of remaining budget (at least 1 slot when reserve exists) for
    // general/other manual terms so frequent terms never crowd them out completely.
    let reserve_quota = if reserve_manual.is_empty() || remaining == 0 {
        0
    } else {
        (remaining / 3).max(1).min(reserve_manual.len())
    };
    let scene_limit = remaining.saturating_sub(reserve_quota);

    for (_, term) in scene_manual.iter().take(scene_limit) {
        push_unique(&mut out, &mut seen, term);
    }
    for (_, term) in reserve_manual.iter().take(reserve_quota) {
        push_unique(&mut out, &mut seen, term);
    }
    // Fill any leftover budget with remaining manual terms (scene first, then reserve).
    for (_, term) in scene_manual.iter().skip(scene_limit) {
        push_unique(&mut out, &mut seen, term);
    }
    for (_, term) in reserve_manual.iter().skip(reserve_quota) {
        push_unique(&mut out, &mut seen, term);
    }

    // Tier 4: Active non-conflicting auto-learned rule targets.
    if let Some(store) = learning {
        let eff = store.effective_glossary(manual_glossary);
        let mut auto_terms: Vec<(usize, String)> = eff
            .terms
            .into_iter()
            .enumerate()
            .filter(|(_, t)| !seen.contains(&normalize_learning_key(t)))
            .collect();
        auto_terms.sort_by_key(|(idx, t)| score_term(t, *idx));
        for (_, term) in auto_terms {
            push_unique(&mut out, &mut seen, &term);
        }
    }

    // Tier 5: Conservative built-in ASR hotwords (at most 3) for explicit non-general scenes.
    // Full `scene.builtin_terms()` is intentionally NOT auto-injected into ASR.
    for term in scene.builtin_asr_hotwords() {
        push_unique(&mut out, &mut seen, term);
    }

    out
}

/// Detect whether `asr_text` looks like a verbatim or near-verbatim echo of the
/// ASR engine's actual loaded `hotwords` list (e.g. Qwen3-ASR 0.6B INT8 regurgitating
/// a long hotword list instead of transcribing speech).
///
/// Designed to stay conservative so normal mixed Chinese/English sentences containing
/// several glossary terms are NOT falsely flagged.
pub fn detect_hotword_list_echo(asr_text: &str, actual_hotwords: &[String]) -> bool {
    let normalized_text = asr_text
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if normalized_text.is_empty() {
        return false;
    }

    let cleaned_hotwords: Vec<String> = actual_hotwords
        .iter()
        .map(|h| {
            h.chars()
                .map(|c| if c.is_alphanumeric() { c } else { ' ' })
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase()
        })
        .filter(|h| !h.is_empty())
        .collect();
    if cleaned_hotwords.len() < 3 {
        return false;
    }

    // 1. Exact full-list echo (even for short 3+ word lists).
    let joined_list = cleaned_hotwords.join(" ");
    if normalized_text == joined_list {
        return true;
    }

    // 2. Greedy longest-first cover of `normalized_text` by distinct actual hotwords.
    let mut sorted_hw: Vec<&str> = cleaned_hotwords.iter().map(String::as_str).collect();
    sorted_hw.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

    let padded = format!(" {normalized_text} ");
    let mut covered = vec![false; padded.len()];
    let mut matched_distinct = BTreeSet::new();
    for hw in sorted_hw {
        let needle = format!(" {hw} ");
        let mut search_from = 0usize;
        while let Some(rel) = padded[search_from..].find(&needle) {
            let start = search_from + rel + 1;
            let end = start + hw.len();
            if !covered[start..end].iter().any(|&c| c) {
                for flag in &mut covered[start..end] {
                    *flag = true;
                }
                matched_distinct.insert(hw);
            }
            search_from = end;
        }
    }

    let mut total_non_space = 0usize;
    let mut covered_non_space = 0usize;
    for (idx, b) in padded.bytes().enumerate() {
        if b != b' ' {
            total_non_space += 1;
            if covered[idx] {
                covered_non_space += 1;
            }
        }
    }
    if total_non_space == 0 {
        return false;
    }
    let coverage = covered_non_space as f64 / total_non_space as f64;
    let min_distinct = if cleaned_hotwords.len() >= 5 { 5 } else { 4 };
    matched_distinct.len() >= min_distinct && coverage >= 0.85
}

/// Select relevant terms for Layer 2 polishing (always putting `matched_terms` first).
///
/// Only called with full/scene expansion for loopback endpoints; remote endpoints
/// must pass ONLY `matched_terms`.
pub fn build_polish_terms_for_sentence(
    matched_terms: &[String],
    glossary: &GlossaryConfig,
    learning: Option<&LearningStore>,
    scene: DictationScene,
    max_terms: usize,
) -> Vec<String> {
    if max_terms == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(max_terms.min(matched_terms.len() + glossary.terms.len()));
    let mut seen = BTreeSet::new();
    for term in matched_terms {
        if out.len() >= max_terms {
            return out;
        }
        let trimmed = term.trim();
        if !trimmed.is_empty() && seen.insert(normalize_learning_key(trimmed)) {
            out.push(trimmed.to_owned());
        }
    }
    let ranked = select_hotwords(glossary, learning, scene, None, max_terms);
    for term in ranked {
        if out.len() >= max_terms {
            break;
        }
        let trimmed = term.trim();
        if !trimmed.is_empty() && seen.insert(normalize_learning_key(trimmed)) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Select sentence-relevant alias hints for **local loopback** polishing only.
///
/// Only aliases with direct sentence match (`from`/`to`) or strong CJK character
/// overlap (e.g. `海婆兰` near `海普兰`) are returned. Unrelated or scene-only
/// aliases are intentionally excluded to avoid polluting the prompt.
/// Callers must pass an empty slice for remote polish endpoints.
pub fn build_polish_alias_hints_for_sentence(
    raw_text: &str,
    glossary: &GlossaryConfig,
    _scene: DictationScene,
    max_aliases: usize,
) -> Vec<(String, String)> {
    if max_aliases == 0 || glossary.aliases.is_empty() {
        return Vec::new();
    }
    let raw_lower = raw_text.to_ascii_lowercase();
    let raw_cjk: BTreeSet<char> = raw_text.chars().filter(|c| is_cjk_char(*c)).collect();

    let mut scored: Vec<(i32, &str, &str)> = glossary
        .aliases
        .iter()
        .filter_map(|(from, to)| {
            let f = from.trim();
            let t = to.trim();
            if f.is_empty() || t.is_empty() {
                return None;
            }
            let f_lower = f.to_ascii_lowercase();
            let t_lower = t.to_ascii_lowercase();
            let mut score = 0i32;
            if raw_lower.contains(&f_lower) {
                score += 100;
            }
            if raw_lower.contains(&t_lower) {
                score += 60;
            }
            let f_cjk_hits = f
                .chars()
                .filter(|c| is_cjk_char(*c) && raw_cjk.contains(c))
                .count();
            if f_cjk_hits >= 2
                || (f_cjk_hits == 1 && f.chars().filter(|c| is_cjk_char(*c)).count() == 1)
            {
                score += (f_cjk_hits as i32) * 15;
            }
            (score > 0).then_some((score, f, t))
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    scored
        .into_iter()
        .take(max_aliases)
        .map(|(_, f, t)| (f.to_owned(), t.to_owned()))
        .collect()
}

/// Analyze each occurrence of confusable AI/coding terms (`T3 Code`, `code`, `tool call`)
/// independently, respecting URLs, paths, versions, identifiers, and existing quotes.
///
/// Conservative policy:
/// - Never alters `T3 Code 里这段 code 有三个 tool call` (all 3 are already distinct and valid).
/// - Never emits suggestions inside URLs, file paths, versions, `snake_case`/`camelCase`/`PascalCase`
///   identifiers, or existing quotes.
/// - Offers clickable per-occurrence candidates when local context suggests a likely confusion
///   (e.g., `t3 code` -> `T3 Code`, `tool code` -> `tool call`, `toolcall` -> `tool call`,
///   or standalone quantified `code` like `三个 code` in `AiCoding` scene -> `tool call`).
const MAX_DISAMBIGUATION_OPTIONS: usize = 4;
const MAX_PER_SOURCE_PERSONAL_OPTIONS: usize = 2;

/// Built-in compatibility wrapper without personal learning suggestions.
pub fn find_disambiguation_options(
    text: &str,
    glossary: &GlossaryConfig,
    scene: DictationScene,
) -> Vec<DisambiguationOption> {
    find_disambiguation_options_with_learning(text, glossary, scene, None)
}

/// Detect contextual and **data-driven personal** per-occurrence disambiguation options
/// without ephemeral context ranking (kept for compatibility).
pub fn find_disambiguation_options_with_learning(
    text: &str,
    glossary: &GlossaryConfig,
    scene: DictationScene,
    learning: Option<&LearningStore>,
) -> Vec<DisambiguationOption> {
    find_disambiguation_options_with_context(text, glossary, scene, learning, None)
}

/// Detect contextual and **data-driven personal** per-occurrence disambiguation options,
/// ranking ALL eligible targets per individual occurrence using ephemeral in-memory
/// [`crate::ContextPreferenceCache`] clues and scene **before** truncating to 3 candidates.
///
/// Safety guarantees:
/// - Strictly local clickable suggestions; never auto-replaces or modifies `text`.
/// - Protects fenced code blocks, inline backticks, explicit quotes, URLs, paths,
///   versions, identifiers, and longer canonical glossary/scene terms.
/// - Same-source multiple targets appear together in one option without guessing.
/// - Coexisting target terms on the same line suppress nagging suggestions.
/// - Total options capped at [`MAX_DISAMBIGUATION_OPTIONS`] (`4`), per source at `2`.
pub fn find_disambiguation_options_with_context(
    text: &str,
    glossary: &GlossaryConfig,
    scene: DictationScene,
    learning: Option<&LearningStore>,
    context_prefs: Option<&crate::ContextPreferenceCache>,
) -> Vec<DisambiguationOption> {
    if text.is_empty() {
        return Vec::new();
    }

    let ai_coding_active = scene == DictationScene::AiCoding
        || glossary.terms.iter().any(|t| {
            let k = normalize_learning_key(t);
            k == "t3 code" || k == "tool call"
        });
    let personal_entries = learning
        .map(|store| store.personal_disambiguation_all_entries(glossary))
        .unwrap_or_default();
    if !ai_coding_active && personal_entries.is_empty() {
        return Vec::new();
    }

    let structural = find_structural_protected_spans(text);
    let mut options = Vec::new();
    let mut line_start = 0usize;
    for line in text.split('\n') {
        let protected = find_protected_spans(line);
        let quoted = find_quoted_spans(line);
        let multi_terms =
            find_canonical_multiword_term_spans(line, &glossary.terms, scene.builtin_terms());
        // Protect any occurrence strictly covered by a longer declared glossary/scene term.
        let blocked_by_longer_term = |start: usize, end: usize, from_len: usize| -> bool {
            let slice = &line[start..end];
            if multi_terms
                .iter()
                .any(|&(ts, te)| ts <= start && te >= end && te - ts > end - start)
            {
                return true;
            }
            for term in glossary
                .terms
                .iter()
                .map(String::as_str)
                .chain(scene.builtin_terms().iter().copied())
            {
                let t = term.trim();
                if t.len() <= from_len {
                    continue;
                }
                let mut from_idx = 0usize;
                while let Some(rel) = line[from_idx..].find(t) {
                    let ts = from_idx + rel;
                    let te = ts + t.len();
                    if ts <= start && te >= end && t.len() > slice.len() {
                        return true;
                    }
                    from_idx = ts + line[ts..].chars().next().map_or(1, char::len_utf8);
                }
            }
            false
        };
        let blocked = |start: usize, end: usize| -> bool {
            let abs_start = line_start + start;
            let abs_end = line_start + end;
            protected.iter().any(|&(ps, pe)| start < pe && end > ps)
                || quoted.iter().any(|&(qs, qe)| start < qe && end > qs)
                || structural
                    .iter()
                    .any(|&(ss, se)| abs_start < se && abs_end > ss)
        };
        let mut occupied: Vec<(usize, usize)> = Vec::new();
        let is_occupied = |start: usize, end: usize, occ: &[(usize, usize)]| -> bool {
            occ.iter().any(|&(os, oe)| start < oe && end > os)
        };

        if ai_coding_active {
            // Pass 1: exact multi-word / compound spans first (highest specificity).
            for (start, end) in find_ascii_phrase_matches(line, "t3 code") {
                let slice = &line[start..end];
                if slice == "T3 Code" || blocked(start, end) || is_occupied(start, end, &occupied) {
                    continue;
                }
                occupied.push((start, end));
                options.push(DisambiguationOption {
                    byte_start: line_start + start,
                    byte_end: line_start + end,
                    original: slice.to_owned(),
                    candidates: vec!["T3 Code".to_owned()],
                    context: build_context_snippet(line, start, end),
                    reason: "产品名大小写建议".to_owned(),
                });
            }

            for (start, end) in find_ascii_phrase_matches(line, "tool code") {
                let slice = &line[start..end];
                if blocked(start, end) || is_occupied(start, end, &occupied) {
                    continue;
                }
                occupied.push((start, end));
                options.push(DisambiguationOption {
                    byte_start: line_start + start,
                    byte_end: line_start + end,
                    original: slice.to_owned(),
                    candidates: vec!["tool call".to_owned()],
                    context: build_context_snippet(line, start, end),
                    reason: "疑似 tool call 混淆".to_owned(),
                });
            }

            for (start, end) in find_ascii_phrase_matches(line, "toolcall") {
                let slice = &line[start..end];
                if blocked(start, end) || is_occupied(start, end, &occupied) {
                    continue;
                }
                occupied.push((start, end));
                options.push(DisambiguationOption {
                    byte_start: line_start + start,
                    byte_end: line_start + end,
                    original: slice.to_owned(),
                    candidates: vec!["tool call".to_owned()],
                    context: build_context_snippet(line, start, end),
                    reason: "空格分词建议".to_owned(),
                });
            }

            // Pass 2: mark existing canonical `tool call` spans so Pass 3 never overlaps them.
            for (start, end) in find_ascii_phrase_matches(line, "tool call") {
                occupied.push((start, end));
            }

            // Pass 3: standalone `code` preceded immediately by a call-count quantifier
            // (e.g. `三个 code` / `两次 code` / `调用这个 code`). Preserve original text and
            // offer `tool call` ONLY at this occurrence.
            for (start, end) in find_ascii_phrase_matches(line, "code") {
                if blocked(start, end) || is_occupied(start, end, &occupied) {
                    continue;
                }
                let prefix = line[..start].trim_end();
                if has_tool_call_local_context(prefix) {
                    let slice = &line[start..end];
                    occupied.push((start, end));
                    options.push(DisambiguationOption {
                        byte_start: line_start + start,
                        byte_end: line_start + end,
                        original: slice.to_owned(),
                        candidates: vec!["tool call".to_owned()],
                        context: build_context_snippet(line, start, end),
                        reason: "此处语境可能指 tool call".to_owned(),
                    });
                }
            }
        }

        // Pass 4: cross-scene data-driven personal ambiguous pairs (longest-match-first),
        // ranked per occurrence using ephemeral local context clues BEFORE truncating to 3.
        for (from, targets) in &personal_entries {
            // Coexistence suppression: if a candidate target `to` already appears as a
            // standalone match in the same line (e.g. `sale 和 sail 都保留`, or
            // `T3 Code 里这段 code 有三个 tool call`), do NOT nag the user about `to`.
            let non_coexisting_targets: Vec<(String, u32)> = targets
                .iter()
                .filter(|(to, _)| find_phrase_matches_general(line, to).is_empty())
                .cloned()
                .collect();
            if non_coexisting_targets.is_empty() {
                continue;
            }
            let matches = find_phrase_matches_general(line, from);
            let mut emitted_for_source = 0usize;
            for (start, end) in matches {
                if emitted_for_source >= MAX_PER_SOURCE_PERSONAL_OPTIONS {
                    break;
                }
                if blocked(start, end)
                    || blocked_by_longer_term(start, end, from.len())
                    || is_occupied(start, end, &occupied)
                {
                    continue;
                }
                let slice = &line[start..end];
                let filtered: Vec<(String, u32)> = non_coexisting_targets
                    .iter()
                    .filter(|(c, _)| c.as_str() != slice)
                    .cloned()
                    .collect();
                if filtered.is_empty() {
                    continue;
                }
                let (candidates, reason) = match context_prefs {
                    Some(cache) => {
                        let ranked =
                            cache.rank_candidates(line, start, end, from, &filtered, scene);
                        if ranked.reason.contains("已优先") {
                            (ranked.candidates, ranked.reason)
                        } else if let Some(store) = learning {
                            rank_by_persisted_scene_stats(store, from, &filtered, scene)
                        } else {
                            (ranked.candidates, ranked.reason)
                        }
                    }
                    None => {
                        if let Some(store) = learning {
                            rank_by_persisted_scene_stats(store, from, &filtered, scene)
                        } else {
                            let cands: Vec<String> =
                                filtered.into_iter().take(3).map(|(c, _)| c).collect();
                            (cands, "无明显语境偏好（按历史次数参考）".to_owned())
                        }
                    }
                };
                if candidates.is_empty() {
                    continue;
                }
                occupied.push((start, end));
                emitted_for_source += 1;
                options.push(DisambiguationOption {
                    byte_start: line_start + start,
                    byte_end: line_start + end,
                    original: slice.to_owned(),
                    candidates,
                    context: build_context_snippet(line, start, end),
                    reason,
                });
            }
        }

        line_start += line.len() + 1;
    }

    options.sort_by_key(|o| (o.byte_start, o.byte_end));
    options.truncate(MAX_DISAMBIGUATION_OPTIONS);
    options
}

/// Rank personal candidates using **persisted coarse-grained scene confirmation stats**
/// strictly as a fallback when ephemeral local context clues yield no clear winner.
///
/// Requires `winner_count >= 2 && winner_count > runner_up_count` before claiming a
/// long-term scene preference; ties or low counts remain strictly neutral.
fn rank_by_persisted_scene_stats(
    store: &LearningStore,
    from: &str,
    targets: &[(String, u32)],
    scene: DictationScene,
) -> (Vec<String>, String) {
    if targets.is_empty() {
        return (Vec::new(), "无明显语境偏好（按历史次数参考）".to_owned());
    }
    let mut by_scene: Vec<(&str, u32, u32)> = targets
        .iter()
        .map(|(to, global_cnt)| {
            let scene_cnt = store.scene_disambig_confirm_count(from, to, scene);
            (to.as_str(), scene_cnt, *global_cnt)
        })
        .collect();
    by_scene.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.0.cmp(b.0))
    });
    let top = by_scene[0];
    let second_scene = by_scene.get(1).map(|s| s.1).unwrap_or(0);
    // Only apply scene preference when evidence is sufficient (`>= 2` and strictly ahead).
    // Otherwise fall back strictly to global count order matching the neutral hint!
    if top.1 >= 2 && (by_scene.len() == 1 || top.1 > second_scene) {
        let cands = by_scene
            .into_iter()
            .take(3)
            .map(|(to, _, _)| to.to_owned())
            .collect();
        (cands, format!("已优先「{}」（该场景长期偏好）", top.0))
    } else {
        let mut by_global: Vec<(&str, u32)> = targets
            .iter()
            .map(|(to, global_cnt)| (to.as_str(), *global_cnt))
            .collect();
        by_global.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let cands = by_global
            .into_iter()
            .take(3)
            .map(|(to, _)| to.to_owned())
            .collect();
        (cands, "无明显语境偏好（按历史次数参考）".to_owned())
    }
}

/// Match ASCII phrases case-insensitively with word boundaries, and CJK/mixed phrases
/// with ASCII boundaries on whichever end is ASCII alphanumeric or `_`.
pub(crate) fn find_phrase_matches_general(line: &str, phrase: &str) -> Vec<(usize, usize)> {
    if phrase.is_empty() {
        return Vec::new();
    }
    if phrase.is_ascii() {
        return find_ascii_phrase_matches(line, &phrase.to_ascii_lowercase());
    }
    let first_ascii = phrase
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let last_ascii = phrase
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let cjk_only = phrase
        .chars()
        .all(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = line[from..].find(phrase) {
        let start = from + rel;
        let end = start + phrase.len();
        let prev_ch = line[..start].chars().next_back();
        let next_ch = line[end..].chars().next();
        let prev_ok =
            !first_ascii || prev_ch.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        let next_ok =
            !last_ascii || next_ch.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        // Guard CJK-only terms against matching inside longer compound place/time/noun
        // words (e.g. `星河路和星河湾`, `台风天`).
        let cjk_compound_blocked = cjk_only && next_ch.is_some_and(is_cjk_compound_suffix);
        if prev_ok && next_ok && !cjk_compound_blocked {
            out.push((start, end));
            from = end;
        } else {
            from = start + line[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out
}

fn is_cjk_compound_suffix(ch: char) -> bool {
    matches!(
        ch,
        '路' | '街'
            | '道'
            | '巷'
            | '湾'
            | '湖'
            | '河'
            | '山'
            | '峰'
            | '城'
            | '市'
            | '区'
            | '县'
            | '村'
            | '镇'
            | '站'
            | '港'
            | '岛'
            | '园'
            | '院'
            | '楼'
            | '馆'
            | '室'
            | '厅'
            | '部'
            | '局'
            | '司'
            | '厂'
            | '店'
            | '网'
            | '版'
            | '期'
            | '号'
            | '型'
            | '级'
            | '类'
            | '系'
            | '天'
            | '年'
            | '月'
            | '日'
            | '时'
            | '分'
            | '秒'
    )
}

/// Apply a single-occurrence [`DisambiguationOption`] safely.
///
/// Returns `None` if `replacement` is not one of the option's candidates or if the
/// target byte range no longer matches `option.original` (stale UI edit protection).
pub fn apply_disambiguation_option(
    text: &str,
    option: &DisambiguationOption,
    replacement: &str,
) -> Option<String> {
    if !option.candidates.iter().any(|c| c == replacement) {
        return None;
    }
    let current = text.get(option.byte_start..option.byte_end)?;
    if current != option.original {
        return None;
    }
    let mut out = String::with_capacity(text.len() + replacement.len());
    out.push_str(&text[..option.byte_start]);
    out.push_str(replacement);
    out.push_str(&text[option.byte_end..]);
    Some(out)
}

/// Build a compact local snippet around `[start, end)` so users can tell apart
/// multiple identical candidates inside the same sentence.
fn build_context_snippet(line: &str, start: usize, end: usize) -> String {
    let prefix_chars: Vec<char> = line[..start].chars().collect();
    let p_skip = prefix_chars.len().saturating_sub(6);
    let prefix: String = prefix_chars[p_skip..].iter().collect();
    let suffix: String = line[end..].chars().take(6).collect();
    let mut s = String::new();
    if p_skip > 0 {
        s.push('…');
    }
    s.push_str(prefix.trim_start());
    s.push_str(&line[start..end]);
    s.push_str(suffix.trim_end());
    if line[end..].chars().count() > 6 {
        s.push('…');
    }
    s
}

fn has_tool_call_local_context(trimmed_prefix: &str) -> bool {
    const QUANTIFIERS: &[&str] = &[
        "一个", "两个", "三个", "四个", "五个", "几个", "多个", "一次", "两次", "三次", "每次",
        "这次", "那次", "调用", "发起", "触发",
    ];
    if QUANTIFIERS.iter().any(|q| trimmed_prefix.ends_with(q)) {
        return true;
    }
    // Match ASCII count + Chinese classifier like `3 个` / `2 次`.
    if let Some(last) = trimmed_prefix.chars().next_back()
        && matches!(last, '个' | '次' | '条')
    {
        let before = trimmed_prefix[..trimmed_prefix.len() - last.len_utf8()].trim_end();
        if before
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

/// Find non-overlapping byte ranges inside balanced Chinese or ASCII quotation marks.
fn find_quoted_spans(line: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut open: Option<(char, usize)> = None;
    for (idx, ch) in line.char_indices() {
        match open {
            None => match ch {
                '“' => open = Some(('”', idx)),
                '「' => open = Some(('」', idx)),
                '『' => open = Some(('』', idx)),
                '"' => open = Some(('"', idx)),
                _ => {}
            },
            Some((close_ch, start)) if ch == close_ch => {
                spans.push((start, idx + ch.len_utf8()));
                open = None;
            }
            Some(_) => {}
        }
    }
    spans
}

/// Find case-insensitive ASCII phrase matches respecting ASCII identifier boundaries.
fn find_ascii_phrase_matches(line: &str, phrase_lower: &str) -> Vec<(usize, usize)> {
    let mut matches = Vec::new();
    let line_lower = line.to_ascii_lowercase();
    let plen = phrase_lower.len();
    if plen == 0 || line_lower.len() < plen || line_lower.len() != line.len() {
        // Fallback char-safe scan when ASCII lowercasing keeps byte offsets identical
        // (guaranteed for ASCII bytes; still handle safely).
        let bytes = line.as_bytes();
        let pbytes = phrase_lower.as_bytes();
        let mut i = 0usize;
        while i + plen <= bytes.len() {
            if bytes[i..i + plen].eq_ignore_ascii_case(pbytes)
                && line.is_char_boundary(i)
                && line.is_char_boundary(i + plen)
                && has_ascii_word_boundary(line, i, i + plen)
            {
                matches.push((i, i + plen));
                i += plen;
            } else {
                let step = line[i..].chars().next().map_or(1, char::len_utf8);
                i += step;
            }
        }
        return matches;
    }

    let mut search_from = 0usize;
    while let Some(rel) = line_lower[search_from..].find(phrase_lower) {
        let start = search_from + rel;
        let end = start + plen;
        if line.is_char_boundary(start)
            && line.is_char_boundary(end)
            && has_ascii_word_boundary(line, start, end)
        {
            matches.push((start, end));
            search_from = end;
        } else {
            let step = line[start..].chars().next().map_or(1, char::len_utf8);
            search_from = start + step;
        }
    }
    matches
}

fn has_ascii_word_boundary(line: &str, start: usize, end: usize) -> bool {
    let prev_ok = line[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
    let next_ok = line[end..]
        .chars()
        .next()
        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
    prev_ok && next_ok
}

fn contains_term_loose(text: &str, term: &str) -> bool {
    let t = term.trim();
    if t.is_empty() {
        return false;
    }
    if t.is_ascii() {
        return !find_ascii_phrase_matches(text, &t.to_ascii_lowercase()).is_empty();
    }
    text.contains(t)
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotword_budget_reserves_general_terms_and_avoids_starvation() {
        let mut glossary = GlossaryConfig {
            scene: DictationScene::Hardware,
            terms: vec![
                "Vivado".to_owned(),
                "SystemVerilog".to_owned(),
                "XDC".to_owned(),
                "RTL".to_owned(),
                "FPGA".to_owned(),
                "我的项目名".to_owned(),
                "晨会".to_owned(),
            ],
            ..Default::default()
        };
        let mut learning = LearningStore::default();
        for _ in 0..50 {
            learning.record_term_hit("Vivado", 10);
            learning.record_term_hit("SystemVerilog", 10);
            learning.record_term_hit("XDC", 10);
            learning.record_term_hit("RTL", 10);
            learning.record_term_hit("FPGA", 10);
        }
        glossary.hotword_budget = 6;
        let selected = select_hotwords(
            &glossary,
            Some(&learning),
            DictationScene::Hardware,
            None,
            6,
        );
        assert_eq!(selected.len(), 6);
        assert!(selected.contains(&"Vivado".to_owned()));
        // General user terms MUST NOT be completely crowded out by high-frequency hardware terms.
        assert!(
            selected.contains(&"我的项目名".to_owned()) || selected.contains(&"晨会".to_owned()),
            "selected={selected:?}"
        );
    }

    #[test]
    fn alias_hints_prioritize_sentence_relevant_entries_and_homophone_overlap() {
        let mut glossary = GlossaryConfig::default();
        for i in 0..20 {
            glossary
                .aliases
                .insert(format!("unrelated_{i}"), format!("Target{i}"));
        }
        glossary
            .aliases
            .insert("海普兰".to_owned(), "Hyprland".to_owned());
        glossary
            .aliases
            .insert("维瓦多".to_owned(), "Vivado".to_owned());

        let hints = build_polish_alias_hints_for_sentence(
            "我在海婆兰上测试一下",
            &glossary,
            DictationScene::Linux,
            3,
        );
        // Only sentence-relevant aliases returned; unrelated/scene-only aliases excluded.
        assert_eq!(hints, vec![("海普兰".to_owned(), "Hyprland".to_owned())]);

        let none = build_polish_alias_hints_for_sentence(
            "今天天气不错",
            &glossary,
            DictationScene::Linux,
            3,
        );
        assert!(none.is_empty(), "unrelated aliases must not leak: {none:?}");
    }

    #[test]
    fn disambiguation_handles_occurrences_independently_and_protects_spans_and_quotes() {
        let glossary = GlossaryConfig {
            scene: DictationScene::AiCoding,
            terms: vec!["T3 Code".to_owned(), "tool call".to_owned()],
            ..Default::default()
        };

        // Already clean sentence: zero suggestions, zero modifications.
        let clean = "T3 Code 里这段 code 有三个 tool call";
        assert!(find_disambiguation_options(clean, &glossary, DictationScene::AiCoding).is_empty());

        // Per-occurrence confusion: only `t3 code` and `tool code` are offered; standalone `code` is untouched.
        let mixed = "t3 code 里这段 code 有三个 tool code";
        let opts = find_disambiguation_options(mixed, &glossary, DictationScene::AiCoding);
        assert_eq!(opts.len(), 2, "opts={opts:?}");
        assert_eq!(opts[0].original, "t3 code");
        assert_eq!(opts[0].candidates, vec!["T3 Code"]);
        assert_eq!(opts[1].original, "tool code");
        assert_eq!(opts[1].candidates, vec!["tool call"]);

        let applied = apply_disambiguation_option(mixed, &opts[1], "tool call").unwrap();
        assert_eq!(applied, "t3 code 里这段 code 有三个 tool call");

        // Stale byte range rejected cleanly.
        assert!(apply_disambiguation_option("完全不同的句子", &opts[1], "tool call").is_none());

        // Paths, versions, identifiers, and existing quotes MUST be protected.
        let protected = "查看 src/tool_code/main.rs 和 v2.5.0 以及 tool_code_v2，他说：“t3 code 里的 tool code”";
        assert!(
            find_disambiguation_options(protected, &glossary, DictationScene::AiCoding).is_empty()
        );
    }

    #[test]
    fn quantified_code_offers_local_option_without_touching_other_code() {
        let glossary = GlossaryConfig {
            scene: DictationScene::AiCoding,
            ..Default::default()
        };
        let text = "这段 code 发起了三个 code";
        let opts = find_disambiguation_options(text, &glossary, DictationScene::AiCoding);
        assert_eq!(opts.len(), 1, "opts={opts:?}");
        assert_eq!(opts[0].original, "code");
        let after = apply_disambiguation_option(text, &opts[0], "tool call").unwrap();
        assert_eq!(after, "这段 code 发起了三个 tool call");
    }

    #[test]
    fn empty_ai_scene_caps_builtin_asr_hotwords_at_three() {
        let glossary = GlossaryConfig {
            scene: DictationScene::AiCoding,
            ..Default::default()
        };
        let hw = select_hotwords(
            &glossary,
            None,
            DictationScene::AiCoding,
            None,
            DEFAULT_HOTWORD_BUDGET,
        );
        assert_eq!(hw, vec!["T3 Code", "code", "tool call"]);
        let linux_hw = select_hotwords(
            &glossary,
            None,
            DictationScene::Linux,
            None,
            DEFAULT_HOTWORD_BUDGET,
        );
        assert_eq!(linux_hw, vec!["Wayland", "Hyprland", "PipeWire"]);
        let general_hw = select_hotwords(
            &glossary,
            None,
            DictationScene::General,
            None,
            DEFAULT_HOTWORD_BUDGET,
        );
        assert!(general_hw.is_empty());
    }

    #[test]
    fn hotword_echo_detection_catches_regurgitation_and_spares_normal_speech() {
        let fourteen: Vec<String> = AI_CODING_SCENE_TERMS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        // Exact real-world Qwen3-ASR 0.6B INT8 regurgitation!
        let echo =
            "T3 Code code tool call Qwen3 MCP LLM API PR Git Rust TypeScript JSON staging prod";
        assert!(detect_hotword_list_echo(echo, &fourteen));
        // Partial long echo
        let partial = "T3 Code code tool call Qwen3 MCP LLM API";
        assert!(detect_hotword_list_echo(partial, &fourteen));
        // Short 3-word exact list echo
        let three = vec![
            "T3 Code".to_owned(),
            "code".to_owned(),
            "tool call".to_owned(),
        ];
        assert!(detect_hotword_list_echo("T3 Code code tool call。", &three));
        // Normal mixed Chinese/English speech MUST NOT be flagged
        assert!(!detect_hotword_list_echo(
            "T3 Code 里这段 code 有三个 tool call",
            &three
        ));
        assert!(!detect_hotword_list_echo(
            "在 T3 Code 里用 Qwen3 和 MCP 调试 API 的 staging 和 prod 环境，不要动 Git",
            &fourteen
        ));
        assert!(!detect_hotword_list_echo(
            "检查 staging，prod，Git",
            &fourteen
        ));
    }

    #[test]
    fn disambiguation_skips_backticks_fences_and_multiline_quotes() {
        let g = GlossaryConfig::default();
        assert_eq!(
            find_disambiguation_options("三个 code", &g, DictationScene::AiCoding).len(),
            1
        );
        assert!(
            find_disambiguation_options("`三个 code`", &g, DictationScene::AiCoding).is_empty()
        );
        assert!(
            find_disambiguation_options(
                "他说：“测试\n三个 code\n结束”",
                &g,
                DictationScene::AiCoding
            )
            .is_empty()
        );
        assert!(
            find_disambiguation_options("```\n三个 code\n```", &g, DictationScene::AiCoding)
                .is_empty()
        );
        // Outside text on the same input still receives a suggestion.
        let mixed = find_disambiguation_options(
            "保留 `三个 code`，再看这里的三个 code。",
            &g,
            DictationScene::AiCoding,
        );
        assert_eq!(mixed.len(), 1);
        assert!(mixed[0].byte_start > "保留 `三个 code`".len());
    }

    #[test]
    fn generalized_personal_disambiguation_covers_check_rs_generative_and_negatives() {
        use crate::glossary::{EditCategory, classify_edit_changes};
        use crate::learning::LearningSource;

        let mut g = GlossaryConfig::default();
        // 1. Mixed-language word and phrase corrections across domains.
        let matrix = [
            ("cache", "cash", "cache", "cash", false),
            ("principal", "principle", "principal", "principle", false),
            ("sale", "sail", "sale", "sail", false),
            ("meeting", "metering", "meeting", "metering", false),
            ("site", "sight", "site", "sight", false),
            ("check in", "check out", "check in", "check out", false),
            (
                "North Bay",
                "North Point",
                "North Bay",
                "North Point",
                false,
            ),
            ("blue bird", "blueberry", "blue bird", "blueberry", false),
            ("台风", "台峰", "台风", "台峰", false),
            ("小林", "晓琳", "小林", "晓琳", false),
            ("星河", "星合", "星河", "星合", false),
            ("接口", "借口", "接口", "借口", false),
            ("南京", "南宁", "南京", "南宁", false),
            ("海普兰", "Hyprland", "海普兰", "Hyprland", true),
            ("Lin", "林", "Lin", "林", false),
            ("Canvas", "Canva", "Canvas", "Canva", false),
            ("Notion", "motion", "Notion", "motion", false),
            ("Northwind", "North Wing", "Northwind", "North Wing", false),
            ("code", "tool call", "code", "tool call", false),
        ];

        for (from, to, exp_from, exp_to, is_spelling) in matrix {
            let a = format!("请核对 {from} 的说明");
            let b = format!("请核对 {to} 的说明");
            let cats = classify_edit_changes(&a, &b, &g, false);
            if is_spelling {
                assert!(
                    cats.iter().any(|c| matches!(
                        c,
                        EditCategory::SpellingCorrection { from: f, to: t }
                            if f == exp_from && t == exp_to
                    )),
                    "expected SpellingCorrection {exp_from}->{exp_to} for {from}->{to}, got {cats:?}"
                );
            } else {
                assert!(
                    cats.iter().any(|c| matches!(
                        c,
                        EditCategory::AmbiguousCandidate { from: f, to: t }
                            if f == exp_from && t == exp_to
                    )),
                    "expected AmbiguousCandidate {exp_from}->{exp_to} for {from}->{to}, got {cats:?}"
                );

                // Count == 1 must NOT surface yet.
                let mut l = LearningStore::default();
                l.record_ambiguous_candidate(&g, exp_from, exp_to, LearningSource::DraftEdit, 1, 1);
                assert!(
                    find_disambiguation_options_with_learning(
                        &a,
                        &g,
                        DictationScene::General,
                        Some(&l)
                    )
                    .is_empty(),
                    "count=1 must not emit suggestion for {exp_from}->{exp_to}"
                );

                // Count >= 2 emits local clickable suggestion even in General scene!
                l.record_ambiguous_candidate(&g, exp_from, exp_to, LearningSource::DraftEdit, 2, 2);
                let opts = find_disambiguation_options_with_learning(
                    &a,
                    &g,
                    DictationScene::General,
                    Some(&l),
                );
                assert_eq!(
                    opts.len(),
                    1,
                    "count=2 should emit 1 option for {exp_from}->{exp_to}"
                );
                assert_eq!(opts[0].original, exp_from);
                assert_eq!(opts[0].candidates, vec![exp_to.to_owned()]);
            }
        }

        // 2. Generative synthetic pairs (non-hardcoded words, multi-word, mixed CJK/ASCII,
        //    same-source multi-target, reverse coexistence, longer-term protection, ignore/revoke).
        let mut store = LearningStore::default();
        for (idx, (f, t)) in [
            ("flurb", "glorx"),
            ("flurb", "quax"),
            ("zeta mode", "delta mode"),
            ("delta mode", "zeta mode"),
            ("拉码", "git pull"),
            ("梅林", "梅琳"),
            ("site", "sight"),
            ("North Bay", "North Point"),
        ]
        .iter()
        .enumerate()
        {
            for step in 0..2u64 {
                store.record_ambiguous_candidate(
                    &g,
                    f,
                    t,
                    LearningSource::DraftEdit,
                    idx as u64 * 10 + step,
                    1_700_000_000_000 + step,
                );
            }
        }

        // Same-source multiple targets offered side-by-side without guessing.
        let multi = find_disambiguation_options_with_learning(
            "检查 flurb 和 flurb。",
            &g,
            DictationScene::General,
            Some(&store),
        );
        assert_eq!(multi.len(), 2);
        assert_eq!(multi[0].candidates.len(), 2);
        assert!(multi[0].candidates.contains(&"glorx".to_owned()));
        assert!(multi[0].candidates.contains(&"quax".to_owned()));
        // Clicking only the second occurrence leaves the first unchanged.
        let replaced =
            apply_disambiguation_option("检查 flurb 和 flurb。", &multi[1], "glorx").unwrap();
        assert_eq!(replaced, "检查 flurb 和 glorx。");

        // Coexistence suppression: when both terms already coexist on the same line,
        // suppress personal suggestions so normal direct paste is never blocked!
        let both_sale_sail = {
            let mut s = LearningStore::default();
            for step in 0..2u64 {
                s.record_ambiguous_candidate(
                    &g,
                    "sale",
                    "sail",
                    LearningSource::DraftEdit,
                    step,
                    step,
                );
                s.record_ambiguous_candidate(
                    &g,
                    "sail",
                    "sale",
                    LearningSource::DraftEdit,
                    step,
                    step,
                );
                s.record_ambiguous_candidate(
                    &g,
                    "code",
                    "tool call",
                    LearningSource::DraftEdit,
                    step,
                    step,
                );
                s.record_ambiguous_candidate(
                    &g,
                    "星河",
                    "星合",
                    LearningSource::DraftEdit,
                    step,
                    step,
                );
            }
            s
        };
        assert!(
            find_disambiguation_options_with_learning(
                "sale 和 sail 都保留",
                &g,
                DictationScene::General,
                Some(&both_sale_sail)
            )
            .is_empty(),
            "coexisting sale/sail must not trigger nagging"
        );
        assert!(
            find_disambiguation_options_with_learning(
                "T3 Code 里这段 code 有三个 tool call",
                &g,
                DictationScene::AiCoding,
                Some(&both_sale_sail)
            )
            .is_empty(),
            "coexisting code/tool call must not trigger personal suggestion"
        );
        assert!(
            find_disambiguation_options_with_learning(
                "星河路和星河湾",
                &g,
                DictationScene::General,
                Some(&both_sale_sail)
            )
            .is_empty(),
            "CJK compound place nouns must not trigger substring suggestion"
        );

        // Single-sentence reverse pair when ONLY one term is present still emits option.
        let single_zeta = find_disambiguation_options_with_learning(
            "先用 zeta mode。",
            &g,
            DictationScene::General,
            Some(&store),
        );
        assert_eq!(single_zeta.len(), 1);
        assert_eq!(single_zeta[0].candidates, vec!["delta mode".to_owned()]);
        // Coexisting reverse pair on the same line is suppressed.
        assert!(
            find_disambiguation_options_with_learning(
                "先用 zeta mode，再切到 delta mode。",
                &g,
                DictationScene::General,
                Some(&store),
            )
            .is_empty()
        );

        // Mixed CJK/ASCII & CJK proper noun work across non-coding scenes.
        let mixed = find_disambiguation_options_with_learning(
            "通知梅林先拉码。",
            &g,
            DictationScene::Linux,
            Some(&store),
        );
        assert_eq!(mixed.len(), 2);
        assert_eq!(mixed[0].original, "梅林");
        assert_eq!(mixed[1].original, "拉码");

        // Non-programming negative guards: word boundaries, longer term, quotes, backticks,
        // fences, paths, URLs, and identifiers must NEVER emit suggestions.
        g.terms.push("North Bay Station".to_owned());
        let negatives = "website North Bay Station `flurb` \"site\" “梅林” https://test.invalid/site /tmp/flurb foo_site ```\nflurb\n```";
        assert!(
            find_disambiguation_options_with_learning(
                negatives,
                &g,
                DictationScene::General,
                Some(&store)
            )
            .is_empty()
        );

        // Ignored / revoked pairs immediately disappear.
        store.ignore_pair("flurb", "glorx");
        let after_ignore = find_disambiguation_options_with_learning(
            "检查 flurb。",
            &g,
            DictationScene::General,
            Some(&store),
        );
        assert_eq!(after_ignore.len(), 1);
        assert_eq!(after_ignore[0].candidates, vec!["quax".to_owned()]);

        assert!(store.revoke_rule("flurb", Some("quax")));
        assert!(
            find_disambiguation_options_with_learning(
                "检查 flurb。",
                &g,
                DictationScene::General,
                Some(&store)
            )
            .is_empty()
        );

        // Manual alias takes precedence over personal suggestion.
        g.aliases.insert("梅林".to_owned(), "梅琳".to_owned());
        assert!(
            find_disambiguation_options_with_learning(
                "通知梅林。",
                &g,
                DictationScene::General,
                Some(&store)
            )
            .is_empty()
        );

        // Per-source cap limits repeated occurrences (e.g. 8x `sale` -> at most 2 options),
        // and overall cap limits total options to MAX_DISAMBIGUATION_OPTIONS (4).
        for step in 0..2u64 {
            store.record_ambiguous_candidate(
                &g,
                "zephyr",
                "zephyrx",
                LearningSource::DraftEdit,
                step,
                step,
            );
        }
        let many_zephyr = "看看 zephyr，".repeat(12);
        let capped = find_disambiguation_options_with_learning(
            &many_zephyr,
            &g,
            DictationScene::General,
            Some(&store),
        );
        assert_eq!(capped.len(), MAX_PER_SOURCE_PERSONAL_OPTIONS);
        let mut many_sources = LearningStore::default();
        for (idx, w) in ["walpha", "wbeta", "wgamma", "wdelta", "wepsilon", "wzeta"]
            .iter()
            .enumerate()
        {
            for step in 0..2u64 {
                many_sources.record_ambiguous_candidate(
                    &g,
                    w,
                    &format!("{w}x"),
                    LearningSource::DraftEdit,
                    idx as u64 * 10 + step,
                    step,
                );
            }
        }
        let multi_capped = find_disambiguation_options_with_learning(
            "walpha wbeta wgamma wdelta wepsilon wzeta",
            &g,
            DictationScene::General,
            Some(&many_sources),
        );
        assert_eq!(multi_capped.len(), MAX_DISAMBIGUATION_OPTIONS);

        // Edits inside paths, inline backticks, fences, or quotes must NEVER pollute
        // personal ambiguous learning records.
        for (before, after) in [
            ("请核对 /tmp/sale 的说明", "请核对 /tmp/sail 的说明"),
            ("请核对 `sale` 的说明", "请核对 `sail` 的说明"),
            ("他说：“sale”", "他说：“sail”"),
            ("```\nsale\n```", "```\nsail\n```"),
        ] {
            let cats = classify_edit_changes(before, after, &g, false);
            assert!(
                !cats.iter().any(|c| matches!(
                    c,
                    EditCategory::AmbiguousCandidate { .. }
                        | EditCategory::SpellingCorrection { .. }
                )),
                "protected edit {before:?} -> {after:?} must not learn candidates, got {cats:?}"
            );
        }
        // Mixed protected + normal outer edit learns ONLY the outer pair.
        let mixed_cats = classify_edit_changes(
            "请核对 /tmp/sale 和 sale 的说明",
            "请核对 /tmp/sail 和 sail 的说明",
            &g,
            false,
        );
        assert!(mixed_cats.iter().any(|c| matches!(
            c,
            EditCategory::AmbiguousCandidate { from, to } if from == "sale" && to == "sail"
        )));
    }
}
