//! Batch 11: Privacy-first ephemeral in-memory contextual disambiguation ranker.
//!
//! Privacy & safety guarantees:
//! - **ZERO disk persistence**: never written to `learning.json`, `config.toml`, or logs.
//! - **ZERO raw context storage**: surrounding clues are keyed-hashed immediately with
//!   a per-process random `RandomState` salt (`getrandom`-backed on Linux). No raw clue
//!   words, context snippets, window names, or unsalted hashes are ever retained.
//! - **ZERO remote transmission**: strictly local ranking inside `miaotype-core`/`runtime`.
//! - **Strictly bounded memory**: caps distinct sources, targets per source, hashed
//!   features per `(from, to)` pair, and event deduplication keys.
//! - **Restart limitation**: contextual clue weights live only for the lifetime of the
//!   current daemon process and reset cleanly on restart.
//! - **No fabricated confidence**: reports either a clear qualitative preference basis
//!   (local clue / scene match) or neutral `无明显语境偏好（按历史次数参考）`.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher};

use crate::config::GlossaryConfig;
use crate::glossary::{find_structural_protected_spans, is_sensitive_text};
use crate::learning::{LearningStore, normalize_learning_key};
use crate::scene::{DictationScene, find_phrase_matches_general};

const MAX_CONTEXT_SOURCES: usize = 128;
const MAX_CONTEXT_TARGETS_PER_SOURCE: usize = 8;
const MAX_FEATURES_PER_PAIR: usize = 32;
const MAX_SEEN_CONTEXT_EVENTS: usize = 512;
const MAX_RANKED_CANDIDATES: usize = 3;

const WEIGHT_ADJACENT_1: u32 = 3;
const WEIGHT_ADJACENT_2: u32 = 2;
const WEIGHT_BAG: u32 = 1;
const WEIGHT_SCENE: u32 = 2;

/// Ranked personal candidates for one specific occurrence along with an honest,
/// privacy-safe explanation string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankedCandidates {
    pub candidates: Vec<String>,
    pub reason: String,
}

#[derive(Clone, Default)]
struct PairProfile {
    /// Keyed-hashed feature id -> `(hit_count, base_weight)`.
    features: BTreeMap<u64, (u32, u32)>,
    total_observations: u32,
}

impl PairProfile {
    fn record(&mut self, features: &[(u64, u32)]) {
        self.total_observations = self.total_observations.saturating_add(1);
        for &(fid, base_w) in features {
            let entry = self.features.entry(fid).or_insert((0, base_w));
            entry.0 = entry.0.saturating_add(1);
            entry.1 = entry.1.max(base_w);
        }
        while self.features.len() > MAX_FEATURES_PER_PAIR {
            if let Some(evict_key) = self
                .features
                .iter()
                .min_by_key(|&(_, &(hits, w))| (hits, w))
                .map(|(&k, _)| k)
            {
                self.features.remove(&evict_key);
            } else {
                break;
            }
        }
    }

    /// Score `query_features` using **distinctive** feature presence only (no raw
    /// `hits` multiplier so pure frequency differences on shared context stay neutral).
    /// Any feature present on ALL competing targets (`df >= num_targets && num_targets >= 2`)
    /// contributes `0`.
    fn score_discriminative(
        &self,
        query_features: &[(u64, u32, bool)],
        doc_freq: &BTreeMap<u64, usize>,
        num_targets: usize,
    ) -> (u32, u32) {
        let mut token_score = 0u32;
        let mut scene_score = 0u32;
        for &(fid, _q_w, is_scene) in query_features {
            if !self.features.contains_key(&fid) {
                continue;
            }
            let df = doc_freq.get(&fid).copied().unwrap_or(1);
            // Ignore any clue or scene shared by every competing target (e.g. all
            // trained in `General` or all sharing the same sentence template).
            if num_targets >= 2 && df >= num_targets {
                continue;
            }
            let contrib = self.features.get(&fid).map(|&(_, w)| w).unwrap_or(0);
            if is_scene {
                scene_score = scene_score.saturating_add(contrib);
            } else {
                token_score = token_score.saturating_add(contrib);
            }
        }
        (token_score, scene_score)
    }
}

/// Process-local, bounded, salted-hash contextual preference cache for personal
/// multi-target disambiguation ranking.
#[derive(Clone)]
pub struct ContextPreferenceCache {
    salt: RandomState,
    /// `norm(from)` -> (`to` -> `PairProfile`).
    entries: BTreeMap<String, BTreeMap<String, PairProfile>>,
    seen_events: VecDeque<u64>,
}

impl Default for ContextPreferenceCache {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ContextPreferenceCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pair_count: usize = self.entries.values().map(|m| m.len()).sum();
        let feature_count: usize = self
            .entries
            .values()
            .flat_map(|m| m.values())
            .map(|p| p.features.len())
            .sum();
        f.debug_struct("ContextPreferenceCache")
            .field("sources", &self.entries.len())
            .field("pairs", &pair_count)
            .field("hashed_features", &feature_count)
            .field("seen_events", &self.seen_events.len())
            .finish()
    }
}

impl ContextPreferenceCache {
    pub fn new() -> Self {
        Self {
            salt: RandomState::new(),
            entries: BTreeMap::new(),
            seen_events: VecDeque::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Wipe all in-memory contextual clues (called on `clear_auto_data` / full reset).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.seen_events.clear();
    }

    /// Remove contextual clues for a single `(from, to)` pair (revoke / ignore).
    pub fn remove_pair(&mut self, from: &str, to: &str) {
        let nf = normalize_learning_key(from);
        let nt = to.trim();
        let mut remove_source = false;
        if let Some(targets) = self.entries.get_mut(&nf) {
            targets.remove(nt);
            remove_source = targets.is_empty();
        }
        if remove_source {
            self.entries.remove(&nf);
        }
    }

    /// Remove all contextual clues for a blocked source phrase.
    pub fn remove_source(&mut self, from: &str) {
        let nf = normalize_learning_key(from);
        self.entries.remove(&nf);
    }

    /// Reconcile in-memory cache against the latest `LearningStore` (after reload,
    /// revoke, ignore, or clear) so removed/ignored/blocked pairs leave zero residue.
    pub fn retain_learning_store(&mut self, learning: &LearningStore, manual: &GlossaryConfig) {
        let eligible = learning.personal_disambiguation_all_entries(manual);
        let allowed: BTreeMap<String, BTreeSet<String>> = eligible
            .into_iter()
            .map(|(from, targets)| {
                let nf = normalize_learning_key(&from);
                let set = targets.into_iter().map(|(to, _)| to).collect();
                (nf, set)
            })
            .collect();
        if allowed.is_empty() && learning.rules.is_empty() {
            self.clear();
            return;
        }
        self.entries.retain(|nf, targets| {
            let Some(allowed_targets) = allowed.get(nf) else {
                // Keep clues for still-candidate count==1 rules not ignored/blocked so
                // their first edit context survives into the second edit!
                let keep_one = learning.rules.values().any(|r| {
                    !r.auto_promotable
                        && r.state == crate::learning::LearningRuleState::Candidate
                        && normalize_learning_key(&r.from) == *nf
                        && !learning.is_ignored(&r.from, &r.to)
                        && !learning.is_source_blocked(&r.from)
                });
                if !keep_one {
                    return false;
                }
                targets.retain(|to, _| {
                    learning.rules.values().any(|r| {
                        !r.auto_promotable
                            && r.state == crate::learning::LearningRuleState::Candidate
                            && normalize_learning_key(&r.from) == *nf
                            && r.to.trim() == to.as_str()
                            && !learning.is_ignored(&r.from, &r.to)
                            && !learning.is_source_blocked(&r.from)
                    })
                });
                return !targets.is_empty();
            };
            targets.retain(|to, _| {
                allowed_targets.contains(to)
                    || learning.rules.values().any(|r| {
                        !r.auto_promotable
                            && r.state == crate::learning::LearningRuleState::Candidate
                            && normalize_learning_key(&r.from) == *nf
                            && r.to.trim() == to.as_str()
                            && !learning.is_ignored(&r.from, &r.to)
                            && !learning.is_source_blocked(&r.from)
                    })
            });
            !targets.is_empty()
        });
    }

    fn hash_feature(&self, tag: u8, payload: &str) -> u64 {
        let mut h = self.salt.build_hasher();
        tag.hash(&mut h);
        payload.hash(&mut h);
        h.finish()
    }

    fn hash_event_key(&self, event_key: &str) -> u64 {
        let mut h = self.salt.build_hasher();
        0xFEu8.hash(&mut h);
        event_key.hash(&mut h);
        h.finish()
    }

    fn mark_event_seen(&mut self, event_key: Option<&str>) -> bool {
        let Some(key) = event_key.map(str::trim).filter(|s| !s.is_empty()) else {
            return true;
        };
        let hashed = self.hash_event_key(key);
        if self.seen_events.contains(&hashed) {
            return false;
        }
        if self.seen_events.len() >= MAX_SEEN_CONTEXT_EVENTS {
            self.seen_events.pop_front();
        }
        self.seen_events.push_back(hashed);
        true
    }

    fn extract_features(
        &self,
        line: &str,
        byte_start: usize,
        byte_end: usize,
        scene: DictationScene,
    ) -> Vec<(u64, u32, bool)> {
        let mut out = Vec::new();
        if byte_start > line.len()
            || byte_end > line.len()
            || byte_start > byte_end
            || !line.is_char_boundary(byte_start)
            || !line.is_char_boundary(byte_end)
        {
            return out;
        }

        // Stop at clause AND sentence boundaries so sibling clauses across commas
        // (e.g. `发票金额 flurb，录音降噪 flurb`) never cross-contaminate each other.
        let left_slice = line[..byte_start]
            .rsplit([
                '。', '！', '？', '；', '，', '、', '：', '\n', '!', '?', ';', ',', ':',
            ])
            .next()
            .unwrap_or("");
        let right_slice = line[byte_end..]
            .split([
                '。', '！', '？', '；', '，', '、', '：', '\n', '!', '?', ';', ',', ':',
            ])
            .next()
            .unwrap_or("");

        let left_tokens = tokenize_context_window(left_slice, true);
        let right_tokens = tokenize_context_window(right_slice, false);

        for (idx, tok) in left_tokens.iter().enumerate() {
            let (tag, w) = match idx {
                0 => (1u8, WEIGHT_ADJACENT_1),
                1 => (2u8, WEIGHT_ADJACENT_2),
                _ => (5u8, WEIGHT_BAG),
            };
            out.push((self.hash_feature(tag, tok), w, false));
            out.push((self.hash_feature(5u8, tok), WEIGHT_BAG, false));
        }
        for (idx, tok) in right_tokens.iter().enumerate() {
            let (tag, w) = match idx {
                0 => (3u8, WEIGHT_ADJACENT_1),
                1 => (4u8, WEIGHT_ADJACENT_2),
                _ => (5u8, WEIGHT_BAG),
            };
            out.push((self.hash_feature(tag, tok), w, false));
            out.push((self.hash_feature(5u8, tok), WEIGHT_BAG, false));
        }
        out.push((self.hash_feature(6u8, scene.as_str()), WEIGHT_SCENE, true));
        out
    }

    /// Record local context clues for an **exact** known occurrence `[byte_start, byte_end)`
    /// (used directly by `UiCommand::ApplyDisambiguation` click feedback).
    #[allow(clippy::too_many_arguments)]
    pub fn observe_occurrence(
        &mut self,
        full_text: &str,
        byte_start: usize,
        byte_end: usize,
        from: &str,
        to: &str,
        scene: DictationScene,
        event_key: Option<&str>,
    ) -> bool {
        let from_t = from.trim();
        let to_t = to.trim();
        if from_t.is_empty()
            || to_t.is_empty()
            || from_t == to_t
            || is_sensitive_text(full_text)
            || is_sensitive_text(from_t)
            || is_sensitive_text(to_t)
        {
            return false;
        }
        if byte_end > full_text.len()
            || byte_start >= byte_end
            || !full_text.is_char_boundary(byte_start)
            || !full_text.is_char_boundary(byte_end)
        {
            return false;
        }
        // Refuse learning from inside protected spans (fences, backticks, paired quotes).
        if find_structural_protected_spans(full_text)
            .iter()
            .any(|&(s, e)| byte_start < e && byte_end > s)
        {
            return false;
        }
        if !self.mark_event_seen(event_key) {
            return false;
        }
        let line_start = full_text[..byte_start].rfind('\n').map_or(0, |i| i + 1);
        let line_end = full_text[byte_end..]
            .find('\n')
            .map_or(full_text.len(), |r| byte_end + r);
        let line = &full_text[line_start..line_end];
        let rel_s = byte_start - line_start;
        let rel_e = byte_end - line_start;
        let features: Vec<(u64, u32)> = self
            .extract_features(line, rel_s, rel_e, scene)
            .into_iter()
            .map(|(fid, w, _)| (fid, w))
            .collect();
        self.insert_features(from_t, to_t, &features);
        true
    }

    /// Align `(from, to)` inside `(before, after)` and record local context ONLY when
    /// the edited occurrence can be pinpointed unambiguously.
    pub fn observe_edit(
        &mut self,
        before: &str,
        after: &str,
        from: &str,
        to: &str,
        scene: DictationScene,
        event_key: Option<&str>,
    ) -> bool {
        let from_t = from.trim();
        let to_t = to.trim();
        if before == after
            || from_t.is_empty()
            || to_t.is_empty()
            || from_t == to_t
            || is_sensitive_text(before)
            || is_sensitive_text(after)
            || is_sensitive_text(from_t)
            || is_sensitive_text(to_t)
        {
            return false;
        }
        let Some((abs_start, abs_end)) = locate_edited_occurrence(before, after, from_t, to_t)
        else {
            return false;
        };
        self.observe_occurrence(before, abs_start, abs_end, from_t, to_t, scene, event_key)
    }

    fn insert_features(&mut self, from: &str, to: &str, features: &[(u64, u32)]) {
        if features.is_empty() {
            return;
        }
        let nf = normalize_learning_key(from);
        if !self.entries.contains_key(&nf)
            && self.entries.len() >= MAX_CONTEXT_SOURCES
            && let Some(evict) = self
                .entries
                .iter()
                .min_by_key(|(_, targets)| {
                    targets.values().map(|p| p.total_observations).sum::<u32>()
                })
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&evict);
        }
        let targets = self.entries.entry(nf).or_default();
        if !targets.contains_key(to)
            && targets.len() >= MAX_CONTEXT_TARGETS_PER_SOURCE
            && let Some(evict) = targets
                .iter()
                .min_by_key(|(_, p)| p.total_observations)
                .map(|(k, _)| k.clone())
        {
            targets.remove(&evict);
        }
        targets.entry(to.to_owned()).or_default().record(features);
    }

    /// Rank ALL eligible targets for one exact occurrence `[byte_start, byte_end)`
    /// using local context clues & scene **before** truncating to 3 candidates.
    ///
    /// Returns honest qualitative explanation without fabricated confidence numbers.
    #[allow(clippy::too_many_arguments)]
    pub fn rank_candidates(
        &self,
        line: &str,
        byte_start: usize,
        byte_end: usize,
        from: &str,
        targets: &[(String, u32)],
        scene: DictationScene,
    ) -> RankedCandidates {
        if targets.is_empty() {
            return RankedCandidates {
                candidates: Vec::new(),
                reason: "无明显语境偏好（按历史次数参考）".to_owned(),
            };
        }
        let nf = normalize_learning_key(from);
        let query = self.extract_features(line, byte_start, byte_end, scene);
        let profiles = self.entries.get(&nf);
        // Count how many competing targets possess each query feature so shared
        // uninformative clues / shared scenes (e.g. all trained in `General`) yield 0.
        let mut doc_freq: BTreeMap<u64, usize> = BTreeMap::new();
        let mut num_profiled_targets = 0usize;
        if let Some(map) = profiles {
            for (to, _) in targets {
                if let Some(p) = map.get(to.as_str()) {
                    num_profiled_targets += 1;
                    for &(fid, _, _) in &query {
                        if p.features.contains_key(&fid) {
                            *doc_freq.entry(fid).or_insert(0) += 1;
                        }
                    }
                }
            }
        }
        let num_targets = targets.len().max(num_profiled_targets);

        let mut scored: Vec<(&str, u32, u32, u32, u32)> = targets
            .iter()
            .map(|(to, count)| {
                let (tok_score, scene_score) = profiles
                    .and_then(|m| m.get(to.as_str()))
                    .map(|p| p.score_discriminative(&query, &doc_freq, num_targets))
                    .unwrap_or((0, 0));
                let total = tok_score.saturating_add(scene_score);
                (to.as_str(), total, tok_score, scene_score, *count)
            })
            .collect();

        // Sort strictly by local context evidence FIRST, then global count, then lexicographic.
        scored.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.4.cmp(&a.4))
                .then_with(|| a.0.cmp(b.0))
        });

        let top = scored[0];
        let second_total = scored.get(1).map(|s| s.1).unwrap_or(0);
        let reason = if top.1 > 0 && (scored.len() == 1 || top.1 > second_total) {
            if top.2 > 0 && top.3 > 0 {
                format!("已优先「{}」（当前语境与场景匹配）", top.0)
            } else if top.2 > 0 {
                format!("已优先「{}」（当前语境线索匹配）", top.0)
            } else {
                format!("已优先「{}」（当前场景偏好）", top.0)
            }
        } else {
            "无明显语境偏好（按历史次数参考）".to_owned()
        };

        let candidates = scored
            .into_iter()
            .take(MAX_RANKED_CANDIDATES)
            .map(|(to, _, _, _, _)| to.to_owned())
            .collect();

        RankedCandidates { candidates, reason }
    }
}

/// Locate the exact occurrence `[byte_start, byte_end)` of `from` in `before` that was
/// replaced with `to` in `after`. Returns `None` if ambiguous or unalignable.
fn locate_edited_occurrence(
    before: &str,
    after: &str,
    from: &str,
    to: &str,
) -> Option<(usize, usize)> {
    let mut line_off = 0usize;
    let mut candidates = Vec::new();
    for line in before.split('\n') {
        for (s, e) in find_phrase_matches_general(line, from) {
            candidates.push((line_off + s, line_off + e));
        }
        line_off += line.len() + 1;
    }
    if candidates.is_empty() {
        return None;
    }
    if candidates.len() == 1 {
        let (s, e) = candidates[0];
        // Confirm `after` actually contains `to` near the replaced span.
        if after.contains(to) {
            return Some((s, e));
        }
        return None;
    }
    // Multiple occurrences in `before`: align using the exact char-level prefix/suffix
    // change window so only a single pinpointed occurrence is accepted.
    let prefix_bytes = common_prefix_boundary(before, after);
    let suffix_bytes = common_suffix_boundary(before, after, prefix_bytes);
    let diff_end = before.len().saturating_sub(suffix_bytes);
    let inside: Vec<(usize, usize)> = candidates
        .into_iter()
        .filter(|&(s, e)| {
            s >= prefix_bytes.saturating_sub(from.len())
                && e <= diff_end.saturating_add(from.len())
                && s < diff_end
                && e > prefix_bytes
        })
        .collect();
    if inside.len() == 1 && after.contains(to) {
        Some(inside[0])
    } else {
        None
    }
}

fn common_prefix_boundary(a: &str, b: &str) -> usize {
    let mut len = 0usize;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca == cb {
            len += ca.len_utf8();
        } else {
            break;
        }
    }
    len
}

fn common_suffix_boundary(a: &str, b: &str, prefix_len: usize) -> usize {
    let mut len = 0usize;
    let a_rem = &a[prefix_len..];
    let b_rem = &b[prefix_len..];
    for (ca, cb) in a_rem.chars().rev().zip(b_rem.chars().rev()) {
        if ca == cb {
            len += ca.len_utf8();
        } else {
            break;
        }
    }
    len
}

/// Tokenize up to 3 compact, non-sensitive local context clue tokens immediately
/// adjacent to the target span (`from_end = true` scans right-to-left before the span).
fn tokenize_context_window(slice: &str, from_end: bool) -> Vec<String> {
    let mut raw: Vec<String> = Vec::new();
    let chars: Vec<(usize, char)> = slice.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (start_b, ch) = chars[i];
        if ch.is_ascii_alphabetic() {
            let mut end_i = i + 1;
            while end_i < chars.len()
                && (chars[end_i].1.is_ascii_alphanumeric() || matches!(chars[end_i].1, '_' | '-'))
            {
                end_i += 1;
            }
            let end_b = chars.get(end_i).map(|&(b, _)| b).unwrap_or(slice.len());
            let word = slice[start_b..end_b].to_ascii_lowercase();
            // Skip paths/URLs/long digit runs/short ASCII stopwords.
            let has_long_digits = word.bytes().filter(|b| b.is_ascii_digit()).count() >= 4;
            if word.len() >= 2 && !has_long_digits && !is_en_stopword(&word) {
                raw.push(word);
            }
            i = end_i;
            continue;
        }
        if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
            let mut end_i = i + 1;
            while end_i < chars.len() && ('\u{4E00}'..='\u{9FFF}').contains(&chars[end_i].1) {
                end_i += 1;
            }
            // Keep ORIGINAL contiguous CJK characters intact so stopwords inside a
            // compound phrase are never deleted and spliced with non-adjacent chars.
            // Emit overlapping adjacent 2-char bigrams, skipping pure-stopword bigrams.
            let orig: Vec<char> = chars[i..end_i].iter().map(|&(_, c)| c).collect();
            if orig.len() >= 2 {
                for w in orig.windows(2) {
                    if is_zh_stopword_char(w[0]) && is_zh_stopword_char(w[1]) {
                        continue;
                    }
                    let s: String = w.iter().collect();
                    raw.push(s);
                }
            } else if orig.len() == 1 && !is_zh_stopword_char(orig[0]) {
                raw.push(orig[0].to_string());
            }
            i = end_i;
            continue;
        }
        // Skip whitespace, punctuation, and standalone digits.
        i += 1;
    }
    if from_end {
        raw.reverse();
    }
    raw.truncate(5);
    raw
}

fn is_en_stopword(w: &str) -> bool {
    matches!(
        w,
        "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "are"
            | "was"
            | "were"
            | "you"
            | "your"
            | "our"
            | "not"
            | "but"
            | "can"
            | "will"
            | "use"
            | "check"
            | "please"
    )
}

fn is_zh_stopword_char(c: char) -> bool {
    matches!(
        c,
        '的' | '了'
            | '是'
            | '在'
            | '有'
            | '和'
            | '与'
            | '这'
            | '那'
            | '请'
            | '帮'
            | '先'
            | '再'
            | '也'
            | '都'
            | '就'
            | '还'
            | '要'
            | '会'
            | '能'
            | '被'
            | '把'
            | '从'
            | '到'
            | '对'
            | '给'
            | '让'
            | '看'
            | '很'
            | '吗'
            | '呢'
            | '吧'
            | '啊'
            | '哦'
            | '嗯'
            | '呃'
            | '个'
            | '种'
            | '些'
            | '里'
            | '中'
            | '上'
            | '下'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learning::LearningSource;

    #[test]
    fn context_ranker_differentiates_same_word_two_contexts_and_beats_global_count() {
        let g = GlossaryConfig::default();
        let mut store = LearningStore::default();
        let mut cache = ContextPreferenceCache::new();

        // Five distinct targets for `flurb`: `t1..t4` have high global counts (10, 9, 8, 7),
        // while `audio_fix` has ONLY count = 2 (would be truncated away before context ranking!).
        for (to, cnt) in [
            ("t1", 10u32),
            ("t2", 9),
            ("t3", 8),
            ("t4", 7),
            ("audio_fix", 2),
        ] {
            for i in 0..cnt {
                store.record_ambiguous_candidate(
                    &g,
                    "flurb",
                    to,
                    LearningSource::DraftEdit,
                    i as u64,
                    i as u64,
                );
            }
        }

        // Train `t1` in invoice context, `audio_fix` in podcast/mic context.
        assert!(cache.observe_edit(
            "发票金额 flurb 核对",
            "发票金额 t1 核对",
            "flurb",
            "t1",
            DictationScene::General,
            Some("ev-1"),
        ));
        // Duplicate event key MUST NOT double-count.
        assert!(!cache.observe_edit(
            "发票金额 flurb 核对",
            "发票金额 t1 核对",
            "flurb",
            "t1",
            DictationScene::General,
            Some("ev-1"),
        ));
        assert!(cache.observe_edit(
            "录音降噪 flurb 调整",
            "录音降噪 audio_fix 调整",
            "flurb",
            "audio_fix",
            DictationScene::General,
            Some("ev-2"),
        ));

        let all = store.personal_disambiguation_all_entries(&g);
        let targets = &all[0].1;
        assert_eq!(targets.len(), 5, "must NOT truncate before ranking");

        // Occurrence 1 (invoice context) ranks `t1` first.
        let r1 = cache.rank_candidates(
            "发票金额 flurb，录音降噪 flurb",
            13,
            18,
            "flurb",
            targets,
            DictationScene::General,
        );
        assert_eq!(r1.candidates[0], "t1");
        assert!(r1.reason.contains("已优先「t1」"));

        // Occurrence 2 (audio context) ranks LOW-FREQUENCY `audio_fix` (count=2) FIRST!
        let second_start = "发票金额 flurb，录音降噪 ".len();
        let r2 = cache.rank_candidates(
            "发票金额 flurb，录音降噪 flurb",
            second_start,
            second_start + 5,
            "flurb",
            targets,
            DictationScene::General,
        );
        assert_eq!(r2.candidates[0], "audio_fix");
        assert!(r2.reason.contains("已优先「audio_fix」"));

        // Neutral / insufficient evidence stays neutral without fabricated confidence.
        let r_neutral = cache.rank_candidates(
            "陌生场景 flurb 测试",
            13,
            18,
            "flurb",
            targets,
            DictationScene::General,
        );
        assert_eq!(r_neutral.candidates[0], "t1");
        assert!(r_neutral.reason.contains("无明显语境偏好"));

        // Debug output NEVER leaks raw context clues or words.
        let dbg = format!("{cache:?}");
        assert!(!dbg.contains("发票"));
        assert!(!dbg.contains("录音"));
        assert!(!dbg.contains("audio_fix"));
    }

    #[test]
    fn sensitive_and_protected_contexts_are_never_recorded_and_revoke_clears_clues() {
        let g = GlossaryConfig::default();
        let mut store = LearningStore::default();
        let mut cache = ContextPreferenceCache::new();

        assert!(!cache.observe_edit(
            "密码是 secret123 flurb",
            "密码是 secret123 alpha",
            "flurb",
            "alpha",
            DictationScene::General,
            Some("s1"),
        ));
        assert!(!cache.observe_occurrence(
            "请保留 `flurb` 原样",
            10,
            15,
            "flurb",
            "alpha",
            DictationScene::General,
            Some("s2"),
        ));
        assert!(cache.is_empty());

        // Normal observation then revoke/clear prunes cache cleanly.
        for i in 0..2u64 {
            store.record_ambiguous_candidate(&g, "flurb", "alpha", LearningSource::DraftEdit, i, i);
        }
        assert!(cache.observe_edit(
            "会议纪要 flurb 整理",
            "会议纪要 alpha 整理",
            "flurb",
            "alpha",
            DictationScene::General,
            Some("ok-1"),
        ));
        assert!(!cache.is_empty());

        store.ignore_pair("flurb", "alpha");
        cache.retain_learning_store(&store, &g);
        assert!(cache.is_empty());
    }

    #[test]
    fn shared_context_and_same_scene_frequency_differences_stay_neutral() {
        let g = GlossaryConfig::default();
        let mut store = LearningStore::default();
        let mut cache = ContextPreferenceCache::new();

        for (to, cnt) in [("opt_a", 5u32), ("opt_b", 2u32)] {
            for i in 0..cnt {
                store.record_ambiguous_candidate(
                    &g,
                    "flurb",
                    to,
                    LearningSource::DraftEdit,
                    i as u64,
                    i as u64,
                );
            }
        }
        // Train opt_a FOUR times and opt_b ONCE in the EXACT same General context.
        for i in 0..4u64 {
            assert!(cache.observe_edit(
                "汇报材料 flurb 确认",
                "汇报材料 opt_a 确认",
                "flurb",
                "opt_a",
                DictationScene::General,
                Some(&format!("a-{i}")),
            ));
        }
        assert!(cache.observe_edit(
            "汇报材料 flurb 确认",
            "汇报材料 opt_b 确认",
            "flurb",
            "opt_b",
            DictationScene::General,
            Some("b-0"),
        ));

        let targets = &store.personal_disambiguation_all_entries(&g)[0].1;
        // Same shared context -> MUST stay neutral despite 4:1 observation frequency gap!
        let r_shared = cache.rank_candidates(
            "汇报材料 flurb 确认",
            13,
            18,
            "flurb",
            targets,
            DictationScene::General,
        );
        assert_eq!(r_shared.candidates[0], "opt_a");
        assert!(
            r_shared.reason.contains("无明显语境偏好"),
            "shared context must stay neutral, got: {}",
            r_shared.reason
        );

        // Isolated word with only shared General scene -> MUST stay neutral!
        let r_iso = cache.rank_candidates("flurb", 0, 5, "flurb", targets, DictationScene::General);
        assert!(
            r_iso.reason.contains("无明显语境偏好"),
            "isolated shared-scene query must stay neutral, got: {}",
            r_iso.reason
        );

        // Compound sentence comma boundary stops cross-clause leakage!
        let mut cache2 = ContextPreferenceCache::new();
        assert!(cache2.observe_edit(
            "发票金额 flurb，无关补充",
            "发票金额 opt_b，无关补充",
            "flurb",
            "opt_b",
            DictationScene::General,
            Some("c-1"),
        ));
        assert!(cache2.observe_edit(
            "无关开头，录音降噪 flurb",
            "无关开头，录音降噪 opt_a",
            "flurb",
            "opt_a",
            DictationScene::General,
            Some("c-2"),
        ));
        let sent = "发票金额 flurb，录音降噪 flurb";
        let s1 = sent.find("flurb").unwrap();
        let s2 = sent.rfind("flurb").unwrap();
        let r1 =
            cache2.rank_candidates(sent, s1, s1 + 5, "flurb", targets, DictationScene::General);
        let r2 =
            cache2.rank_candidates(sent, s2, s2 + 5, "flurb", targets, DictationScene::General);
        assert_eq!(
            r1.candidates[0], "opt_b",
            "clause 1 must prefer low-freq opt_b"
        );
        assert_eq!(r2.candidates[0], "opt_a", "clause 2 must prefer opt_a");

        // Paraphrased template preserving an adjacent CJK 2-char clue across stopwords
        // keeps the contextual preference (no splicing of non-adjacent chars).
        let mut cache3 = ContextPreferenceCache::new();
        assert!(cache3.observe_edit(
            "请核对酒吧用的 bare 资料",
            "请核对酒吧用的 opt_b 资料",
            "bare",
            "opt_b",
            DictationScene::General,
            Some("p-1"),
        ));
        let q = "这里是酒吧相关的 bare 项目";
        let qs = q.find("bare").unwrap();
        let rp = cache3.rank_candidates(q, qs, qs + 4, "bare", targets, DictationScene::General);
        assert_eq!(rp.candidates[0], "opt_b");
        assert!(rp.reason.contains("已优先「opt_b」"), "got: {}", rp.reason);

        // Non-char-boundary indices never panic.
        assert!(!cache3.observe_occurrence(
            "中文测试",
            1,
            4,
            "中",
            "华",
            DictationScene::General,
            Some("bad-utf8"),
        ));
        let r_bad =
            cache3.rank_candidates("中文测试", 1, 4, "中", targets, DictationScene::General);
        assert!(r_bad.reason.contains("无明显语境偏好"));
    }
}
